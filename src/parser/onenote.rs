//! Microsoft OneNote XHTML <-> Rich AST / GFM Markdown parser and surgical Graph `PATCH` compiler.

use std::borrow::Cow;
use std::sync::LazyLock;

use anyhow::{bail, Context, Result};
use bitefoundry_html::pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
    TextMergeStream,
};
use chrono::Utc;
use scraper::{ElementRef, Html, Node, Selector};

use crate::models::{
    InlineImageUpload, OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary,
    OnenotePatchCommand, OnenoteResource, OnenoteTagKind, OutgoingOnenotePage, RichSpan,
    TextStyleFlags,
};

static TITLE_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("head > title, title").expect("valid title selector"));
static BODY_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("body").expect("valid body selector"));

// ---------------------------------------------------------------------------
// 1. OneNote XHTML -> OnenotePageDetail (Rich AST + Markdown + Plain Text)
// ---------------------------------------------------------------------------

/// Parses Microsoft Graph OneNote XHTML (`GET .../pages/{id}/content?includeIDs=true`)
/// into structured `OnenoteBlock`s, `OnenoteResource`s, GFM Markdown, and plain text.
pub fn parse_onenote_page_xhtml(
    mut summary: OnenotePageSummary,
    raw_xhtml: &str,
) -> OnenotePageDetail {
    let normalized_xhtml = normalize_xhtml_for_html5ever(raw_xhtml);
    let doc = Html::parse_document(&normalized_xhtml);

    // Populate title from <head><title> whenever present so stale cached summaries stay aligned.
    if let Some(title_el) = doc.select(&TITLE_SELECTOR).next() {
        let extracted_title = collapse_html_whitespace(&collect_raw_text(title_el))
            .trim()
            .to_string();
        if !extracted_title.is_empty() {
            summary.title = extracted_title;
        }
    }

    let body_el = doc.select(&BODY_SELECTOR).next();

    let primary_div_id = body_el.and_then(|body| {
        body.children()
            .filter_map(ElementRef::wrap)
            .filter(|el| el.value().name() == "div")
            .find_map(|el| non_empty_attr(el, "id"))
    });

    let mut parser = OnenoteXhtmlParser {
        blocks: Vec::new(),
        resources: Vec::new(),
        loose_spans: Vec::new(),
    };

    if !raw_xhtml.trim().is_empty() {
        if let Some(body) = body_el {
            parser.walk_block_container(body, &TextStyleFlags::default());
            parser.flush_loose_paragraph(None, None);
        } else {
            parser.walk_block_container(doc.root_element(), &TextStyleFlags::default());
            parser.flush_loose_paragraph(None, None);
        }
    }

    let blocks = parser.blocks;
    let resources = parser.resources;
    let body_markdown = onenote_blocks_to_markdown(&blocks);
    let body_plain = onenote_blocks_to_plain(&blocks);

    summary.has_todo = blocks
        .iter()
        .any(|b| b.tag.as_ref().is_some_and(OnenoteTagKind::is_todo));

    let compact: String = body_plain.split_whitespace().collect::<Vec<_>>().join(" ");
    summary.preview_text = if compact.is_empty() {
        None
    } else {
        let preview: String = compact.chars().take(140).collect();
        Some(preview)
    };

    OnenotePageDetail {
        summary,
        raw_xhtml: raw_xhtml.to_string(),
        body_markdown,
        body_plain,
        blocks,
        resources,
        primary_div_id,
        synced_at: Some(Utc::now().to_rfc3339()),
    }
}

/// Renders structured `OnenoteBlock`s into clean GitHub-flavored Markdown.
pub fn onenote_blocks_to_markdown(blocks: &[OnenoteBlock]) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SectionSpacing {
        Normal,
        TightList,
        TightTodo,
    }

    let mut out = String::new();
    let mut prev_spacing: Option<SectionSpacing> = None;

    for block in blocks {
        let (rendered, spacing) = match &block.kind {
            OnenoteBlockKind::Heading { level, spans } => {
                let hashes = "#".repeat((*level).clamp(1, 6) as usize);
                let tag_pfx = block
                    .tag
                    .as_ref()
                    .map(tag_inline_prefix_md)
                    .unwrap_or_default();
                let text = spans_to_markdown(spans);
                let trimmed = text.trim();
                if trimmed.is_empty() && tag_pfx.is_empty() {
                    continue;
                }
                (
                    format!("{hashes} {tag_pfx}{trimmed}"),
                    SectionSpacing::Normal,
                )
            }
            OnenoteBlockKind::Paragraph { spans } => {
                let text = spans_to_markdown(spans);
                let trimmed = text.trim();
                match &block.tag {
                    Some(OnenoteTagKind::Todo { completed }) => {
                        let box_pfx = if *completed { "- [x]" } else { "- [ ]" };
                        let line = if trimmed.is_empty() {
                            box_pfx.to_string()
                        } else {
                            format!("{box_pfx} {trimmed}")
                        };
                        (line, SectionSpacing::TightTodo)
                    }
                    Some(other_tag) => {
                        let pfx = tag_inline_prefix_md(other_tag);
                        let line = format!("{pfx}{trimmed}").trim_end().to_string();
                        if line.is_empty() {
                            continue;
                        }
                        (line, SectionSpacing::Normal)
                    }
                    None => {
                        if trimmed.is_empty() {
                            continue;
                        }
                        (trimmed.to_string(), SectionSpacing::Normal)
                    }
                }
            }
            OnenoteBlockKind::ListItem {
                ordered,
                index,
                depth,
                spans,
            } => {
                let indent = "  ".repeat(*depth as usize);
                let marker = if *ordered {
                    format!("{}.", index.unwrap_or(1))
                } else {
                    "-".to_string()
                };
                let tag_pfx = match &block.tag {
                    Some(OnenoteTagKind::Todo { completed: true }) => "[x] ".to_string(),
                    Some(OnenoteTagKind::Todo { completed: false }) => "[ ] ".to_string(),
                    Some(other) => tag_inline_prefix_md(other),
                    None => String::new(),
                };
                let text = spans_to_markdown(spans);
                let trimmed = text.trim();
                let body = format!("{tag_pfx}{trimmed}");
                let line = if body.is_empty() {
                    format!("{indent}{marker}")
                } else {
                    format!("{indent}{marker} {body}")
                };
                (line, SectionSpacing::TightList)
            }
            OnenoteBlockKind::Quote { spans } => {
                let text = spans_to_markdown(spans);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let quoted = trimmed
                    .lines()
                    .map(|l| {
                        let lt = l.trim_end();
                        if lt.is_empty() {
                            ">".to_string()
                        } else {
                            format!("> {lt}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (quoted, SectionSpacing::Normal)
            }
            OnenoteBlockKind::CodeBlock { lang, code } => {
                let lang_str = lang.as_deref().unwrap_or("");
                let clean = code.trim_end_matches('\n');
                (
                    format!("```{lang_str}\n{clean}\n```"),
                    SectionSpacing::Normal,
                )
            }
            OnenoteBlockKind::Table { headers, rows } => {
                let table_md = render_table_to_markdown(headers, rows);
                if table_md.is_empty() {
                    continue;
                }
                (table_md, SectionSpacing::Normal)
            }
            OnenoteBlockKind::Image {
                resource_index,
                src,
                alt,
                ..
            } => {
                let label = alt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("image-{}", resource_index + 1));
                (format!("![{label}]({src})"), SectionSpacing::Normal)
            }
            OnenoteBlockKind::Attachment { name, src, .. } => {
                let line = if src.trim().is_empty() {
                    format!("[Attachment: {name}]")
                } else {
                    format!("[📎 {name}]({src})")
                };
                (line, SectionSpacing::Normal)
            }
            OnenoteBlockKind::Divider => ("---".to_string(), SectionSpacing::Normal),
        };

        if let Some(prev) = prev_spacing {
            if (prev == SectionSpacing::TightList && spacing == SectionSpacing::TightList)
                || (prev == SectionSpacing::TightTodo && spacing == SectionSpacing::TightTodo)
            {
                out.push('\n');
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(&rendered);
        prev_spacing = Some(spacing);
    }

    out
}

/// Renders structured `OnenoteBlock`s into clean plain text for previews and FTS5 indexing.
pub fn onenote_blocks_to_plain(blocks: &[OnenoteBlock]) -> String {
    let mut parts = Vec::new();

    for block in blocks {
        match &block.kind {
            OnenoteBlockKind::Heading { spans, .. } => {
                let pfx = block
                    .tag
                    .as_ref()
                    .map(tag_inline_prefix_plain)
                    .unwrap_or_default();
                let s = spans_to_plain(spans);
                let line = format!("{pfx}{}", s.trim());
                if !line.trim().is_empty() {
                    parts.push(line.trim().to_string());
                }
            }
            OnenoteBlockKind::Paragraph { spans } => {
                let pfx = block
                    .tag
                    .as_ref()
                    .map(tag_inline_prefix_plain)
                    .unwrap_or_default();
                let s = spans_to_plain(spans);
                let line = format!("{pfx}{}", s.trim());
                if !line.trim().is_empty() {
                    parts.push(line.trim().to_string());
                }
            }
            OnenoteBlockKind::ListItem {
                ordered,
                index,
                depth,
                spans,
            } => {
                let indent = "  ".repeat(*depth as usize);
                let marker = if *ordered {
                    format!("{}.", index.unwrap_or(1))
                } else {
                    "-".to_string()
                };
                let pfx = block
                    .tag
                    .as_ref()
                    .map(tag_inline_prefix_plain)
                    .unwrap_or_default();
                let s = spans_to_plain(spans);
                let body = format!("{pfx}{}", s.trim());
                if !body.trim().is_empty() {
                    parts.push(format!("{indent}{marker} {}", body.trim()));
                }
            }
            OnenoteBlockKind::Quote { spans } => {
                let s = spans_to_plain(spans);
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    let quoted = trimmed
                        .lines()
                        .map(|l| format!("> {}", l.trim()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    parts.push(quoted);
                }
            }
            OnenoteBlockKind::CodeBlock { code, .. } => {
                let trimmed = code.trim_end();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
            OnenoteBlockKind::Table { headers, rows } => {
                let mut table_lines = Vec::new();
                if !headers.is_empty() {
                    let h = headers
                        .iter()
                        .map(|c| spans_to_plain(c).trim().to_string())
                        .collect::<Vec<_>>()
                        .join(" | ");
                    if !h.trim().is_empty() {
                        table_lines.push(h);
                    }
                }
                for row in rows {
                    let r = row
                        .iter()
                        .map(|c| spans_to_plain(c).trim().to_string())
                        .collect::<Vec<_>>()
                        .join(" | ");
                    if !r.trim().is_empty() {
                        table_lines.push(r);
                    }
                }
                if !table_lines.is_empty() {
                    parts.push(table_lines.join("\n"));
                }
            }
            OnenoteBlockKind::Image {
                resource_index,
                alt,
                ..
            } => match alt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(a) => parts.push(format!("[Image #{}: {a}]", resource_index + 1)),
                None => parts.push(format!("[Image #{}]", resource_index + 1)),
            },
            OnenoteBlockKind::Attachment { name, .. } => {
                parts.push(format!("[Attachment: {name}]"));
            }
            OnenoteBlockKind::Divider => {
                parts.push("---".to_string());
            }
        }
    }

    parts.join("\n")
}

struct InlineCollectResult {
    spans: Vec<RichSpan>,
    media_blocks: Vec<OnenoteBlock>,
}

struct OnenoteXhtmlParser {
    blocks: Vec<OnenoteBlock>,
    resources: Vec<OnenoteResource>,
    loose_spans: Vec<RichSpan>,
}

impl OnenoteXhtmlParser {
    fn walk_block_container(&mut self, parent: ElementRef<'_>, inherited_style: &TextStyleFlags) {
        for child in parent.children() {
            match child.value() {
                Node::Text(t) => {
                    push_inline_text(&mut self.loose_spans, t.text.as_ref(), inherited_style);
                }
                Node::Element(_) => {
                    if let Some(el_ref) = ElementRef::wrap(child) {
                        self.handle_container_element(el_ref, inherited_style);
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_container_element(&mut self, el_ref: ElementRef<'_>, style: &TextStyleFlags) {
        let el = el_ref.value();
        let tag_name = el.name();
        if is_ignored_noise_tag(tag_name) || has_display_none(el) {
            return;
        }
        let next_style = apply_css_style(style, el.attr("style"));

        match tag_name {
            "html" | "body" => {
                self.flush_loose_paragraph(None, None);
                self.walk_block_container(el_ref, &next_style);
                self.flush_loose_paragraph(None, None);
            }
            "div" => {
                self.flush_loose_paragraph(None, None);
                let div_id = non_empty_attr(el_ref, "id");
                let div_tag = parse_data_tag(el.attr("data-tag"));
                let start_blocks_len = self.blocks.len();
                self.walk_block_container(el_ref, &next_style);
                if self.blocks.len() == start_blocks_len {
                    self.flush_loose_paragraph(div_id, div_tag);
                } else {
                    self.flush_loose_paragraph(None, None);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush_loose_paragraph(None, None);
                let level = tag_name[1..].parse::<u8>().unwrap_or(1).clamp(1, 6);
                let element_id = non_empty_attr(el_ref, "id");
                let block_tag = parse_data_tag(el.attr("data-tag"));
                let raw_html = Some(el_ref.html());
                let res = self.collect_inline(el_ref, &next_style, false);
                if !spans_are_blank(&res.spans) || block_tag.is_some() {
                    self.blocks.push(OnenoteBlock {
                        element_id,
                        tag: block_tag,
                        raw_html,
                        kind: OnenoteBlockKind::Heading {
                            level,
                            spans: trim_spans(res.spans),
                        },
                    });
                }
                self.blocks.extend(res.media_blocks);
            }
            "p" => {
                self.flush_loose_paragraph(None, None);
                let element_id = non_empty_attr(el_ref, "id");
                let mut block_tag = parse_data_tag(el.attr("data-tag"));

                // Multi-line monospace <p style="font-family:Consolas..."> -> CodeBlock
                if block_tag.is_none() && is_monospace_style(el.attr("style")) {
                    let raw_code = collect_raw_text(el_ref);
                    let trimmed_code = raw_code.trim_matches(|c| c == '\r' || c == '\n');
                    if trimmed_code.contains('\n') && !trimmed_code.trim().is_empty() {
                        self.blocks.push(OnenoteBlock {
                            element_id,
                            tag: None,
                            raw_html: Some(el_ref.html()),
                            kind: OnenoteBlockKind::CodeBlock {
                                lang: detect_code_lang(el_ref),
                                code: trimmed_code.to_string(),
                            },
                        });
                        return;
                    }
                }

                let raw_html = Some(el_ref.html());
                let mut res = self.collect_inline(el_ref, &next_style, false);

                if spans_are_blank(&res.spans) && res.media_blocks.len() == 1 && block_tag.is_none()
                {
                    if res.media_blocks[0].element_id.is_none() {
                        res.media_blocks[0].element_id = element_id;
                    }
                    self.blocks.extend(res.media_blocks);
                    return;
                }

                if !spans_are_blank(&res.spans) || block_tag.is_some() {
                    self.blocks.push(OnenoteBlock {
                        element_id,
                        tag: block_tag.take(),
                        raw_html,
                        kind: OnenoteBlockKind::Paragraph {
                            spans: trim_spans(res.spans),
                        },
                    });
                }
                self.blocks.extend(res.media_blocks);
                self.walk_nested_blocks_in_inline_wrapper(el_ref, &next_style, 0);
            }
            "ul" | "ol" => {
                self.flush_loose_paragraph(None, None);
                let ordered = tag_name == "ol";
                self.walk_list(el_ref, ordered, 0, &next_style);
            }
            "li" => {
                // Standalone <li> outside <ul>/<ol>
                self.flush_loose_paragraph(None, None);
                self.handle_list_item(el_ref, false, None, 0, &next_style);
            }
            "blockquote" => {
                self.flush_loose_paragraph(None, None);
                let element_id = non_empty_attr(el_ref, "id");
                let block_tag = parse_data_tag(el.attr("data-tag"));
                let res = self.collect_inline(el_ref, &next_style, false);
                if !spans_are_blank(&res.spans) || block_tag.is_some() {
                    self.blocks.push(OnenoteBlock {
                        element_id,
                        tag: block_tag,
                        raw_html: None,
                        kind: OnenoteBlockKind::Quote {
                            spans: trim_spans(res.spans),
                        },
                    });
                }
                self.blocks.extend(res.media_blocks);
            }
            "pre" => {
                self.flush_loose_paragraph(None, None);
                let element_id = non_empty_attr(el_ref, "id");
                let block_tag = parse_data_tag(el.attr("data-tag"));
                let lang = detect_code_lang(el_ref);
                let raw_code = collect_raw_text(el_ref);
                let trimmed = raw_code.trim_matches(|c| c == '\r' || c == '\n');
                if !trimmed.is_empty() || block_tag.is_some() {
                    self.blocks.push(OnenoteBlock {
                        element_id,
                        tag: block_tag,
                        raw_html: None,
                        kind: OnenoteBlockKind::CodeBlock {
                            lang,
                            code: trimmed.to_string(),
                        },
                    });
                }
            }
            "table" => {
                self.flush_loose_paragraph(None, None);
                if let Some(table_block) = self.parse_table_block(el_ref, &next_style) {
                    self.blocks.push(table_block);
                }
            }
            "img" => {
                self.flush_loose_paragraph(None, None);
                if let Some(img_block) = self.build_image_block(el_ref) {
                    self.blocks.push(img_block);
                }
            }
            "object" => {
                self.flush_loose_paragraph(None, None);
                if let Some(att_block) = self.build_attachment_block(el_ref) {
                    self.blocks.push(att_block);
                }
            }
            "hr" => {
                self.flush_loose_paragraph(None, None);
                self.blocks.push(OnenoteBlock {
                    element_id: non_empty_attr(el_ref, "id"),
                    tag: parse_data_tag(el.attr("data-tag")),
                    raw_html: None,
                    kind: OnenoteBlockKind::Divider,
                });
            }
            "br" => {
                push_raw_span(&mut self.loose_spans, "\n", &TextStyleFlags::default());
            }
            _ => {
                // Inline element directly inside body/div container (e.g. <b>, <span>, <a>)
                let mut media = Vec::new();
                let mut loose = std::mem::take(&mut self.loose_spans);
                self.walk_inline_element(el_ref, style, false, &mut loose, &mut media);
                self.loose_spans = loose;
                if !media.is_empty() {
                    self.flush_loose_paragraph(None, None);
                    self.blocks.extend(media);
                }
            }
        }
    }

    fn walk_list(
        &mut self,
        list_el: ElementRef<'_>,
        ordered: bool,
        depth: u8,
        style: &TextStyleFlags,
    ) {
        let mut next_num = list_el
            .value()
            .attr("start")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1);

        for child in list_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "li" => {
                    if let Some(explicit_val) = child_el
                        .value()
                        .attr("value")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                    {
                        next_num = explicit_val;
                    }
                    let index = if ordered { Some(next_num) } else { None };
                    if ordered {
                        next_num += 1;
                    }
                    self.handle_list_item(child_el, ordered, index, depth, style);
                }
                "ul" | "ol" => {
                    let sub_ordered = child_el.value().name() == "ol";
                    self.walk_list(child_el, sub_ordered, depth.saturating_add(1), style);
                }
                _ => {}
            }
        }
    }

    fn resolve_list_item_tag_and_target(
        li_el: ElementRef<'_>,
    ) -> (Option<String>, Option<OnenoteTagKind>, Option<String>) {
        let li_id = non_empty_attr(li_el, "id");
        if let Some(tag) = parse_data_tag(li_el.value().attr("data-tag")) {
            return (li_id, Some(tag), Some(li_el.html()));
        }

        // Microsoft Graph outputs list note tags on direct child `<span>` elements,
        // and some producers wrap tagged list content in a direct child `<p>`.
        // Prefer a to-do tag if multiple direct children carry tags.
        let mut fallback_tagged: Option<(ElementRef<'_>, OnenoteTagKind)> = None;
        let mut todo_tagged: Option<(ElementRef<'_>, OnenoteTagKind)> = None;
        for child in li_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            if !matches!(child_el.value().name(), "span" | "p") {
                continue;
            }
            let Some(tag) = parse_data_tag(child_el.value().attr("data-tag")) else {
                continue;
            };
            if tag.is_todo() && todo_tagged.is_none() {
                todo_tagged = Some((child_el, tag));
                break;
            } else if fallback_tagged.is_none() {
                fallback_tagged = Some((child_el, tag));
            }
        }

        if let Some((tagged_el, tag)) = todo_tagged.or(fallback_tagged) {
            if can_replace_element(tagged_el) {
                if let Some(child_id) = non_empty_attr(tagged_el, "id") {
                    return (Some(child_id), Some(tag), Some(tagged_el.html()));
                }
            }
            return (li_id, Some(tag), Some(li_el.html()));
        }

        (li_id, None, Some(li_el.html()))
    }

    fn handle_list_item(
        &mut self,
        li_el: ElementRef<'_>,
        ordered: bool,
        index: Option<usize>,
        depth: u8,
        style: &TextStyleFlags,
    ) {
        let li_style = apply_css_style(style, li_el.value().attr("style"));
        let (element_id, block_tag, raw_html) = Self::resolve_list_item_tag_and_target(li_el);
        let res = self.collect_inline(li_el, &li_style, true);

        if !spans_are_blank(&res.spans) || block_tag.is_some() {
            self.blocks.push(OnenoteBlock {
                element_id,
                tag: block_tag,
                raw_html,
                kind: OnenoteBlockKind::ListItem {
                    ordered,
                    index,
                    depth,
                    spans: trim_spans(res.spans),
                },
            });
        }
        self.blocks.extend(res.media_blocks);
        self.walk_nested_blocks_in_inline_wrapper(li_el, &li_style, depth.saturating_add(1));
    }

    fn walk_nested_blocks_in_inline_wrapper(
        &mut self,
        wrapper_el: ElementRef<'_>,
        style: &TextStyleFlags,
        list_depth: u8,
    ) {
        for child in wrapper_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "ul" | "ol" => {
                    let sub_ordered = child_el.value().name() == "ol";
                    self.walk_list(child_el, sub_ordered, list_depth, style);
                }
                "table" => {
                    if let Some(tbl) = self.parse_table_block(child_el, style) {
                        self.blocks.push(tbl);
                    }
                }
                "p" | "div" => {
                    self.walk_nested_blocks_in_inline_wrapper(child_el, style, list_depth);
                }
                _ => {}
            }
        }
    }

    fn parse_table_block(
        &mut self,
        table_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Option<OnenoteBlock> {
        let element_id = non_empty_attr(table_el, "id");
        let block_tag = parse_data_tag(table_el.value().attr("data-tag"));
        let table_style = apply_css_style(style, table_el.value().attr("style"));

        let mut thead_rows: Vec<(Vec<Vec<RichSpan>>, bool)> = Vec::new();
        let mut body_rows: Vec<(Vec<Vec<RichSpan>>, bool)> = Vec::new();

        for child in table_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "thead" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                if let Some(parsed) = self.parse_table_row(tr_el, &table_style) {
                                    thead_rows.push(parsed);
                                }
                            }
                        }
                    }
                }
                "tbody" | "tfoot" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                if let Some(parsed) = self.parse_table_row(tr_el, &table_style) {
                                    body_rows.push(parsed);
                                }
                            }
                        }
                    }
                }
                "tr" => {
                    if let Some(parsed) = self.parse_table_row(child_el, &table_style) {
                        body_rows.push(parsed);
                    }
                }
                _ => {}
            }
        }

        if thead_rows.is_empty() && body_rows.is_empty() && block_tag.is_none() {
            return None;
        }

        let (headers, rows) = if !thead_rows.is_empty() {
            let (first_head, _) = thead_rows.remove(0);
            let mut rest_rows: Vec<Vec<Vec<RichSpan>>> =
                thead_rows.into_iter().map(|(r, _)| r).collect();
            rest_rows.extend(body_rows.into_iter().map(|(r, _)| r));
            (first_head, rest_rows)
        } else if !body_rows.is_empty() {
            let (_, first_uses_th) = &body_rows[0];
            let promote_bold_header =
                body_rows.len() >= 2 && is_all_bold_header_row(&body_rows[0].0);
            if *first_uses_th || promote_bold_header {
                let (first_row, _) = body_rows.remove(0);
                let rest: Vec<Vec<Vec<RichSpan>>> = body_rows.into_iter().map(|(r, _)| r).collect();
                (first_row, rest)
            } else {
                let all: Vec<Vec<Vec<RichSpan>>> = body_rows.into_iter().map(|(r, _)| r).collect();
                (Vec::new(), all)
            }
        } else {
            (Vec::new(), Vec::new())
        };

        Some(OnenoteBlock {
            element_id,
            tag: block_tag,
            raw_html: None,
            kind: OnenoteBlockKind::Table { headers, rows },
        })
    }

    fn parse_table_row(
        &mut self,
        tr_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Option<(Vec<Vec<RichSpan>>, bool)> {
        let tr_style = apply_css_style(style, tr_el.value().attr("style"));
        let mut cells = Vec::new();
        let mut has_th = false;
        let mut all_th = true;

        for child in tr_el.children() {
            let Some(cell_el) = ElementRef::wrap(child) else {
                continue;
            };
            let cell_name = cell_el.value().name();
            if cell_name != "td" && cell_name != "th" {
                continue;
            }
            if cell_name == "th" {
                has_th = true;
            } else {
                all_th = false;
            }
            let mut cell_style = apply_css_style(&tr_style, cell_el.value().attr("style"));
            if cell_name == "th" {
                cell_style.bold = true;
            }
            cells.push(self.parse_table_cell(cell_el, &cell_style));
        }

        if cells.is_empty() {
            None
        } else {
            Some((cells, has_th && all_th))
        }
    }

    fn format_cell_media_span(block: &OnenoteBlock) -> Option<RichSpan> {
        match &block.kind {
            OnenoteBlockKind::Image {
                resource_index,
                src,
                alt,
                ..
            } => {
                let label = alt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("image-{}", resource_index + 1));
                Some(RichSpan::plain(format!("![{label}]({src})")))
            }
            OnenoteBlockKind::Attachment { name, src, .. } => {
                let text = if src.trim().is_empty() {
                    format!("[Attachment: {name}]")
                } else {
                    format!("[📎 {name}]({src})")
                };
                Some(RichSpan::plain(text))
            }
            _ => None,
        }
    }

    fn flush_cell_inline_buf(inline_buf: &mut Vec<RichSpan>, segments: &mut Vec<Vec<RichSpan>>) {
        if !spans_are_blank(inline_buf) {
            segments.push(trim_spans(std::mem::take(inline_buf)));
        } else {
            inline_buf.clear();
        }
    }

    fn walk_table_cell_children(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        segments: &mut Vec<Vec<RichSpan>>,
        inline_buf: &mut Vec<RichSpan>,
    ) {
        for child in parent.children() {
            match child.value() {
                Node::Text(t) => {
                    push_inline_text(inline_buf, t.text.as_ref(), style);
                }
                Node::Element(el) => {
                    let Some(child_el) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let tag_name = el.name();
                    if is_ignored_noise_tag(tag_name) || has_display_none(el) {
                        continue;
                    }
                    let mut next = apply_css_style(style, el.attr("style"));
                    match tag_name {
                        "p" | "div" | "li" | "ul" | "ol" => {
                            Self::flush_cell_inline_buf(inline_buf, segments);
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                            Self::flush_cell_inline_buf(inline_buf, segments);
                        }
                        "table" => {
                            Self::flush_cell_inline_buf(inline_buf, segments);
                            self.collect_nested_table_segments(child_el, &next, segments);
                        }
                        "img" => {
                            if let Some(img_block) = self.build_image_block(child_el) {
                                Self::flush_cell_inline_buf(inline_buf, segments);
                                if let Some(span) = Self::format_cell_media_span(&img_block) {
                                    segments.push(vec![span]);
                                }
                            }
                        }
                        "object" => {
                            if let Some(att_block) = self.build_attachment_block(child_el) {
                                Self::flush_cell_inline_buf(inline_buf, segments);
                                if let Some(span) = Self::format_cell_media_span(&att_block) {
                                    segments.push(vec![span]);
                                }
                            }
                        }
                        "br" => {
                            push_raw_span(inline_buf, "\n", &TextStyleFlags::default());
                        }
                        "b" | "strong" => {
                            next.bold = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "i" | "em" => {
                            next.italic = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "u" => {
                            next.underline = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "s" | "del" | "strike" => {
                            next.strike = true;
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        "code" => {
                            next.code = true;
                            let raw = collect_raw_text(child_el);
                            if !raw.is_empty() {
                                push_raw_span(inline_buf, &raw, &next);
                            }
                        }
                        "a" => {
                            if let Some(href) = non_empty_attr(child_el, "href") {
                                next.link_url = Some(href);
                            }
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                        _ => {
                            self.walk_table_cell_children(child_el, &next, segments, inline_buf);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_nested_table_segments(
        &mut self,
        table_el: ElementRef<'_>,
        style: &TextStyleFlags,
        segments: &mut Vec<Vec<RichSpan>>,
    ) {
        let mut collect_row = |this: &mut Self, tr_el: ElementRef<'_>| {
            if let Some((cells, _)) = this.parse_table_row(tr_el, style) {
                let mut row_spans: Vec<RichSpan> = Vec::new();
                for cell in cells {
                    if spans_are_blank(&cell) {
                        continue;
                    }
                    if !row_spans.is_empty() {
                        push_raw_span(&mut row_spans, " ", &TextStyleFlags::default());
                    }
                    for sp in cell {
                        push_raw_span(&mut row_spans, &sp.text, &sp.style);
                    }
                }
                if !spans_are_blank(&row_spans) {
                    segments.push(trim_spans(row_spans));
                }
            }
        };

        for child in table_el.children() {
            let Some(child_el) = ElementRef::wrap(child) else {
                continue;
            };
            match child_el.value().name() {
                "thead" | "tbody" | "tfoot" => {
                    for tr_node in child_el.children() {
                        if let Some(tr_el) = ElementRef::wrap(tr_node) {
                            if tr_el.value().name() == "tr" {
                                collect_row(self, tr_el);
                            }
                        }
                    }
                }
                "tr" => {
                    collect_row(self, child_el);
                }
                _ => {}
            }
        }
    }

    fn parse_table_cell(
        &mut self,
        cell_el: ElementRef<'_>,
        style: &TextStyleFlags,
    ) -> Vec<RichSpan> {
        let mut segments: Vec<Vec<RichSpan>> = Vec::new();
        let mut inline_buf: Vec<RichSpan> = Vec::new();
        self.walk_table_cell_children(cell_el, style, &mut segments, &mut inline_buf);
        Self::flush_cell_inline_buf(&mut inline_buf, &mut segments);

        let mut joined: Vec<RichSpan> = Vec::new();
        for (idx, seg) in segments.into_iter().enumerate() {
            if idx > 0 {
                push_raw_span(&mut joined, " / ", &TextStyleFlags::default());
            }
            for mut sp in seg {
                if sp.text.contains('\n') {
                    sp.text = sp.text.replace('\n', " / ");
                }
                push_raw_span(&mut joined, &sp.text, &sp.style);
            }
        }
        trim_spans(joined)
    }

    fn build_image_block(&mut self, el_ref: ElementRef<'_>) -> Option<OnenoteBlock> {
        let el = el_ref.value();
        let src_attr = non_empty_attr(el_ref, "src");
        let fullres_url = non_empty_attr(el_ref, "data-fullres-src");

        // Ignore OneNote tag icon or spacer images with empty src (unless fullres is explicitly given).
        if src_attr.is_none() && fullres_url.is_none() {
            return None;
        }
        if src_attr.is_none() && el.attr("src").is_some() && fullres_url.is_none() {
            return None;
        }

        let width = parse_dimension_px(el.attr("width"));
        let height = parse_dimension_px(el.attr("height"));
        if width == Some(0) || height == Some(0) || (width == Some(1) && height == Some(1)) {
            return None;
        }

        let effective_src = fullres_url.clone().or(src_attr)?;
        let mime_type =
            non_empty_attr(el_ref, "data-src-type").unwrap_or_else(|| "image/png".to_string());
        let alt = non_empty_attr(el_ref, "alt");
        let element_id = non_empty_attr(el_ref, "id");
        let tag = parse_data_tag(el.attr("data-tag"));

        let is_image = crate::img_preview::is_image_mime_or_name(&mime_type, None);
        let resource_index = self.resources.len();
        self.resources.push(OnenoteResource {
            element_id: element_id.clone(),
            resource_url: effective_src.clone(),
            fullres_url,
            mime_type,
            file_name: None,
            is_image,
            alt_text: alt.clone(),
        });

        Some(OnenoteBlock {
            element_id,
            tag,
            raw_html: None,
            kind: OnenoteBlockKind::Image {
                resource_index,
                src: effective_src,
                alt,
                width,
                height,
            },
        })
    }

    fn build_attachment_block(&mut self, el_ref: ElementRef<'_>) -> Option<OnenoteBlock> {
        let el = el_ref.value();
        let src = non_empty_attr(el_ref, "data").or_else(|| non_empty_attr(el_ref, "src"));
        let name_attr =
            non_empty_attr(el_ref, "data-attachment").or_else(|| non_empty_attr(el_ref, "name"));

        if src.is_none() && name_attr.is_none() {
            return None;
        }

        let src = src.unwrap_or_default();
        let name = name_attr.unwrap_or_else(|| "attachment".to_string());
        let mime_type = non_empty_attr(el_ref, "type")
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let element_id = non_empty_attr(el_ref, "id");
        let tag = parse_data_tag(el.attr("data-tag"));

        let resource_index = self.resources.len();
        self.resources.push(OnenoteResource {
            element_id: element_id.clone(),
            resource_url: src.clone(),
            fullres_url: None,
            mime_type: mime_type.clone(),
            file_name: Some(name.clone()),
            is_image: false,
            alt_text: None,
        });

        Some(OnenoteBlock {
            element_id,
            tag,
            raw_html: None,
            kind: OnenoteBlockKind::Attachment {
                resource_index,
                name,
                src,
                mime_type,
            },
        })
    }

    fn collect_inline(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
    ) -> InlineCollectResult {
        let mut spans = Vec::new();
        let mut media_blocks = Vec::new();
        self.walk_inline_children(
            parent,
            style,
            skip_nested_lists,
            &mut spans,
            &mut media_blocks,
        );
        InlineCollectResult {
            spans,
            media_blocks,
        }
    }

    fn walk_inline_children(
        &mut self,
        parent: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
        spans: &mut Vec<RichSpan>,
        media_blocks: &mut Vec<OnenoteBlock>,
    ) {
        for child in parent.children() {
            match child.value() {
                Node::Text(t) => {
                    push_inline_text(spans, t.text.as_ref(), style);
                }
                Node::Element(_) => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        self.walk_inline_element(
                            child_el,
                            style,
                            skip_nested_lists,
                            spans,
                            media_blocks,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn walk_inline_element(
        &mut self,
        el_ref: ElementRef<'_>,
        style: &TextStyleFlags,
        skip_nested_lists: bool,
        spans: &mut Vec<RichSpan>,
        media_blocks: &mut Vec<OnenoteBlock>,
    ) {
        let el = el_ref.value();
        let tag_name = el.name();

        if skip_nested_lists && matches!(tag_name, "ul" | "ol") {
            return;
        }
        if is_ignored_noise_tag(tag_name) || tag_name == "table" || has_display_none(el) {
            return;
        }

        let mut next = apply_css_style(style, el.attr("style"));

        match tag_name {
            "br" => {
                push_raw_span(spans, "\n", &TextStyleFlags::default());
            }
            "b" | "strong" => {
                next.bold = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "i" | "em" => {
                next.italic = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "u" => {
                next.underline = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "s" | "del" | "strike" => {
                next.strike = true;
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "code" => {
                next.code = true;
                let raw = collect_raw_text(el_ref);
                if !raw.is_empty() {
                    push_raw_span(spans, &raw, &next);
                }
            }
            "a" => {
                if let Some(href) = non_empty_attr(el_ref, "href") {
                    next.link_url = Some(href);
                }
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            "img" => {
                if let Some(img_block) = self.build_image_block(el_ref) {
                    media_blocks.push(img_block);
                }
            }
            "object" => {
                if let Some(att_block) = self.build_attachment_block(el_ref) {
                    media_blocks.push(att_block);
                }
            }
            "p" | "div" => {
                if !spans_are_blank(spans)
                    && !spans
                        .last()
                        .map(|s| s.text.ends_with('\n'))
                        .unwrap_or(false)
                {
                    push_raw_span(spans, "\n", &TextStyleFlags::default());
                }
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
            _ => {
                self.walk_inline_children(el_ref, &next, skip_nested_lists, spans, media_blocks);
            }
        }
    }

    fn flush_loose_paragraph(
        &mut self,
        element_id: Option<String>,
        block_tag: Option<OnenoteTagKind>,
    ) {
        let spans = std::mem::take(&mut self.loose_spans);
        if !spans_are_blank(&spans) || block_tag.is_some() {
            self.blocks.push(OnenoteBlock {
                element_id,
                tag: block_tag,
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: trim_spans(spans),
                },
            });
        }
    }
}

fn normalize_xhtml_for_html5ever(raw: &str) -> Cow<'_, str> {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut last_copied = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            if let Some(end_c) = raw[i + 4..].find("-->") {
                i += 4 + end_c + 3;
                continue;
            } else {
                break;
            }
        }
        if raw[i..].starts_with("<![CDATA[") {
            if let Some(end_cd) = raw[i + 9..].find("]]>") {
                i += 9 + end_cd + 3;
                continue;
            } else {
                break;
            }
        }
        if i + 1 < bytes.len() && matches!(bytes[i + 1], b'/' | b'!' | b'?') {
            i += 2;
            continue;
        }

        let name_start = i + 1;
        if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut p = name_start;
        while p < bytes.len()
            && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-' || bytes[p] == b':')
        {
            p += 1;
        }
        let tag_name = &raw[name_start..p];

        while p < bytes.len() {
            if bytes[p] == b'"' || bytes[p] == b'\'' {
                let q = bytes[p];
                p += 1;
                while p < bytes.len() && bytes[p] != q {
                    p += 1;
                }
                if p < bytes.len() {
                    p += 1;
                }
            } else if bytes[p] == b'/' && p + 1 < bytes.len() && bytes[p + 1] == b'>' {
                if !is_html5_void_tag(tag_name) {
                    if out.is_empty() {
                        out.reserve(raw.len() + 64);
                    }
                    let head = raw[last_copied..p].trim_end_matches(' ');
                    out.push_str(head);
                    out.push('>');
                    out.push_str("</");
                    out.push_str(tag_name);
                    out.push('>');
                    last_copied = p + 2;
                }
                p += 2;
                break;
            } else if bytes[p] == b'>' {
                p += 1;
                break;
            } else if bytes[p] == b'<' {
                break;
            } else {
                p += 1;
            }
        }
        i = p;
    }

    if last_copied == 0 {
        Cow::Borrowed(raw)
    } else {
        out.push_str(&raw[last_copied..]);
        Cow::Owned(out)
    }
}

fn is_html5_void_tag(tag_name: &str) -> bool {
    const VOID_TAGS: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta",
        "param", "source", "track", "wbr",
    ];
    VOID_TAGS
        .iter()
        .any(|&void_tag| tag_name.eq_ignore_ascii_case(void_tag))
}

fn parse_data_tag(attr: Option<&str>) -> Option<OnenoteTagKind> {
    let raw = attr?.trim();
    if raw.is_empty() {
        return None;
    }

    let parts: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }

    // Give `to-do` priority when comma-separated tags exist so checkbox toggling works reliably.
    for part in &parts {
        if part.eq_ignore_ascii_case("to-do:completed") {
            return Some(OnenoteTagKind::Todo { completed: true });
        }
        if part.eq_ignore_ascii_case("to-do") {
            return Some(OnenoteTagKind::Todo { completed: false });
        }
    }

    let first = parts[0];
    if first.eq_ignore_ascii_case("important") {
        Some(OnenoteTagKind::Important)
    } else if first.eq_ignore_ascii_case("question") {
        Some(OnenoteTagKind::Question)
    } else if first.eq_ignore_ascii_case("critical") {
        Some(OnenoteTagKind::Critical)
    } else if first.eq_ignore_ascii_case("highlight") {
        Some(OnenoteTagKind::Highlight)
    } else if first.eq_ignore_ascii_case("idea") {
        Some(OnenoteTagKind::Idea)
    } else {
        Some(OnenoteTagKind::Custom(first.to_string()))
    }
}

fn is_ignored_noise_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "head"
            | "title"
            | "meta"
            | "script"
            | "style"
            | "link"
            | "noscript"
            | "template"
            | "xml"
            | "o:p"
            | "svg"
            | "canvas"
    )
}

fn has_display_none(el: &scraper::node::Element) -> bool {
    if el.attr("hidden").is_some() {
        return true;
    }
    let Some(raw) = el.attr("style") else {
        return false;
    };
    for decl in raw.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("display") {
            let val = v.trim().to_ascii_lowercase();
            let val = val.strip_suffix("!important").unwrap_or(&val).trim();
            if val == "none" {
                return true;
            }
        }
    }
    false
}

fn apply_css_style(base: &TextStyleFlags, style_attr: Option<&str>) -> TextStyleFlags {
    let mut next = base.clone();
    let Some(raw) = style_attr else {
        return next;
    };

    for decl in raw.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let prop = k.trim().to_ascii_lowercase();
        let val = v.trim().to_ascii_lowercase();
        match prop.as_str() {
            "font-weight" => {
                if val.contains("bold") || matches!(val.as_str(), "700" | "800" | "900") {
                    next.bold = true;
                } else if matches!(val.as_str(), "normal" | "400") {
                    next.bold = false;
                }
            }
            "font-style" => {
                if val.contains("italic") || val.contains("oblique") {
                    next.italic = true;
                } else if val == "normal" {
                    next.italic = false;
                }
            }
            "text-decoration" | "text-decoration-line" => {
                if val == "none" {
                    next.underline = false;
                    next.strike = false;
                } else {
                    if val.contains("underline") {
                        next.underline = true;
                    }
                    if val.contains("line-through") {
                        next.strike = true;
                    }
                }
            }
            "font-family" if is_monospace_font_value(&val) => {
                next.code = true;
            }
            _ => {}
        }
    }

    next
}

fn is_monospace_style(style_attr: Option<&str>) -> bool {
    let Some(raw) = style_attr else {
        return false;
    };
    for decl in raw.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case("font-family")
                && is_monospace_font_value(&v.trim().to_ascii_lowercase())
            {
                return true;
            }
        }
    }
    false
}

fn is_monospace_font_value(lower_val: &str) -> bool {
    const MONO_FAMILIES: &[&str] = &[
        "consolas",
        "monospace",
        "courier",
        "menlo",
        "monaco",
        "fira code",
        "jetbrains mono",
        "source code pro",
        "cascadia",
    ];
    MONO_FAMILIES.iter().any(|f| lower_val.contains(f))
}

fn is_all_bold_header_row(cells: &[Vec<RichSpan>]) -> bool {
    if cells.is_empty() {
        return false;
    }
    let mut has_non_empty = false;
    for cell in cells {
        for sp in cell {
            if !sp.text.trim().is_empty() {
                has_non_empty = true;
                if !sp.style.bold {
                    return false;
                }
            }
        }
    }
    has_non_empty
}

fn detect_code_lang(el_ref: ElementRef<'_>) -> Option<String> {
    let el = el_ref.value();
    if let Some(lang) = el
        .attr("data-lang")
        .or_else(|| el.attr("lang"))
        .and_then(non_empty_str)
    {
        return Some(lang);
    }
    if let Some(lang) = lang_from_class(el.attr("class")) {
        return Some(lang);
    }
    for child in el_ref.children() {
        if let Node::Element(child_el) = child.value() {
            if child_el.name() == "code" {
                if let Some(lang) = child_el
                    .attr("data-lang")
                    .or_else(|| child_el.attr("lang"))
                    .and_then(non_empty_str)
                {
                    return Some(lang);
                }
                if let Some(lang) = lang_from_class(child_el.attr("class")) {
                    return Some(lang);
                }
            }
        }
    }
    None
}

fn lang_from_class(class_attr: Option<&str>) -> Option<String> {
    let classes = class_attr?;
    for cls in classes.split_whitespace() {
        if let Some(rest) = cls
            .strip_prefix("language-")
            .or_else(|| cls.strip_prefix("lang-"))
        {
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn parse_dimension_px(attr: Option<&str>) -> Option<u32> {
    let s = attr?.trim();
    if s.is_empty() {
        return None;
    }
    let stripped = s.strip_suffix("px").unwrap_or(s).trim();
    if let Ok(v) = stripped.parse::<u32>() {
        return Some(v);
    }
    if let Ok(f) = stripped.parse::<f64>() {
        if f >= 0.0 {
            return Some(f.round() as u32);
        }
    }
    None
}

fn non_empty_attr(el_ref: ElementRef<'_>, name: &str) -> Option<String> {
    el_ref.value().attr(name).and_then(non_empty_str)
}

fn non_empty_str(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn collect_raw_text(el_ref: ElementRef<'_>) -> String {
    let mut out = String::new();
    collect_raw_text_inner(el_ref, &mut out);
    out
}

fn collect_raw_text_inner(el_ref: ElementRef<'_>, out: &mut String) {
    for child in el_ref.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t.text.as_ref()),
            Node::Element(el) => {
                if el.name() == "br" {
                    out.push('\n');
                } else if let Some(child_el) = ElementRef::wrap(child) {
                    collect_raw_text_inner(child_el, out);
                    if matches!(el.name(), "p" | "div") && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            _ => {}
        }
    }
}

fn collapse_html_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn push_inline_text(spans: &mut Vec<RichSpan>, raw: &str, style: &TextStyleFlags) {
    let collapsed = collapse_html_whitespace(raw);
    if collapsed.is_empty() {
        return;
    }
    let prev_ends_ws = spans.is_empty()
        || spans
            .last()
            .map(|s| s.text.ends_with('\n') || s.text.ends_with(' '))
            .unwrap_or(false);

    let to_push = if collapsed == " " && prev_ends_ws {
        return;
    } else if prev_ends_ws {
        collapsed.trim_start().to_string()
    } else {
        collapsed
    };

    if !to_push.is_empty() {
        push_raw_span(spans, &to_push, style);
    }
}

fn push_raw_span(spans: &mut Vec<RichSpan>, text: &str, style: &TextStyleFlags) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if &last.style == style {
            last.text.push_str(text);
            return;
        }
    }
    spans.push(RichSpan {
        text: text.to_string(),
        style: style.clone(),
    });
}

fn spans_are_blank(spans: &[RichSpan]) -> bool {
    spans.iter().all(|s| s.text.trim().is_empty())
}

fn trim_spans(mut spans: Vec<RichSpan>) -> Vec<RichSpan> {
    while let Some(first) = spans.first_mut() {
        let trimmed = first.text.trim_start_matches([' ', '\t', '\n', '\r']);
        if trimmed.is_empty() {
            spans.remove(0);
        } else {
            first.text = trimmed.to_string();
            break;
        }
    }
    while let Some(last) = spans.last_mut() {
        let trimmed = last.text.trim_end_matches([' ', '\t', '\n', '\r']);
        if trimmed.is_empty() {
            spans.pop();
        } else {
            last.text = trimmed.to_string();
            break;
        }
    }
    spans
}

fn spans_to_plain(spans: &[RichSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

pub fn spans_to_markdown(spans: &[RichSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let mut formatted = if span.style.code {
            if span.text.contains('`') {
                format!("`` {} ``", span.text)
            } else {
                format!("`{}`", span.text)
            }
        } else {
            span.text.clone()
        };

        if span.style.bold && !span.style.code {
            formatted = format!("**{formatted}**");
        }
        if span.style.italic && !span.style.code {
            formatted = format!("*{formatted}*");
        }
        if span.style.strike && !span.style.code {
            formatted = format!("~~{formatted}~~");
        }
        if span.style.underline && !span.style.code {
            formatted = format!("<u>{formatted}</u>");
        }
        if let Some(url) = &span.style.link_url {
            formatted = format!("[{formatted}]({url})");
        }
        out.push_str(&formatted);
    }
    out
}

fn spans_to_onenote_xhtml(spans: &[RichSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let inner = escape_xml(&span.text).replace('\n', "<br />");
        let mut chunk = if span.style.code {
            format!("<code>{inner}</code>")
        } else {
            inner
        };
        if span.style.bold && !span.style.code {
            chunk = format!("<b>{chunk}</b>");
        }
        if span.style.italic && !span.style.code {
            chunk = format!("<i>{chunk}</i>");
        }
        if span.style.underline && !span.style.code {
            chunk = format!("<u>{chunk}</u>");
        }
        if span.style.strike && !span.style.code {
            chunk = format!("<s>{chunk}</s>");
        }
        if let Some(url) = &span.style.link_url {
            chunk = format!("<a href=\"{}\">{chunk}</a>", escape_xml_attr(url));
        }
        out.push_str(&chunk);
    }
    out
}

fn render_table_to_markdown(headers: &[Vec<RichSpan>], rows: &[Vec<Vec<RichSpan>>]) -> String {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return String::new();
    }

    let format_row = |cells: &[Vec<RichSpan>], strip_outer_bold: bool| -> String {
        let mut cols = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            let cell_md = cells
                .get(idx)
                .map(|spans| {
                    if strip_outer_bold {
                        let plain_headers: Vec<RichSpan> = spans
                            .iter()
                            .map(|sp| {
                                let mut c = sp.clone();
                                c.style.bold = false;
                                c
                            })
                            .collect();
                        spans_to_markdown(&plain_headers)
                    } else {
                        spans_to_markdown(spans)
                    }
                })
                .unwrap_or_default();
            let escaped = cell_md.trim().replace('|', "\\|").replace('\n', "<br />");
            cols.push(escaped);
        }
        format!("| {} |", cols.join(" | "))
    };

    let sep_row = format!("| {} |", vec!["---"; col_count].join(" | "));
    let mut lines = Vec::new();

    if !headers.is_empty() {
        lines.push(format_row(headers, true));
        lines.push(sep_row);
        for r in rows {
            lines.push(format_row(r, false));
        }
    } else if let Some((first, rest)) = rows.split_first() {
        lines.push(format_row(first, false));
        lines.push(sep_row);
        for r in rest {
            lines.push(format_row(r, false));
        }
    }

    lines.join("\n")
}

fn tag_inline_prefix_md(tag: &OnenoteTagKind) -> String {
    match tag {
        OnenoteTagKind::Todo { completed: false } => "[ ] ".to_string(),
        OnenoteTagKind::Todo { completed: true } => "[x] ".to_string(),
        OnenoteTagKind::Important => "[★] ".to_string(),
        OnenoteTagKind::Question => "[?] ".to_string(),
        OnenoteTagKind::Critical => "[!] ".to_string(),
        OnenoteTagKind::Highlight => "[==] ".to_string(),
        OnenoteTagKind::Idea => "[💡] ".to_string(),
        OnenoteTagKind::Custom(c) => format!("[{c}] "),
    }
}

fn tag_inline_prefix_plain(tag: &OnenoteTagKind) -> String {
    tag_inline_prefix_md(tag)
}

// ---------------------------------------------------------------------------
// 2. GFM Markdown -> Valid OneNote XHTML Fragment Compiler (pulldown-cmark)
// ---------------------------------------------------------------------------

/// Converts GitHub-flavored Markdown + inline image references into a clean,
/// valid OneNote XHTML fragment (with self-closing `<br />`, `<hr />`, `<img ... />`).
pub fn markdown_to_onenote_html_fragment(
    markdown: &str,
    inline_images: &[InlineImageUpload],
) -> String {
    let normalized = markdown.replace("\r\n", "\n");
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_GFM;

    let mut compiler = OnenoteXhtmlCompiler::default();
    let stream = TextMergeStream::new(Parser::new_ext(&normalized, opts));
    for event in stream {
        compiler.handle_event(event);
    }
    let mut fragment = compiler.finish();

    // Append any inline_images not already referenced via `name:{temp_id}`
    for img in inline_images {
        let escaped_id = escape_xml_attr(img.temp_id.trim());
        if escaped_id.is_empty() {
            continue;
        }
        let needle = format!("src=\"name:{escaped_id}\"");
        if !fragment.contains(&needle) {
            let alt = img
                .file_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(img.temp_id.trim());
            fragment.push_str(&format!(
                "<p><img src=\"name:{escaped_id}\" alt=\"{}\" /></p>",
                escape_xml_attr(alt)
            ));
        }
    }

    fragment
}

#[derive(Debug)]
struct RenderedListItem {
    task_tag: Option<&'static str>,
    html: String,
    has_nested_block: bool,
}

#[derive(Debug)]
struct ParagraphState {
    segments: Vec<(Option<&'static str>, String)>,
    current_tag: Option<&'static str>,
    current_html: String,
    at_line_start: bool,
    pending_soft_break: bool,
    allow_tag_split: bool,
    open_u: usize,
}

impl ParagraphState {
    fn new(allow_tag_split: bool) -> Self {
        Self {
            segments: Vec::new(),
            current_tag: None,
            current_html: String::new(),
            at_line_start: true,
            pending_soft_break: false,
            allow_tag_split,
            open_u: 0,
        }
    }

    fn flush_pending_break(&mut self) {
        if self.pending_soft_break {
            self.current_html.push_str("<br />");
            self.pending_soft_break = false;
        }
    }

    fn close_open_u(&mut self) {
        while self.open_u > 0 {
            self.current_html.push_str("</u>");
            self.open_u -= 1;
        }
    }

    fn finish(mut self) -> Vec<(Option<&'static str>, String)> {
        self.close_open_u();
        if !self.current_html.is_empty() || self.current_tag.is_some() || self.segments.is_empty() {
            self.segments.push((self.current_tag, self.current_html));
        }
        self.segments
    }
}

#[derive(Debug)]
struct BlockQuoteState {
    kind: Option<BlockQuoteKind>,
    buf: String,
    para_count: usize,
    has_non_para_block: bool,
    first_para_inner: Option<String>,
    seen_any_content: bool,
}

#[derive(Debug)]
struct ListState {
    ordered: bool,
    start: Option<u64>,
    is_top_level: bool,
    items: Vec<RenderedListItem>,
}

#[derive(Debug)]
struct ListItemState {
    task_tag: Option<&'static str>,
    buf: String,
    para_count: usize,
    has_nested_block: bool,
    open_u: usize,
}

#[derive(Debug)]
struct HeadingState {
    level: u8,
    tag_attr: Option<&'static str>,
    buf: String,
    at_start: bool,
    open_u: usize,
}

#[derive(Debug)]
struct CodeBlockState {
    lang: String,
    buf: String,
}

#[derive(Debug)]
struct ImageCapture {
    dest_url: String,
    alt: String,
}

#[derive(Debug)]
enum ContainerFrame {
    BlockQuote(BlockQuoteState),
    List(ListState),
    ListItem(ListItemState),
    Heading(HeadingState),
    Paragraph(ParagraphState),
    CodeBlock(CodeBlockState),
    Table {
        buf: String,
        in_head: bool,
        cell_open_u: usize,
    },
}

#[derive(Default)]
struct OnenoteXhtmlCompiler {
    root: String,
    frames: Vec<ContainerFrame>,
    inline_depth: usize,
    link_open_stack: Vec<bool>,
    image_capture: Option<ImageCapture>,
}

impl OnenoteXhtmlCompiler {
    fn finish(mut self) -> String {
        while let Some(frame) = self.frames.pop() {
            self.finalize_frame(frame);
        }
        self.root
    }

    fn append_block_html(&mut self, html: &str) {
        if let Some(parent) = self.frames.last_mut() {
            match parent {
                ContainerFrame::BlockQuote(bq) => {
                    bq.seen_any_content = true;
                    bq.has_non_para_block = true;
                    bq.buf.push_str(html);
                }
                ContainerFrame::ListItem(item) => {
                    item.has_nested_block = true;
                    item.buf.push_str(html);
                }
                ContainerFrame::Table { buf, .. } => buf.push_str(html),
                ContainerFrame::Paragraph(p) => {
                    p.flush_pending_break();
                    p.at_line_start = false;
                    p.current_html.push_str(html);
                }
                ContainerFrame::Heading(h) => {
                    h.at_start = false;
                    h.buf.push_str(html);
                }
                ContainerFrame::CodeBlock(cb) => cb.buf.push_str(html),
                ContainerFrame::List(_) => self.root.push_str(html),
            }
        } else {
            self.root.push_str(html);
        }
    }

    fn append_inline_raw(&mut self, html: &str) {
        if let Some(frame) = self.frames.last_mut() {
            match frame {
                ContainerFrame::Paragraph(p) => {
                    p.flush_pending_break();
                    p.at_line_start = false;
                    p.current_html.push_str(html);
                }
                ContainerFrame::Heading(h) => {
                    h.at_start = false;
                    h.buf.push_str(html);
                }
                ContainerFrame::ListItem(item) => {
                    item.buf.push_str(html);
                }
                ContainerFrame::Table { buf, .. } => {
                    buf.push_str(html);
                }
                ContainerFrame::BlockQuote(bq) => {
                    bq.seen_any_content = true;
                    bq.buf.push_str(html);
                }
                ContainerFrame::CodeBlock(cb) => cb.buf.push_str(html),
                ContainerFrame::List(_) => self.root.push_str(html),
            }
        } else {
            self.root.push_str(html);
        }
    }

    fn open_u_mut(&mut self) -> Option<&mut usize> {
        match self.frames.last_mut() {
            Some(ContainerFrame::Paragraph(p)) => Some(&mut p.open_u),
            Some(ContainerFrame::Heading(h)) => Some(&mut h.open_u),
            Some(ContainerFrame::ListItem(item)) => Some(&mut item.open_u),
            Some(ContainerFrame::Table { cell_open_u, .. }) => Some(cell_open_u),
            _ => None,
        }
    }

    fn handle_event(&mut self, event: Event<'_>) {
        // When capturing image alt text, collect plain text/code into `image_capture.alt`.
        if self.image_capture.is_some() {
            match event {
                Event::Text(t) | Event::Code(t) => {
                    if let Some(ref mut img) = self.image_capture {
                        img.alt.push_str(&t);
                    }
                    return;
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some(ref mut img) = self.image_capture {
                        img.alt.push(' ');
                    }
                    return;
                }
                Event::End(TagEnd::Image) => {
                    if let Some(img) = self.image_capture.take() {
                        if is_safe_onenote_image_src(&img.dest_url) {
                            let tag = format!(
                                "<img src=\"{}\" alt=\"{}\" />",
                                escape_xml_attr(&img.dest_url),
                                escape_xml_attr(&img.alt)
                            );
                            self.append_inline_raw(&tag);
                        } else if !img.alt.is_empty() {
                            self.append_inline_raw(&escape_xml(&img.alt));
                        }
                    }
                    return;
                }
                _ => return,
            }
        }

        match event {
            Event::Start(tag) => self.handle_start_tag(tag),
            Event::End(tag_end) => self.handle_end_tag(tag_end),
            Event::Text(text) => self.handle_text(&text),
            Event::Code(code) => {
                let html = format!("<code>{}</code>", escape_xml(&code));
                self.append_inline_raw(&html);
            }
            Event::SoftBreak => {
                if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
                    if p.allow_tag_split && self.inline_depth == 0 {
                        p.pending_soft_break = true;
                        p.at_line_start = true;
                    } else if !p.current_html.is_empty() || !p.at_line_start {
                        p.current_html.push_str("<br />");
                    }
                } else if matches!(self.frames.last(), Some(ContainerFrame::CodeBlock(_))) {
                    if let Some(ContainerFrame::CodeBlock(cb)) = self.frames.last_mut() {
                        cb.buf.push('\n');
                    }
                } else {
                    self.append_inline_raw("<br />");
                }
            }
            Event::HardBreak => {
                self.append_inline_raw("<br />");
            }
            Event::Rule => {
                self.append_block_html("<hr />");
            }
            Event::TaskListMarker(checked) => {
                let tag = if checked { "to-do:completed" } else { "to-do" };
                for frame in self.frames.iter_mut().rev() {
                    if let ContainerFrame::ListItem(item) = frame {
                        if item.task_tag.is_none() {
                            item.task_tag = Some(tag);
                        }
                        break;
                    }
                }
            }
            Event::InlineHtml(raw) => {
                let trimmed = raw.trim();
                if is_inline_br_tag(trimmed) {
                    self.append_inline_raw("<br />");
                } else if trimmed.eq_ignore_ascii_case("<u>") {
                    self.append_inline_raw("<u>");
                    if let Some(u) = self.open_u_mut() {
                        *u += 1;
                    }
                } else if trimmed.eq_ignore_ascii_case("</u>") {
                    let can_close = self.open_u_mut().is_some_and(|u| {
                        if *u > 0 {
                            *u -= 1;
                            true
                        } else {
                            false
                        }
                    });
                    if can_close {
                        self.append_inline_raw("</u>");
                    }
                } else {
                    self.append_inline_raw(&escape_xml(&raw));
                }
            }
            Event::Html(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return;
                }
                if is_inline_br_tag(trimmed) {
                    if self.frames.is_empty() {
                        self.append_block_html("<p><br /></p>");
                    } else {
                        self.append_inline_raw("<br />");
                    }
                } else if self.frames.is_empty()
                    || matches!(
                        self.frames.last(),
                        Some(ContainerFrame::BlockQuote(_) | ContainerFrame::ListItem(_))
                    )
                {
                    let escaped = format!("<p>{}</p>", escape_xml(trimmed));
                    self.append_block_html(&escaped);
                } else {
                    self.append_inline_raw(&escape_xml(&raw));
                }
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                let html = format!("<code>{}</code>", escape_xml(&math));
                self.append_inline_raw(&html);
            }
            Event::FootnoteReference(label) => {
                let html = format!("<sup>[{}]</sup>", escape_xml(&label));
                self.append_inline_raw(&html);
            }
        }
    }

    fn handle_start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                let allow_tag_split = self.frames.is_empty();
                self.frames
                    .push(ContainerFrame::Paragraph(ParagraphState::new(
                        allow_tag_split,
                    )));
            }
            Tag::Heading { level, .. } => {
                let lvl = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                self.frames.push(ContainerFrame::Heading(HeadingState {
                    level: lvl,
                    tag_attr: None,
                    buf: String::new(),
                    at_start: true,
                    open_u: 0,
                }));
            }
            Tag::BlockQuote(kind) => {
                self.frames
                    .push(ContainerFrame::BlockQuote(BlockQuoteState {
                        kind,
                        buf: String::new(),
                        para_count: 0,
                        has_non_para_block: false,
                        first_para_inner: None,
                        seen_any_content: false,
                    }));
            }
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.frames.push(ContainerFrame::CodeBlock(CodeBlockState {
                    lang,
                    buf: String::new(),
                }));
            }
            Tag::List(start) => {
                let is_top_level = self.frames.is_empty();
                self.frames.push(ContainerFrame::List(ListState {
                    ordered: start.is_some(),
                    start,
                    is_top_level,
                    items: Vec::new(),
                }));
            }
            Tag::Item => {
                self.frames.push(ContainerFrame::ListItem(ListItemState {
                    task_tag: None,
                    buf: String::new(),
                    para_count: 0,
                    has_nested_block: false,
                    open_u: 0,
                }));
            }
            Tag::Table(_) => {
                self.frames.push(ContainerFrame::Table {
                    buf: String::from("<table border=\"1\">"),
                    in_head: false,
                    cell_open_u: 0,
                });
            }
            Tag::TableHead => {
                if let Some(ContainerFrame::Table { buf, in_head, .. }) = self.frames.last_mut() {
                    *in_head = true;
                    buf.push_str("<tr>");
                }
            }
            Tag::TableRow => {
                if let Some(ContainerFrame::Table { buf, .. }) = self.frames.last_mut() {
                    buf.push_str("<tr>");
                }
            }
            Tag::TableCell => {
                if let Some(ContainerFrame::Table {
                    buf,
                    in_head,
                    cell_open_u,
                }) = self.frames.last_mut()
                {
                    *cell_open_u = 0;
                    buf.push_str(if *in_head { "<th>" } else { "<td>" });
                }
            }
            Tag::Strong => {
                self.append_inline_raw("<strong>");
                self.inline_depth += 1;
            }
            Tag::Emphasis => {
                self.append_inline_raw("<em>");
                self.inline_depth += 1;
            }
            Tag::Strikethrough => {
                self.append_inline_raw("<s>");
                self.inline_depth += 1;
            }
            Tag::Link { dest_url, .. } => {
                let url = dest_url.trim();
                if !url.is_empty() && is_safe_onenote_link_url(url) {
                    let open = format!("<a href=\"{}\">", escape_xml_attr(url));
                    self.append_inline_raw(&open);
                    self.link_open_stack.push(true);
                } else {
                    self.link_open_stack.push(false);
                }
                self.inline_depth += 1;
            }
            Tag::Image { dest_url, .. } => {
                self.image_capture = Some(ImageCapture {
                    dest_url: dest_url.trim().to_string(),
                    alt: String::new(),
                });
            }
            Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript => {}
        }
    }

    fn handle_end_tag(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Strong => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</strong>");
            }
            TagEnd::Emphasis => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</em>");
            }
            TagEnd::Strikethrough => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                self.append_inline_raw("</s>");
            }
            TagEnd::Link => {
                self.inline_depth = self.inline_depth.saturating_sub(1);
                if self.link_open_stack.pop() == Some(true) {
                    self.append_inline_raw("</a>");
                }
            }
            TagEnd::Image => {}
            TagEnd::TableHead => {
                if let Some(ContainerFrame::Table { buf, in_head, .. }) = self.frames.last_mut() {
                    buf.push_str("</tr>");
                    *in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(ContainerFrame::Table { buf, .. }) = self.frames.last_mut() {
                    buf.push_str("</tr>");
                }
            }
            TagEnd::TableCell => {
                if let Some(ContainerFrame::Table {
                    buf,
                    in_head,
                    cell_open_u,
                }) = self.frames.last_mut()
                {
                    while *cell_open_u > 0 {
                        buf.push_str("</u>");
                        *cell_open_u -= 1;
                    }
                    buf.push_str(if *in_head { "</th>" } else { "</td>" });
                }
            }
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::Table => {
                if let Some(frame) = self.frames.pop() {
                    self.finalize_frame(frame);
                }
            }
            TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn handle_text(&mut self, text: &str) {
        if let Some(ContainerFrame::CodeBlock(cb)) = self.frames.last_mut() {
            cb.buf.push_str(text);
            return;
        }

        if let Some(ContainerFrame::Heading(h)) = self.frames.last_mut() {
            if h.at_start && self.inline_depth == 0 {
                h.at_start = false;
                if let Some((tag, rest)) = parse_tag_prefix(text.trim_start()) {
                    h.tag_attr = Some(tag);
                    h.buf.push_str(&escape_xml(rest));
                    return;
                }
            }
            h.at_start = false;
            h.buf.push_str(&escape_xml(text));
            return;
        }

        // Check for inline GFM callout prefix (`> [!note] ...`) at the start of a BlockQuote(None)
        let in_untyped_blockquote_start = self.frames.len() >= 2
            && matches!(self.frames.last(), Some(ContainerFrame::Paragraph(p)) if p.at_line_start && p.current_html.is_empty() && p.segments.is_empty())
            && matches!(
                &self.frames[self.frames.len() - 2],
                ContainerFrame::BlockQuote(bq) if bq.kind.is_none() && !bq.seen_any_content
            );
        if in_untyped_blockquote_start && self.inline_depth == 0 {
            if let Some((callout_kind, rest)) = parse_gfm_callout_prefix(text.trim_start()) {
                let bq_idx = self.frames.len() - 2;
                if let ContainerFrame::BlockQuote(ref mut bq) = self.frames[bq_idx] {
                    bq.kind = Some(callout_kind);
                    bq.seen_any_content = true;
                }
                if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
                    if !rest.is_empty() {
                        p.at_line_start = false;
                        p.current_html.push_str(&escape_xml(rest));
                    }
                }
                return;
            }
        }

        if let Some(ContainerFrame::Paragraph(p)) = self.frames.last_mut() {
            if p.allow_tag_split && p.at_line_start && self.inline_depth == 0 {
                if let Some((tag, rest)) = parse_tag_prefix(text.trim_start()) {
                    if p.pending_soft_break {
                        p.close_open_u();
                        let prev_tag = p.current_tag.take();
                        let prev_html = std::mem::take(&mut p.current_html);
                        if !prev_html.is_empty() || prev_tag.is_some() {
                            p.segments.push((prev_tag, prev_html));
                        }
                        p.pending_soft_break = false;
                    }
                    p.current_tag = Some(tag);
                    p.at_line_start = false;
                    p.current_html.push_str(&escape_xml(rest));
                    return;
                }
            }
            p.flush_pending_break();
            p.at_line_start = false;
            p.current_html.push_str(&escape_xml(text));
            return;
        }

        self.append_inline_raw(&escape_xml(text));
    }

    fn finalize_frame(&mut self, frame: ContainerFrame) {
        match frame {
            ContainerFrame::Paragraph(p) => {
                let segments = p.finish();
                match self.frames.last_mut() {
                    Some(ContainerFrame::BlockQuote(bq)) => {
                        bq.seen_any_content = true;
                        for (tag, inner) in segments {
                            if inner.is_empty() && tag.is_none() {
                                continue;
                            }
                            if bq.para_count == 0 && tag.is_none() {
                                bq.first_para_inner = Some(inner.clone());
                            }
                            bq.para_count += 1;
                            if let Some(t) = tag {
                                bq.buf.push_str(&format!("<p data-tag=\"{t}\">{inner}</p>"));
                            } else {
                                bq.buf.push_str(&format!("<p>{inner}</p>"));
                            }
                        }
                    }
                    Some(ContainerFrame::ListItem(item)) => {
                        for (tag, inner) in segments {
                            if inner.is_empty() && tag.is_none() {
                                continue;
                            }
                            if item.para_count == 0 && item.buf.is_empty() && tag.is_none() {
                                item.buf.push_str(&inner);
                            } else if let Some(t) = tag {
                                item.has_nested_block = true;
                                item.buf
                                    .push_str(&format!("<p data-tag=\"{t}\">{inner}</p>"));
                            } else {
                                item.buf.push_str("<br />");
                                item.buf.push_str(&inner);
                            }
                            item.para_count += 1;
                        }
                    }
                    _ => {
                        let mut out = String::new();
                        for (tag, inner) in segments {
                            if inner.is_empty() && tag.is_none() {
                                continue;
                            }
                            if let Some(t) = tag {
                                out.push_str(&format!("<p data-tag=\"{t}\">{inner}</p>"));
                            } else {
                                out.push_str(&format!("<p>{inner}</p>"));
                            }
                        }
                        self.append_block_html(&out);
                    }
                }
            }
            ContainerFrame::Heading(mut h) => {
                while h.open_u > 0 {
                    h.buf.push_str("</u>");
                    h.open_u -= 1;
                }
                let tag_attr = match h.tag_attr {
                    Some(t) => format!(" data-tag=\"{t}\""),
                    None => String::new(),
                };
                let html = format!("<h{}{tag_attr}>{}</h{}>", h.level, h.buf, h.level);
                self.append_block_html(&html);
            }
            ContainerFrame::BlockQuote(bq) => {
                let html = if let Some(kind) = bq.kind {
                    let (slug, label, border, bg) = gfm_callout_style(kind);
                    format!(
                        "<blockquote data-callout=\"{slug}\" style=\"border-left:4px solid {border};background-color:{bg};padding:8px 12px\"><p><strong>{label}</strong></p>{}</blockquote>",
                        bq.buf
                    )
                } else if !bq.has_non_para_block && bq.para_count == 1 {
                    let inner = bq.first_para_inner.unwrap_or(bq.buf);
                    format!("<blockquote>{inner}</blockquote>")
                } else {
                    format!("<blockquote>{}</blockquote>", bq.buf)
                };
                self.append_block_html(&html);
            }
            ContainerFrame::CodeBlock(cb) => {
                let body = cb.buf.strip_suffix('\n').unwrap_or(&cb.buf);
                let escaped = escape_xml(body);
                let html = if cb.lang.is_empty() {
                    format!("<pre><code>{escaped}</code></pre>")
                } else {
                    format!(
                        "<pre><code class=\"language-{}\">{escaped}</code></pre>",
                        escape_xml_attr(&cb.lang)
                    )
                };
                self.append_block_html(&html);
            }
            ContainerFrame::ListItem(mut item) => {
                while item.open_u > 0 {
                    item.buf.push_str("</u>");
                    item.open_u -= 1;
                }
                let rendered = RenderedListItem {
                    task_tag: item.task_tag,
                    html: item.buf,
                    has_nested_block: item.has_nested_block,
                };
                if let Some(ContainerFrame::List(list)) = self.frames.last_mut() {
                    list.items.push(rendered);
                } else {
                    let tag_attr = rendered
                        .task_tag
                        .map(|t| format!(" data-tag=\"{t}\""))
                        .unwrap_or_default();
                    self.append_block_html(&format!("<li{tag_attr}>{}</li>", rendered.html));
                }
            }
            ContainerFrame::List(list) => {
                let mut html = String::new();
                if list.is_top_level && !list.ordered {
                    let mut ul_open = false;
                    for item in list.items {
                        if let Some(task_tag) = item.task_tag {
                            if !item.has_nested_block {
                                if ul_open {
                                    html.push_str("</ul>");
                                    ul_open = false;
                                }
                                html.push_str(&format!(
                                    "<p data-tag=\"{task_tag}\">{}</p>",
                                    item.html
                                ));
                                continue;
                            }
                        }
                        if !ul_open {
                            html.push_str("<ul>");
                            ul_open = true;
                        }
                        let tag_attr = item
                            .task_tag
                            .map(|t| format!(" data-tag=\"{t}\""))
                            .unwrap_or_default();
                        html.push_str(&format!("<li{tag_attr}>{}</li>", item.html));
                    }
                    if ul_open {
                        html.push_str("</ul>");
                    }
                } else {
                    let open_tag = if list.ordered {
                        match list.start {
                            Some(n) if n != 1 => format!("<ol start=\"{n}\">"),
                            _ => "<ol>".to_string(),
                        }
                    } else {
                        "<ul>".to_string()
                    };
                    html.push_str(&open_tag);
                    for item in list.items {
                        let tag_attr = item
                            .task_tag
                            .map(|t| format!(" data-tag=\"{t}\""))
                            .unwrap_or_default();
                        html.push_str(&format!("<li{tag_attr}>{}</li>", item.html));
                    }
                    html.push_str(if list.ordered { "</ol>" } else { "</ul>" });
                }
                self.append_block_html(&html);
            }
            ContainerFrame::Table { mut buf, .. } => {
                buf.push_str("</table>");
                self.append_block_html(&buf);
            }
        }
    }
}

fn gfm_callout_style(
    kind: BlockQuoteKind,
) -> (&'static str, &'static str, &'static str, &'static str) {
    match kind {
        BlockQuoteKind::Note => ("note", "NOTE", "#0969da", "#ddf4ff"),
        BlockQuoteKind::Tip => ("tip", "TIP", "#1a7f37", "#dafbe1"),
        BlockQuoteKind::Important => ("important", "IMPORTANT", "#8250df", "#fbefff"),
        BlockQuoteKind::Warning => ("warning", "WARNING", "#9a6700", "#fff8c5"),
        BlockQuoteKind::Caution => ("caution", "CAUTION", "#cf222e", "#ffebe9"),
    }
}

fn parse_gfm_callout_prefix(trimmed_start: &str) -> Option<(BlockQuoteKind, &str)> {
    const CALLOUTS: &[(&str, BlockQuoteKind)] = &[
        ("[!NOTE]", BlockQuoteKind::Note),
        ("[!TIP]", BlockQuoteKind::Tip),
        ("[!IMPORTANT]", BlockQuoteKind::Important),
        ("[!WARNING]", BlockQuoteKind::Warning),
        ("[!CAUTION]", BlockQuoteKind::Caution),
    ];
    for &(pfx, kind) in CALLOUTS {
        let matched = trimmed_start
            .get(..pfx.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(pfx));
        if matched {
            let after = &trimmed_start[pfx.len()..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                return Some((kind, after.trim_start()));
            }
        }
    }
    None
}

fn is_inline_br_tag(trimmed: &str) -> bool {
    trimmed.eq_ignore_ascii_case("<br>")
        || trimmed.eq_ignore_ascii_case("<br/>")
        || trimmed.eq_ignore_ascii_case("<br />")
}

fn parse_tag_prefix(trimmed_start: &str) -> Option<(&'static str, &str)> {
    const PREFIXES: &[(&str, &str, bool)] = &[
        ("[★]", "important", false),
        ("[!IMPORTANT]", "important", true),
        ("[?]", "question", false),
        ("[!QUESTION]", "question", true),
        ("[!]", "critical", false),
        ("[!CRITICAL]", "critical", true),
        ("[==]", "highlight", false),
        ("[!HIGHLIGHT]", "highlight", true),
        ("[💡]", "idea", false),
        ("[!IDEA]", "idea", true),
    ];

    for &(pfx, tag_name, ascii_ci) in PREFIXES {
        let matched = if ascii_ci {
            trimmed_start
                .get(..pfx.len())
                .map(|head| head.eq_ignore_ascii_case(pfx))
                .unwrap_or(false)
        } else {
            trimmed_start.starts_with(pfx)
        };
        if matched {
            let after = &trimmed_start[pfx.len()..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                return Some((tag_name, after.trim_start()));
            }
        }
    }
    None
}

fn is_safe_onenote_link_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("onenote:")
}

fn is_safe_onenote_image_src(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("name:")
        || lower.starts_with("data:image/")
}

fn push_xml_escaped_char(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        // Strip disallowed XML 1.0 control characters while keeping \t, \n, \r.
        c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
        c => out.push(c),
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        push_xml_escaped_char(&mut out, ch);
    }
    out
}

fn escape_xml_attr(input: &str) -> String {
    escape_xml(input)
}

// ---------------------------------------------------------------------------
// 3. New Page XHTML / Multipart Payload Compiler (`POST .../sections/{id}/pages`)
// ---------------------------------------------------------------------------

/// Compiles an `OutgoingOnenotePage` into its XHTML document string.
pub fn compile_new_page_xhtml(outgoing: &OutgoingOnenotePage) -> String {
    let escaped_title = escape_xml(outgoing.title.trim());
    let created_iso = Utc::now().to_rfc3339();
    let body_fragment =
        markdown_to_onenote_html_fragment(&outgoing.markdown_body, &outgoing.inline_images);

    format!(
        "<!DOCTYPE html>\n<html>\n  <head>\n    <title>{escaped_title}</title>\n    <meta name=\"created\" content=\"{created_iso}\" />\n  </head>\n  <body>\n    {body_fragment}\n  </body>\n</html>"
    )
}

/// Compiles an `OutgoingOnenotePage` into `(body_bytes, content_type_header)` ready for
/// `POST /{scope}/onenote/sections/{id}/pages`.
pub fn compile_new_page_payload(outgoing: &OutgoingOnenotePage) -> (Vec<u8>, String) {
    let xhtml = compile_new_page_xhtml(outgoing);

    if outgoing.inline_images.is_empty() {
        (
            xhtml.into_bytes(),
            "application/xhtml+xml; charset=utf-8".to_string(),
        )
    } else {
        build_multipart_payload(
            "Presentation",
            "application/xhtml+xml; charset=utf-8",
            xhtml.as_bytes(),
            &outgoing.inline_images,
        )
    }
}

// ---------------------------------------------------------------------------
// 4. Surgical `PATCH` Builders (Todo Toggle, Set Tag, Append, Replace, Edit Page)
// ---------------------------------------------------------------------------

/// Toggles an existing `OnenoteTagKind::Todo` block between unchecked (`to-do`) and
/// completed (`to-do:completed`), preserving all inner links/styles in `raw_html`.
/// Returns `None` if `block.element_id` is absent or `block.tag` is not a `Todo`.
pub fn build_toggle_todo_patch(block: &OnenoteBlock) -> Option<(OnenotePatchCommand, bool)> {
    let Some(OnenoteTagKind::Todo { completed }) = block.tag else {
        return None;
    };
    Some((build_todo_state_patch(block, !completed)?, !completed))
}

/// Set the to-do state while preserving other note tags and inline markup.
pub fn build_todo_state_patch(
    block: &OnenoteBlock,
    completed: bool,
) -> Option<OnenotePatchCommand> {
    let target_id = block.element_id.as_deref()?.trim();
    if target_id.is_empty() || !block.tag.as_ref().is_some_and(OnenoteTagKind::is_todo) {
        return None;
    }

    let updated_html = block
        .raw_html
        .as_deref()
        .and_then(|raw| rewrite_todo_raw_html(raw, completed))
        .unwrap_or_else(|| {
            reconstruct_block_xhtml_with_tag(
                block,
                target_id,
                Some(&OnenoteTagKind::Todo { completed }),
            )
        });

    Some(OnenotePatchCommand {
        target: target_id.to_string(),
        action: "replace".to_string(),
        position: None,
        content: updated_html,
    })
}

/// Sets or clears any `OnenoteTagKind` on a block that has a valid `element_id`,
/// surgically updating `data-tag` on `raw_html` when available.
pub fn build_set_tag_patch(
    block: &OnenoteBlock,
    new_tag: Option<OnenoteTagKind>,
) -> Option<OnenotePatchCommand> {
    let target_id = block.element_id.as_deref()?.trim();
    if target_id.is_empty() {
        return None;
    }

    let updated_html = block
        .raw_html
        .as_deref()
        .and_then(|raw| rewrite_opening_tag_data_tag(raw, TagRewriteMode::Set(new_tag.as_ref())))
        .unwrap_or_else(|| reconstruct_block_xhtml_with_tag(block, target_id, new_tag.as_ref()));

    Some(OnenotePatchCommand {
        target: target_id.to_string(),
        action: "replace".to_string(),
        position: None,
        content: updated_html,
    })
}

/// Builds `(body_bytes, content_type)` to append Markdown (+ optional inline images)
/// to `primary_div_id` (falling back to `"body"` when absent) via `PATCH .../pages/{id}/content`.
pub fn build_append_markdown_payload(
    primary_div_id: Option<&str>,
    markdown: &str,
    inline_images: &[InlineImageUpload],
) -> (Vec<u8>, String) {
    let target = primary_div_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("body");
    let html = markdown_to_onenote_html_fragment(markdown, inline_images);
    let content = if html.is_empty() {
        "<p></p>".to_string()
    } else {
        html
    };

    let cmd = OnenotePatchCommand {
        target: target.to_string(),
        action: "append".to_string(),
        position: None,
        content,
    };
    let json_bytes = serde_json::to_vec(&vec![cmd]).unwrap_or_default();

    if inline_images.is_empty() {
        (json_bytes, "application/json".to_string())
    } else {
        build_multipart_payload("Commands", "application/json", &json_bytes, inline_images)
    }
}

/// Finds a parsed block on a page by its Graph `element_id` (ignoring any leading `#`).
pub fn find_block_by_element_id<'a>(
    detail: &'a OnenotePageDetail,
    element_id: &str,
) -> Option<&'a OnenoteBlock> {
    let clean = element_id.trim().trim_start_matches('#');
    if clean.is_empty() {
        return None;
    }
    detail.blocks.iter().find(|b| {
        b.element_id
            .as_deref()
            .is_some_and(|eid| eid.trim().trim_start_matches('#') == clean)
    })
}

/// Finds a to-do block by `element_id`, also resolving an enclosing `<li>` ID when
/// a replaceable child `<p>` carries the `data-tag`, or a child `<span>`/`<p>` ID when
/// the enclosing `<li>` is the Graph-replaceable target.
pub fn find_todo_block_by_element_id<'a>(
    detail: &'a OnenotePageDetail,
    element_id: &str,
) -> Option<&'a OnenoteBlock> {
    if let Some(blk) = find_block_by_element_id(detail, element_id) {
        return Some(blk);
    }
    let clean = element_id.trim().trim_start_matches('#');
    if clean.is_empty() {
        return None;
    }
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let body = page_body(&doc)?;
    let el = body
        .descendent_elements()
        .find(|e| non_empty_attr(*e, "id").as_deref() == Some(clean))?;
    if el.value().name() == "li" {
        for child in el.children().filter_map(ElementRef::wrap) {
            if matches!(child.value().name(), "span" | "p")
                && parse_data_tag(child.value().attr("data-tag")).is_some()
            {
                if let Some(child_id) = non_empty_attr(child, "id") {
                    if let Some(blk) = find_block_by_element_id(detail, &child_id) {
                        return Some(blk);
                    }
                }
            }
        }
    } else if matches!(el.value().name(), "span" | "p")
        && parse_data_tag(el.value().attr("data-tag")).is_some()
    {
        if let Some(parent_li) = el.parent().and_then(ElementRef::wrap) {
            if parent_li.value().name() == "li" {
                if let Some(li_id) = non_empty_attr(parent_li, "id") {
                    if let Some(blk) = find_block_by_element_id(detail, &li_id) {
                        return Some(blk);
                    }
                }
            }
        }
    }
    None
}

fn normalize_compare_text(input: &str) -> String {
    input.replace("\r\n", "\n").trim().to_string()
}

/// Canonical baseline string for comparing a block before surgical replacement.
pub fn block_baseline_content(block: &OnenoteBlock) -> String {
    onenote_blocks_to_markdown(std::slice::from_ref(block))
}

/// Checks whether a live `OnenoteBlock` still matches an edit-start baseline string
/// (accepts Markdown, plain text, or raw outer XHTML captured from a previous read).
pub fn block_matches_expected(block: &OnenoteBlock, expected: &str) -> bool {
    let exp = normalize_compare_text(expected);
    let md = normalize_compare_text(&onenote_blocks_to_markdown(std::slice::from_ref(block)));
    if md == exp {
        return true;
    }
    let plain = normalize_compare_text(&onenote_blocks_to_plain(std::slice::from_ref(block)));
    if plain == exp {
        return true;
    }
    if let Some(raw) = block.raw_html.as_deref() {
        if normalize_compare_text(raw) == exp {
            return true;
        }
    }
    false
}

/// Compares two parsed snapshots of the same block to determine whether its content or tag changed.
pub fn blocks_have_same_content(a: &OnenoteBlock, b: &OnenoteBlock) -> bool {
    a.tag == b.tag && a.kind == b.kind
}

/// Builds a surgical `replace` `OnenotePatchCommand` for a single `target_element_id`.
pub fn build_replace_block_patch(target_element_id: &str, markdown: &str) -> OnenotePatchCommand {
    let html = markdown_to_onenote_html_fragment(markdown, &[]);
    let content = if html.is_empty() {
        "<p></p>".to_string()
    } else {
        html
    };
    OnenotePatchCommand {
        target: target_element_id.trim().to_string(),
        action: "replace".to_string(),
        position: None,
        content,
    }
}

/// Build a title replacement when the supplied title differs from the live title.
pub fn build_replace_title_patch(
    detail: &OnenotePageDetail,
    title: &str,
) -> Option<OnenotePatchCommand> {
    let title = title.trim();
    if title.is_empty() || title == detail.summary.title {
        return None;
    }
    Some(replace_element("title", escape_xml(title)))
}

fn replace_element(target: &str, content: String) -> OnenotePatchCommand {
    OnenotePatchCommand {
        target: target.to_owned(),
        action: "replace".to_owned(),
        position: None,
        content,
    }
}

fn page_body(doc: &Html) -> Option<ElementRef<'_>> {
    doc.select(&BODY_SELECTOR).next()
}

fn can_replace_element(el: ElementRef<'_>) -> bool {
    match el.value().name() {
        "div" => !el.attr("style").is_some_and(|style| {
            style.split(';').any(|declaration| {
                declaration.split_once(':').is_some_and(|(name, value)| {
                    name.trim().eq_ignore_ascii_case("position")
                        && value.trim().to_ascii_lowercase().starts_with("absolute")
                })
            })
        }),
        "img" | "object" => el
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|p| p.value().name() == "div"),
        "p" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ol" | "ul" | "table" => true,
        _ => false,
    }
}

fn find_replace_element<'a>(doc: &'a Html, target: &str) -> Result<(ElementRef<'a>, String)> {
    let target = target.trim();
    let body = page_body(doc).context("Page XHTML has no body.")?;
    let mut matches = body.descendent_elements().filter(|el| {
        if let Some(id) = target.strip_prefix('#') {
            el.attr("data-id") == Some(id) || el.attr("id") == Some(id)
        } else {
            el.attr("id") == Some(target)
        }
    });
    let el = matches
        .next()
        .with_context(|| format!("Element '{target}' not found in current page XHTML."))?;
    if matches.next().is_some() {
        bail!("Element target '{target}' is ambiguous in current page XHTML.");
    }
    if !can_replace_element(el) {
        bail!(
            "Graph does not support replacing element '{target}' ({}).",
            el.value().name()
        );
    }
    let id = non_empty_attr(el, "id")
        .or_else(|| {
            if matches!(el.value().name(), "img" | "object") {
                return non_empty_attr(el, "data-id").map(|id| format!("#{id}"));
            }
            None
        })
        .with_context(|| {
            format!("Element '{target}' has no generated Graph ID for replacement.")
        })?;
    Ok((el, id))
}

pub fn build_checked_block_replacement(
    detail: &OnenotePageDetail,
    target: &str,
    markdown: &str,
) -> Result<OnenotePatchCommand> {
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let (_, id) = find_replace_element(&doc, target)?;
    Ok(build_replace_block_patch(&id, markdown))
}

/// Replace one unambiguous occurrence in a single text node of the live element.
pub fn build_replace_block_text_patch(
    detail: &OnenotePageDetail,
    target: &str,
    from: &str,
    to: &str,
) -> Result<Option<OnenotePatchCommand>> {
    let mut doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    let id = replace_element_text(&mut doc, target, from, to, true)?;
    if from == to {
        return Ok(None);
    }
    let (el, _) = find_replace_element(&doc, &id)?;
    Ok(Some(replace_element(&id, el.html())))
}

fn is_non_visible_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "head" | "meta" | "title" | "link" | "noscript" | "template"
    )
}

fn is_replaced_or_void_break_tag(tag: &str) -> bool {
    (is_html5_void_tag(tag) && !tag.eq_ignore_ascii_case("wbr"))
        || matches!(
            tag,
            "object" | "iframe" | "svg" | "video" | "audio" | "canvas" | "textarea" | "select"
        )
}

fn is_block_boundary_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "blockquote"
            | "pre"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "figure"
            | "figcaption"
            | "address"
    )
}

fn collect_visible_text_segments(el: ElementRef<'_>) -> Vec<(String, bool)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let in_pre = el.value().name().eq_ignore_ascii_case("pre");
    collect_visible_children(el, in_pre, &mut current, &mut segments);
    if !current.is_empty() {
        segments.push((current, in_pre));
    }
    segments
}

fn collect_visible_children(
    parent: ElementRef<'_>,
    in_pre: bool,
    current: &mut String,
    segments: &mut Vec<(String, bool)>,
) {
    for child in parent.children() {
        match child.value() {
            Node::Text(text) => current.push_str(text.text.as_ref()),
            Node::Element(el) => {
                let tag = el.name();
                if is_non_visible_html_tag(tag) {
                    continue;
                }
                if is_replaced_or_void_break_tag(tag) {
                    if !current.is_empty() {
                        segments.push((std::mem::take(current), in_pre));
                    }
                    continue;
                }
                let Some(child_el) = ElementRef::wrap(child) else {
                    continue;
                };
                if is_block_boundary_tag(tag) {
                    if !current.is_empty() {
                        segments.push((std::mem::take(current), in_pre));
                    }
                    let child_pre = in_pre || tag.eq_ignore_ascii_case("pre");
                    let mut child_buf = String::new();
                    collect_visible_children(child_el, child_pre, &mut child_buf, segments);
                    if !child_buf.is_empty() {
                        segments.push((child_buf, child_pre));
                    }
                } else {
                    collect_visible_children(child_el, in_pre, current, segments);
                }
            }
            _ => {}
        }
    }
}

fn count_overlapping_matches(haystack: &str, needle: &str) -> usize {
    let Some(first_char) = needle.chars().next() else {
        return 0;
    };
    let step = first_char.len_utf8();
    let mut count = 0usize;
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        count += 1;
        offset += pos + step;
        if offset >= haystack.len() {
            break;
        }
    }
    count
}

fn count_visible_matches(el: ElementRef<'_>, needle: &str) -> usize {
    let segments = collect_visible_text_segments(el);
    let mut raw_total = 0usize;
    let mut collapsed_total = 0usize;
    for (segment, preserve_ws) in &segments {
        let raw_hits = count_overlapping_matches(segment, needle);
        raw_total += raw_hits;
        if *preserve_ws {
            collapsed_total += raw_hits;
        } else {
            let collapsed = collapse_html_whitespace(segment);
            collapsed_total += count_overlapping_matches(&collapsed, needle);
        }
    }
    raw_total.max(collapsed_total)
}

fn replace_element_text(
    doc: &mut Html,
    target: &str,
    from: &str,
    to: &str,
    check_visible_duplicates: bool,
) -> Result<String> {
    let first_char = from
        .chars()
        .next()
        .context("The text to replace must be nonempty.")?;
    let (el, id) = find_replace_element(doc, target)?;
    if check_visible_duplicates && count_visible_matches(el, from) > 1 {
        bail!("Text to replace is ambiguous in '{target}'. Use a longer exact substring.");
    }
    let root_id = el.id();
    let mut matches = el.descendants().filter_map(|node| {
        let text = node.value().as_text()?;
        if check_visible_duplicates {
            let hidden = node
                .ancestors()
                .take_while(|ancestor| ancestor.id() != root_id)
                .filter_map(|ancestor| ancestor.value().as_element())
                .any(|parent| {
                    let tag = parent.name();
                    is_non_visible_html_tag(tag) || is_replaced_or_void_break_tag(tag)
                });
            if hidden {
                return None;
            }
        }
        let offset = text.find(from)?;
        // Overlapping occurrences are ambiguous too.
        let unique = !text[offset + first_char.len_utf8()..].contains(from);
        Some((node.id(), unique, text.replacen(from, to, 1)))
    });
    let (node_id, unique, updated) = matches.next().with_context(|| {
        format!("Text to replace was not found in a single text node of '{target}'.")
    })?;
    if !unique || matches.next().is_some() {
        bail!("Text to replace is ambiguous in '{target}'. Use a longer exact substring.");
    }
    let mut text_node = doc.tree.get_mut(node_id).expect("text node exists");
    if let Node::Text(text) = text_node.value() {
        text.text = updated.into();
    }
    Ok(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextNodeMatch {
    None,
    Unique,
    Ambiguous,
}

fn find_single_text_node_match(el: ElementRef<'_>, needle: &str) -> TextNodeMatch {
    let Some(first_char) = needle.chars().next() else {
        return TextNodeMatch::Ambiguous;
    };
    let step = first_char.len_utf8();
    let mut found = false;
    for node in el.descendants() {
        let Some(text) = node.value().as_text() else {
            continue;
        };
        let Some(offset) = text.find(needle) else {
            continue;
        };
        if text[offset + step..].contains(needle) {
            return TextNodeMatch::Ambiguous;
        }
        if found {
            return TextNodeMatch::Ambiguous;
        }
        found = true;
    }
    if found {
        TextNodeMatch::Unique
    } else {
        TextNodeMatch::None
    }
}

fn block_markdown_prefix_len(block: &OnenoteBlock, baseline: &str) -> usize {
    let raw_len = match &block.kind {
        OnenoteBlockKind::Heading { level, .. } => {
            let hashes = (*level).clamp(1, 6) as usize;
            let tag_len = block
                .tag
                .as_ref()
                .map(|t| tag_inline_prefix_md(t).len())
                .unwrap_or(0);
            hashes + 1 + tag_len
        }
        OnenoteBlockKind::Paragraph { .. } => match &block.tag {
            Some(OnenoteTagKind::Todo { .. }) => 6,
            Some(other) => tag_inline_prefix_md(other).len(),
            None => 0,
        },
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            ..
        } => {
            let indent = (*depth as usize) * 2;
            let marker_len = if *ordered {
                format!("{}.", index.unwrap_or(1)).len()
            } else {
                1
            };
            let tag_len = match &block.tag {
                Some(OnenoteTagKind::Todo { .. }) => 4,
                Some(other) => tag_inline_prefix_md(other).len(),
                None => 0,
            };
            indent + marker_len + 1 + tag_len
        }
        _ => 0,
    };
    let capped = raw_len.min(baseline.len());
    if baseline.is_char_boundary(capped) {
        capped
    } else {
        0
    }
}

enum AlignedTextOutcome {
    NotApplicable,
    Patched(Vec<OnenotePatchCommand>),
    Failed(anyhow::Error),
}

/// Limit implicit layout edits to text changes aligned with the live Markdown
/// blocks. Verify the round trip before emitting any replacements.
fn aligned_text_replacements(
    detail: &OnenotePageDetail,
    doc: &Html,
    markdown: &str,
) -> AlignedTextOutcome {
    let old = normalize_compare_text(&detail.body_markdown);
    let offsets: Vec<usize> = std::iter::once(0)
        .chain(markdown.match_indices('\n').map(|(offset, _)| offset + 1))
        .collect();
    if old.lines().count() != offsets.len() {
        return AlignedTextOutcome::NotApplicable;
    }
    let mut doc = doc.clone();
    let mut remaining = old.as_str();
    let mut line = 0;
    let mut ids = Vec::new();
    for block in &detail.blocks {
        let baseline = block_baseline_content(block);
        if baseline.is_empty() {
            continue;
        }
        let following = remaining.trim_start_matches('\n');
        line += remaining.len() - following.len();
        let Some(rest) = following.strip_prefix(&baseline) else {
            return AlignedTextOutcome::NotApplicable;
        };
        remaining = rest;
        let Some(&start) = offsets.get(line) else {
            return AlignedTextOutcome::NotApplicable;
        };
        line += baseline.bytes().filter(|&b| b == b'\n').count();
        let end = offsets
            .get(line + 1)
            .map_or(markdown.len(), |offset| offset - 1);
        let Some(edited) = markdown.get(start..end) else {
            return AlignedTextOutcome::NotApplicable;
        };
        if edited == baseline {
            continue;
        }
        let Some(target) = block.element_id.as_deref() else {
            return AlignedTextOutcome::NotApplicable;
        };
        let min_start = block_markdown_prefix_len(block, &baseline);
        let (from, to) = {
            let (el, _) = match find_replace_element(&doc, target) {
                Ok(found) => found,
                Err(err) => return AlignedTextOutcome::Failed(err),
            };
            let Some((from, to)) = changed_text_for_element(el, &baseline, edited, min_start)
            else {
                return AlignedTextOutcome::Failed(anyhow::anyhow!(
                    "Cannot uniquely map text edit within a single text node of '{target}'."
                ));
            };
            (from.to_owned(), to.to_owned())
        };
        let id = match replace_element_text(&mut doc, target, &from, &to, false) {
            Ok(id) => id,
            Err(err) => return AlignedTextOutcome::Failed(err),
        };
        if ids.contains(&id) {
            return AlignedTextOutcome::Failed(anyhow::anyhow!(
                "Multiple aligned edits targeted the same element '{id}'."
            ));
        }
        ids.push(id);
    }
    if !remaining.is_empty() || ids.is_empty() {
        return AlignedTextOutcome::NotApplicable;
    }
    if normalize_compare_text(
        &parse_onenote_page_xhtml(detail.summary.clone(), &doc.html()).body_markdown,
    ) != markdown
    {
        return AlignedTextOutcome::Failed(anyhow::anyhow!(
            "Cannot map text edit cleanly without changing element structure."
        ));
    }
    let mut commands = Vec::with_capacity(ids.len());
    for id in &ids {
        let (el, _) = match find_replace_element(&doc, id) {
            Ok(found) => found,
            Err(err) => return AlignedTextOutcome::Failed(err),
        };
        // Replacing an ancestor and its descendant would reuse a stale target.
        if el
            .ancestors()
            .filter_map(ElementRef::wrap)
            .filter_map(|parent| parent.attr("id"))
            .any(|parent| ids.iter().any(|target| target == parent))
        {
            return AlignedTextOutcome::Failed(anyhow::anyhow!(
                "Aligned edits target nested elements around '{id}'."
            ));
        }
        commands.push(replace_element(id, el.html()));
    }
    AlignedTextOutcome::Patched(commands)
}

fn changed_text_for_element<'a>(
    el: ElementRef<'_>,
    before: &'a str,
    after: &'a str,
    min_start: usize,
) -> Option<(&'a str, &'a str)> {
    let start = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    if start < min_start {
        return None;
    }
    let tail = before[start..]
        .chars()
        .rev()
        .zip(after[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();

    let mut s = start;
    let mut t = tail;
    if s + t < before.len() {
        let initial = &before[s..before.len() - t];
        match find_single_text_node_match(el, initial) {
            TextNodeMatch::Unique => return Some((initial, &after[s..after.len() - t])),
            TextNodeMatch::None => return None,
            TextNodeMatch::Ambiguous => {}
        }
    }

    let mut can_left = s > min_start;
    let mut can_right = t > 0;
    let mut prefer_left = true;
    while can_left || can_right {
        let sides = if (prefer_left && can_left) || !can_right {
            [true, false]
        } else {
            [false, true]
        };
        let mut progressed = false;
        for expand_left in sides {
            if (expand_left && !can_left) || (!expand_left && !can_right) {
                continue;
            }
            let (next_s, next_t) = if expand_left {
                let Some(ch) = before[min_start..s].chars().next_back() else {
                    can_left = false;
                    continue;
                };
                (s - ch.len_utf8(), t)
            } else {
                let Some(ch) = before[before.len() - t..].chars().next() else {
                    can_right = false;
                    continue;
                };
                (s, t - ch.len_utf8())
            };
            let candidate = &before[next_s..before.len() - next_t];
            match find_single_text_node_match(el, candidate) {
                TextNodeMatch::Unique => {
                    return Some((candidate, &after[next_s..after.len() - next_t]));
                }
                TextNodeMatch::Ambiguous => {
                    s = next_s;
                    t = next_t;
                    if expand_left {
                        can_left = s > min_start;
                    } else {
                        can_right = t > 0;
                    }
                    prefer_left = !expand_left;
                    progressed = true;
                    break;
                }
                TextNodeMatch::None => {
                    if expand_left {
                        can_left = false;
                    } else {
                        can_right = false;
                    }
                }
            }
        }
        if !progressed {
            break;
        }
    }
    None
}

/// Replace a changed page body without flattening distinct OneNote regions.
pub fn build_replace_page_body_commands(
    detail: &OnenotePageDetail,
    new_title: Option<&str>,
    new_markdown: &str,
) -> Result<Vec<OnenotePatchCommand>> {
    let mut cmds = Vec::new();
    if let Some(title) = new_title {
        cmds.extend(build_replace_title_patch(detail, title));
    }
    let normalized = normalize_compare_text(new_markdown);
    if normalized == normalize_compare_text(&detail.body_markdown) {
        return Ok(cmds);
    }

    let guidance = "Use read --format blocks to find an element for update --block-id, or append to add content.";
    let doc = Html::parse_document(&normalize_xhtml_for_html5ever(&detail.raw_xhtml));
    match aligned_text_replacements(detail, &doc, &normalized) {
        AlignedTextOutcome::Patched(edits) => {
            cmds.extend(edits);
            return Ok(cmds);
        }
        AlignedTextOutcome::Failed(err) => {
            bail!("{err} {guidance}");
        }
        AlignedTextOutcome::NotApplicable => {}
    }
    let body = page_body(&doc).context("Page XHTML has no body.")?;
    let elements: Vec<_> = body.child_elements().collect();
    if body.children().any(|node| {
        node.value()
            .as_text()
            .is_some_and(|text| !text.trim().is_empty())
    }) {
        bail!("The page contains text outside identified elements. {guidance}");
    }
    if elements.len() != 1 && elements.iter().any(|el| el.value().name() == "div") {
        bail!("Cannot map these body changes to individual elements across the page's regions. {guidance}");
    }
    if elements.is_empty() {
        bail!("No replaceable body elements were returned by Graph. {guidance}");
    }
    let fragment = markdown_to_onenote_html_fragment(new_markdown, &[]);
    for (index, el) in elements.into_iter().enumerate() {
        let id = non_empty_attr(el, "id").with_context(|| {
            format!("Graph returned no generated ID for a body element. {guidance}")
        })?;
        find_replace_element(&doc, &id).map_err(|err| anyhow::anyhow!("{err} {guidance}"))?;
        let content = if el.value().name() == "div" {
            let outer = el.html();
            let end_of_opening = outer.len() - "</div>".len() - el.inner_html().len();
            format!("{}{fragment}</div>", &outer[..end_of_opening])
        } else if index == 0 && !fragment.is_empty() {
            fragment.clone()
        } else {
            "<p></p>".to_owned()
        };
        cmds.push(replace_element(&id, content));
    }
    Ok(cmds)
}

// ---------------------------------------------------------------------------
// Internal Multipart & Opening-Tag Rewriter Helpers
// ---------------------------------------------------------------------------

fn build_multipart_payload(
    first_part_name: &str,
    first_part_content_type: &str,
    first_part_bytes: &[u8],
    inline_images: &[InlineImageUpload],
) -> (Vec<u8>, String) {
    let boundary = format!("onenote-part-{}", crate::uuid_v4_simple());
    let mut body = Vec::with_capacity(first_part_bytes.len() + inline_images.len() * 512 + 256);

    // Part 1: Presentation (XHTML) or Commands (JSON)
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{first_part_name}\"\r\n").as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {first_part_content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(first_part_bytes);
    body.extend_from_slice(b"\r\n");

    // Subsequent parts: binary image attachments
    for img in inline_images {
        let part_name = sanitize_mime_token(&img.temp_id);
        if part_name.is_empty() {
            continue;
        }
        let mime_type = {
            let m = sanitize_mime_token(&img.mime_type);
            if m.is_empty() {
                "image/png".to_string()
            } else {
                m
            }
        };
        let default_name = format!("{part_name}.{}", default_ext_for_mime(&mime_type));
        let file_name = img
            .file_name
            .as_deref()
            .map(sanitize_mime_token)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_name);

        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{part_name}\"; filename=\"{file_name}\"\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(format!("Content-Type: {mime_type}\r\n\r\n").as_bytes());
        body.extend_from_slice(&img.bytes);
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

fn sanitize_mime_token(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '"'))
        .collect()
}

fn default_ext_for_mime(mime: &str) -> &'static str {
    let lower = mime.to_ascii_lowercase();
    if lower.contains("jpeg") || lower.contains("jpg") {
        "jpg"
    } else if lower.contains("gif") {
        "gif"
    } else if lower.contains("webp") {
        "webp"
    } else {
        "png"
    }
}

enum TagRewriteMode<'a> {
    ToggleTodo { completed: bool },
    Set(Option<&'a OnenoteTagKind>),
}

struct OpeningAttrSpan {
    ws_start: usize,
    name_start: usize,
    name_end: usize,
    attr_end: usize,
    raw_value: Option<String>,
}

struct ParsedOpeningTag {
    name_start: usize,
    name_end: usize,
    tag_end: usize,
    self_closing: bool,
    attrs: Vec<OpeningAttrSpan>,
}

fn parse_opening_tag_at(raw: &str, lt_idx: usize) -> Option<ParsedOpeningTag> {
    let bytes = raw.as_bytes();
    if lt_idx >= bytes.len() || bytes[lt_idx] != b'<' {
        return None;
    }
    let mut pos = lt_idx + 1;
    if pos >= bytes.len() || !bytes[pos].is_ascii_alphabetic() {
        return None;
    }
    let name_start = pos;
    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-' || bytes[pos] == b':')
    {
        pos += 1;
    }
    let name_end = pos;

    let mut attrs = Vec::new();
    let (tag_end, self_closing) = loop {
        let ws_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        if bytes[pos] == b'>' {
            break (pos + 1, false);
        }
        if bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>' {
            break (pos + 2, true);
        }

        let attr_name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == attr_name_start {
            return None;
        }
        let attr_name_end = pos;

        let mut temp = pos;
        while temp < bytes.len() && bytes[temp].is_ascii_whitespace() {
            temp += 1;
        }

        let (attr_end, raw_value) = if temp < bytes.len() && bytes[temp] == b'=' {
            pos = temp + 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return None;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                pos += 1;
                (pos, Some(val))
            } else {
                let val_start = pos;
                while pos < bytes.len()
                    && !bytes[pos].is_ascii_whitespace()
                    && bytes[pos] != b'>'
                    && !(bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>')
                {
                    pos += 1;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                (pos, Some(val))
            }
        } else {
            (attr_name_end, None)
        };

        attrs.push(OpeningAttrSpan {
            ws_start,
            name_start: attr_name_start,
            name_end: attr_name_end,
            attr_end,
            raw_value,
        });
    };

    Some(ParsedOpeningTag {
        name_start,
        name_end,
        tag_end,
        self_closing,
        attrs,
    })
}

fn toggle_todo_tag_list(prev: &str, completed: bool) -> String {
    let todo_token = if completed {
        "to-do:completed"
    } else {
        "to-do"
    };
    let mut updated_parts = Vec::new();
    let mut replaced_todo = false;
    for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("to-do") || part.eq_ignore_ascii_case("to-do:completed") {
            if !replaced_todo {
                updated_parts.push(todo_token.to_string());
                replaced_todo = true;
            }
        } else {
            updated_parts.push(part.to_string());
        }
    }
    if !replaced_todo {
        updated_parts.insert(0, todo_token.to_string());
    }
    updated_parts.join(",")
}

/// Rewrites the to-do `data-tag` on `raw`. When `raw` is a `<li>` whose `data-tag`
/// was emitted by Graph on a direct child `<span>` or `<p>` (without a `data-tag` on `<li>`),
/// moves the updated `data-tag` onto the `<li>` opening tag (Graph's input HTML contract)
/// and removes the stale `data-tag` from that direct child.
fn rewrite_todo_raw_html(raw: &str, completed: bool) -> Option<String> {
    let lt_idx = raw.find('<')?;
    if !raw[..lt_idx].trim().is_empty() {
        return None;
    }
    let root = parse_opening_tag_at(raw, lt_idx)?;
    let root_has_data_tag = root
        .attrs
        .iter()
        .any(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"));
    if root_has_data_tag || !raw[root.name_start..root.name_end].eq_ignore_ascii_case("li") {
        return rewrite_opening_tag_data_tag(raw, TagRewriteMode::ToggleTodo { completed });
    }

    let bytes = raw.as_bytes();
    let mut pos = root.tag_end;
    let mut depth: usize = 0;
    while pos < bytes.len() {
        let Some(rel_lt) = raw[pos..].find('<') else {
            break;
        };
        let tag_start = pos + rel_lt;
        if raw[tag_start..].starts_with("<!--") {
            if let Some(end_c) = raw[tag_start + 4..].find("-->") {
                pos = tag_start + 4 + end_c + 3;
                continue;
            } else {
                break;
            }
        }
        if raw[tag_start..].starts_with("</") {
            let Some(rel_gt) = raw[tag_start + 2..].find('>') else {
                break;
            };
            if depth == 0 {
                break;
            }
            depth -= 1;
            pos = tag_start + 2 + rel_gt + 1;
            continue;
        }
        if let Some(child_tag) = parse_opening_tag_at(raw, tag_start) {
            let child_name = &raw[child_tag.name_start..child_tag.name_end];
            if depth == 0
                && (child_name.eq_ignore_ascii_case("span") || child_name.eq_ignore_ascii_case("p"))
            {
                if let Some(dt_attr) = child_tag
                    .attrs
                    .iter()
                    .find(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"))
                {
                    let prev_val = dt_attr.raw_value.as_deref().unwrap_or("");
                    if parse_data_tag(Some(prev_val)).is_some_and(|t| t.is_todo()) {
                        let desired_val = toggle_todo_tag_list(prev_val, completed);
                        let stripped_child_open = rewrite_opening_tag_data_tag(
                            &raw[tag_start..child_tag.tag_end],
                            TagRewriteMode::Set(None),
                        )?;
                        let spliced = format!(
                            "{}{}{}",
                            &raw[..tag_start],
                            stripped_child_open,
                            &raw[child_tag.tag_end..]
                        );
                        let desired_tag = OnenoteTagKind::Custom(desired_val);
                        return rewrite_opening_tag_data_tag(
                            &spliced,
                            TagRewriteMode::Set(Some(&desired_tag)),
                        );
                    }
                }
            }
            if !child_tag.self_closing && !is_html5_void_tag(child_name) {
                depth += 1;
            }
            pos = child_tag.tag_end;
        } else {
            pos = tag_start + 1;
        }
    }

    rewrite_opening_tag_data_tag(raw, TagRewriteMode::ToggleTodo { completed })
}

fn rewrite_opening_tag_data_tag(raw: &str, mode: TagRewriteMode<'_>) -> Option<String> {
    let lt_idx = raw.find('<')?;
    if !raw[..lt_idx].trim().is_empty() {
        return None;
    }

    let bytes = raw.as_bytes();
    let mut pos = lt_idx + 1;
    if pos >= bytes.len() || !bytes[pos].is_ascii_alphabetic() {
        return None;
    }
    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'-' || bytes[pos] == b':')
    {
        pos += 1;
    }

    let mut attrs = Vec::new();
    let close_bracket_start;

    loop {
        let ws_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        if bytes[pos] == b'>' {
            close_bracket_start = pos;
            break;
        }
        if bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>' {
            close_bracket_start = pos;
            break;
        }

        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == name_start {
            return None;
        }
        let name_end = pos;

        let mut temp = pos;
        while temp < bytes.len() && bytes[temp].is_ascii_whitespace() {
            temp += 1;
        }

        let (attr_end, raw_value) = if temp < bytes.len() && bytes[temp] == b'=' {
            pos = temp + 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                return None;
            }
            if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                let quote = bytes[pos];
                pos += 1;
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return None;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                pos += 1;
                (pos, Some(val))
            } else {
                let val_start = pos;
                while pos < bytes.len()
                    && !bytes[pos].is_ascii_whitespace()
                    && bytes[pos] != b'>'
                    && !(bytes[pos] == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'>')
                {
                    pos += 1;
                }
                let val = unescape_basic_xml_entities(&raw[val_start..pos]).into_owned();
                (pos, Some(val))
            }
        } else {
            (name_end, None)
        };

        attrs.push(OpeningAttrSpan {
            ws_start,
            name_start,
            name_end,
            attr_end,
            raw_value,
        });
    }

    let existing = attrs
        .iter()
        .find(|a| raw[a.name_start..a.name_end].eq_ignore_ascii_case("data-tag"));

    let desired_val: Option<String> = match mode {
        TagRewriteMode::ToggleTodo { completed } => {
            let todo_token = if completed {
                "to-do:completed"
            } else {
                "to-do"
            };
            if let Some(attr) = existing {
                let prev = attr.raw_value.as_deref().unwrap_or("");
                let mut updated_parts = Vec::new();
                let mut replaced_todo = false;
                for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if part.eq_ignore_ascii_case("to-do")
                        || part.eq_ignore_ascii_case("to-do:completed")
                    {
                        if !replaced_todo {
                            updated_parts.push(todo_token.to_string());
                            replaced_todo = true;
                        }
                    } else {
                        updated_parts.push(part.to_string());
                    }
                }
                if !replaced_todo {
                    updated_parts.insert(0, todo_token.to_string());
                }
                Some(updated_parts.join(","))
            } else {
                Some(todo_token.to_string())
            }
        }
        TagRewriteMode::Set(Some(kind)) => Some(kind.data_tag_value()),
        TagRewriteMode::Set(None) => None,
    };

    match (existing, desired_val) {
        (Some(attr), Some(val)) => Some(format!(
            "{}=\"{}\"{}",
            &raw[..attr.name_end],
            escape_xml_attr(&val),
            &raw[attr.attr_end..]
        )),
        (Some(attr), None) => Some(format!(
            "{}{}",
            &raw[..attr.ws_start],
            &raw[attr.attr_end..]
        )),
        (None, Some(val)) => {
            if close_bracket_start > 0 && bytes[close_bracket_start - 1].is_ascii_whitespace() {
                Some(format!(
                    "{}data-tag=\"{}\" {}",
                    &raw[..close_bracket_start],
                    escape_xml_attr(&val),
                    &raw[close_bracket_start..]
                ))
            } else {
                Some(format!(
                    "{} data-tag=\"{}\"{}",
                    &raw[..close_bracket_start],
                    escape_xml_attr(&val),
                    &raw[close_bracket_start..]
                ))
            }
        }
        (None, None) => Some(raw.to_string()),
    }
}

fn unescape_basic_xml_entities(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let Some(first_amp) = bytes.iter().position(|&b| b == b'&') else {
        return Cow::Borrowed(input);
    };
    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first_amp]);
    let mut i = first_amp;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &input[i..];
            if rest.starts_with("&quot;") {
                out.push('"');
                i += 6;
                continue;
            }
            if rest.starts_with("&#39;") {
                out.push('\'');
                i += 5;
                continue;
            }
            if rest.starts_with("&apos;") {
                out.push('\'');
                i += 6;
                continue;
            }
            if rest.starts_with("&lt;") {
                out.push('<');
                i += 4;
                continue;
            }
            if rest.starts_with("&gt;") {
                out.push('>');
                i += 4;
                continue;
            }
            if rest.starts_with("&amp;") {
                out.push('&');
                i += 5;
                continue;
            }
            out.push('&');
            i += 1;
        } else {
            let next_amp = bytes[i..]
                .iter()
                .position(|&b| b == b'&')
                .map_or(bytes.len(), |rel| i + rel);
            out.push_str(&input[i..next_amp]);
            i = next_amp;
        }
    }
    Cow::Owned(out)
}

fn reconstruct_block_xhtml_with_tag(
    block: &OnenoteBlock,
    target_id: &str,
    tag: Option<&OnenoteTagKind>,
) -> String {
    let id_attr = escape_xml_attr(target_id);
    let tag_attr = match tag {
        Some(k) => format!(" data-tag=\"{}\"", escape_xml_attr(&k.data_tag_value())),
        None => String::new(),
    };

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            let lvl = (*level).clamp(1, 6);
            format!(
                "<h{lvl} id=\"{id_attr}\"{tag_attr}>{}</h{lvl}>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::ListItem { spans, .. } => {
            format!(
                "<li id=\"{id_attr}\"{tag_attr}>{}</li>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::Quote { spans } => {
            format!(
                "<blockquote id=\"{id_attr}\"{tag_attr}>{}</blockquote>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::Paragraph { spans } => {
            format!(
                "<p id=\"{id_attr}\"{tag_attr}>{}</p>",
                spans_to_onenote_xhtml(spans)
            )
        }
        OnenoteBlockKind::CodeBlock { code, .. } => {
            format!(
                "<pre id=\"{id_attr}\"{tag_attr}><code>{}</code></pre>",
                escape_xml(code)
            )
        }
        _ => format!("<p id=\"{id_attr}\"{tag_attr}></p>"),
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::OnenoteScope;

    fn sample_summary(title: &str) -> OnenotePageSummary {
        OnenotePageSummary {
            page_key: "me|page-1".to_string(),
            id: "page-1".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-1".to_string(),
            section_name: Some("스프린트".to_string()),
            notebook_id: Some("nb-1".to_string()),
            notebook_name: Some("엔지니어링".to_string()),
            title: title.to_string(),
            level: 0,
            order: 0,
            created_at: Some("2026-11-15T09:00:00Z".to_string()),
            last_modified_at: Some("2026-11-15T09:30:00Z".to_string()),
            content_url: None,
            web_url: None,
            preview_text: None,
            has_todo: false,
        }
    }

    #[test]
    fn test_parse_real_world_onenote_xhtml() {
        let raw_xhtml = r#"<!DOCTYPE html>
<html lang="ko-KR">
  <head>
    <title>v0.3.0 아키텍처 회의록</title>
    <meta name="created" content="2026-11-15T09:00:00Z" />
  </head>
  <body data-absolute-enabled="true" style="font-family:Calibri;font-size:11pt">
    <div id="div:{33f8a242-aaaa-bbbb-cccc-000000000001}{32}" style="position:absolute;left:48px;top:115px;width:624px">
      <h1 id="h1:{guid}{10}" data-tag="important">핵심 마일스톤</h1>
      <p id="p:{guid}{11}" data-tag="to-do">XHTML 파서 작성 <a href="https://learn.microsoft.com/graph"><b>Graph 문서</b></a></p>
      <p id="p:{guid}{12}" data-tag="to-do:completed,important"><span style="font-style:italic;text-decoration:underline">모델 정의</span> 확정</p>
      <ul id="ul:{guid}{20}">
        <li id="li:{guid}{21}">상위 항목
          <ol id="ol:{guid}{22}">
            <li id="li:{guid}{23}" data-tag="to-do">중첩 할일 1</li>
            <li id="li:{guid}{24}">중첩 항목 2</li>
          </ol>
        </li>
      </ul>
      <table id="table:{guid}{30}" border="1">
        <tr>
          <th>모듈</th>
          <th>담당</th>
        </tr>
        <tr>
          <td><p>parser</p><p>onenote.rs</p></td>
          <td><p><span style="font-family:Consolas">Track 2</span></p></td>
        </tr>
      </table>
      <pre id="pre:{guid}{40}"><code class="language-rust">fn main() {
    println!("hello onenote");
}</code></pre>
      <p id="p:{guid}{50}"><img id="img:{guid}{51}" src="https://graph.microsoft.com/v1.0/me/onenote/resources/thumb1/$value" data-fullres-src="https://graph.microsoft.com/v1.0/me/onenote/resources/full1/$value" data-src-type="image/png" width="800" height="600" alt="시스템 다이어그램" /></p>
      <img src="" width="1" height="1" />
      <object id="obj:{guid}{60}" data="https://graph.microsoft.com/v1.0/me/onenote/resources/pdf1/$value" data-attachment="spec.pdf" type="application/pdf" />
      <hr id="hr:{guid}{70}" />
    </div>
  </body>
</html>"#;

        let detail = parse_onenote_page_xhtml(sample_summary("(Untitled)"), raw_xhtml);

        assert_eq!(detail.summary.title, "v0.3.0 아키텍처 회의록");
        assert!(detail.summary.has_todo);
        assert!(detail
            .summary
            .preview_text
            .as_deref()
            .is_some_and(|p| p.contains("핵심 마일스톤") && p.chars().count() <= 140));
        assert_eq!(
            detail.primary_div_id.as_deref(),
            Some("div:{33f8a242-aaaa-bbbb-cccc-000000000001}{32}")
        );

        // Verify blocks in exact document order:
        // 0: H1, 1: Todo(false), 2: Todo(true), 3: LI(depth 0), 4: LI(depth 1, Todo), 5: LI(depth 1),
        // 6: Table, 7: CodeBlock, 8: Image, 9: Attachment, 10: Divider
        assert_eq!(detail.blocks.len(), 11);

        assert_eq!(
            detail.blocks[0].element_id.as_deref(),
            Some("h1:{guid}{10}")
        );
        assert_eq!(detail.blocks[0].tag, Some(OnenoteTagKind::Important));
        assert!(matches!(
            detail.blocks[0].kind,
            OnenoteBlockKind::Heading { level: 1, .. }
        ));

        assert_eq!(detail.blocks[1].element_id.as_deref(), Some("p:{guid}{11}"));
        assert_eq!(
            detail.blocks[1].tag,
            Some(OnenoteTagKind::Todo { completed: false })
        );
        assert!(detail.blocks[1].raw_html.is_some());

        // Comma-separated `to-do:completed,important` prioritizes Todo { completed: true }
        assert_eq!(
            detail.blocks[2].tag,
            Some(OnenoteTagKind::Todo { completed: true })
        );
        if let OnenoteBlockKind::Paragraph { spans } = &detail.blocks[2].kind {
            assert!(spans[0].style.italic);
            assert!(spans[0].style.underline);
        } else {
            panic!("expected Paragraph for block 2");
        }

        // Nested list items
        assert!(matches!(
            &detail.blocks[3].kind,
            OnenoteBlockKind::ListItem {
                ordered: false,
                index: None,
                depth: 0,
                ..
            }
        ));
        if let OnenoteBlockKind::ListItem { spans, .. } = &detail.blocks[3].kind {
            assert_eq!(spans_to_plain(spans), "상위 항목");
        }
        assert_eq!(
            detail.blocks[4].element_id.as_deref(),
            Some("li:{guid}{23}")
        );
        assert_eq!(
            detail.blocks[4].tag,
            Some(OnenoteTagKind::Todo { completed: false })
        );
        assert!(matches!(
            &detail.blocks[4].kind,
            OnenoteBlockKind::ListItem {
                ordered: true,
                index: Some(1),
                depth: 1,
                ..
            }
        ));
        assert!(matches!(
            &detail.blocks[5].kind,
            OnenoteBlockKind::ListItem {
                ordered: true,
                index: Some(2),
                depth: 1,
                ..
            }
        ));

        // Table with multi-<p> cell and Consolas inline code
        if let OnenoteBlockKind::Table { headers, rows } = &detail.blocks[6].kind {
            assert_eq!(headers.len(), 2);
            assert_eq!(spans_to_plain(&headers[0]), "모듈");
            assert_eq!(rows.len(), 1);
            assert_eq!(spans_to_plain(&rows[0][0]), "parser / onenote.rs");
            assert!(rows[0][1][0].style.code);
        } else {
            panic!("expected Table for block 6");
        }

        // Code block
        if let OnenoteBlockKind::CodeBlock { lang, code } = &detail.blocks[7].kind {
            assert_eq!(lang.as_deref(), Some("rust"));
            assert!(code.contains("println!(\"hello onenote\");"));
        } else {
            panic!("expected CodeBlock for block 7");
        }

        // Image + Attachment resources (spacer 1x1 empty-src img ignored)
        assert_eq!(detail.resources.len(), 2);
        assert!(detail.resources[0].is_image);
        assert_eq!(
            detail.resources[0].resource_url,
            "https://graph.microsoft.com/v1.0/me/onenote/resources/full1/$value"
        );
        assert!(!detail.resources[1].is_image);
        assert_eq!(detail.resources[1].file_name.as_deref(), Some("spec.pdf"));

        if let OnenoteBlockKind::Image {
            resource_index,
            src,
            alt,
            width,
            height,
        } = &detail.blocks[8].kind
        {
            assert_eq!(*resource_index, 0);
            assert!(src.ends_with("/full1/$value"));
            assert_eq!(alt.as_deref(), Some("시스템 다이어그램"));
            assert_eq!(*width, Some(800));
            assert_eq!(*height, Some(600));
        } else {
            panic!("expected Image for block 8");
        }

        if let OnenoteBlockKind::Attachment {
            resource_index,
            name,
            mime_type,
            ..
        } = &detail.blocks[9].kind
        {
            assert_eq!(*resource_index, 1);
            assert_eq!(name, "spec.pdf");
            assert_eq!(mime_type, "application/pdf");
        } else {
            panic!("expected Attachment for block 9");
        }

        assert!(matches!(detail.blocks[10].kind, OnenoteBlockKind::Divider));
        assert!(detail.body_markdown.contains("- [ ] XHTML 파서 작성"));
        assert!(detail
            .body_markdown
            .contains("- [x] <u>*모델 정의*</u> 확정"));
        assert!(detail.body_plain.contains("[Attachment: spec.pdf]"));
    }

    #[test]
    fn test_toggle_todo_and_set_tag_preserve_inner_html() {
        let block = OnenoteBlock {
            element_id: Some("p:{33f8a242-1234}{40}".to_string()),
            tag: Some(OnenoteTagKind::Todo { completed: false }),
            raw_html: Some(
                r#"<p id="p:{33f8a242-1234}{40}" data-custom-data-tag="keep" data-tag="to-do,important">배포 전 <a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a> 확인</p>"#
                    .to_string(),
            ),
            kind: OnenoteBlockKind::Paragraph {
                spans: vec![RichSpan::plain("배포 전 체크리스트 확인")],
            },
        };

        // Unchecked -> Completed
        let (cmd1, completed1) = build_toggle_todo_patch(&block).expect("should toggle todo");
        assert!(completed1);
        assert_eq!(cmd1.target, "p:{33f8a242-1234}{40}");
        assert_eq!(cmd1.action, "replace");
        assert!(cmd1.content.contains(r#"data-custom-data-tag="keep""#));
        assert!(cmd1
            .content
            .contains(r#"data-tag="to-do:completed,important""#));
        assert!(cmd1
            .content
            .contains(r#"<a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a>"#));

        // Completed -> Unchecked
        let mut completed_block = block.clone();
        completed_block.tag = Some(OnenoteTagKind::Todo { completed: true });
        completed_block.raw_html = Some(cmd1.content);
        let (cmd2, completed2) =
            build_toggle_todo_patch(&completed_block).expect("should toggle back");
        assert!(!completed2);
        assert!(cmd2.content.contains(r#"data-tag="to-do,important""#));
        assert!(cmd2
            .content
            .contains(r#"<a href="https://example.com?a=1&amp;b=2"><b>체크리스트</b></a>"#));

        // Non-todo block returns None on Space toggle, while build_set_tag_patch works
        let heading_block = OnenoteBlock {
            element_id: Some("h1:{1}{2}".to_string()),
            tag: None,
            raw_html: Some(r#"<h1 id="h1:{1}{2}">제목</h1>"#.to_string()),
            kind: OnenoteBlockKind::Heading {
                level: 1,
                spans: vec![RichSpan::plain("제목")],
            },
        };
        assert!(build_toggle_todo_patch(&heading_block).is_none());

        let set_cmd = build_set_tag_patch(&heading_block, Some(OnenoteTagKind::Question)).unwrap();
        assert_eq!(
            set_cmd.content,
            r#"<h1 id="h1:{1}{2}" data-tag="question">제목</h1>"#
        );

        let clear_cmd = build_set_tag_patch(
            &OnenoteBlock {
                raw_html: Some(set_cmd.content),
                ..heading_block
            },
            None,
        )
        .unwrap();
        assert_eq!(clear_cmd.content, r#"<h1 id="h1:{1}{2}">제목</h1>"#);
    }

    #[test]
    fn test_markdown_to_onenote_xhtml_roundtrip_and_self_closing_tags() {
        let md = "\
# 스프린트 계획

- [ ] API 스펙 확정
- [x] **DB 스키마** 리뷰 *완료* ~~보류~~ `v0.3` [링크](https://example.com?x=1&y=2)

[★] 배포 일정 엄수
[?] 권한 스코프 추가 필요?

- 백엔드
  1. 파서 구현
  2. 스토리지 연동

> 첫째 인용
> 둘째 인용

| 항목 | 상태 |
| --- | --- |
| 파서 | 완료 |
| 테스트 | 진행중 |

```rust
let ok = 1 < 2 && 3 > 1;
```

첫 줄
둘째 줄 `<unsafe>` <raw-xss>

---";

        let img = InlineImageUpload {
            temp_id: "shot1".to_string(),
            mime_type: "image/png".to_string(),
            bytes: vec![137, 80, 78, 71],
            file_name: Some("preview.png".to_string()),
        };

        let xhtml_frag = markdown_to_onenote_html_fragment(md, std::slice::from_ref(&img));

        // Verify valid self-closing XHTML void tags and inline tags
        assert!(xhtml_frag.contains("<h1>스프린트 계획</h1>"));
        assert!(xhtml_frag.contains(r#"<p data-tag="to-do">API 스펙 확정</p>"#));
        assert!(xhtml_frag.contains(
            r#"<p data-tag="to-do:completed"><strong>DB 스키마</strong> 리뷰 <em>완료</em> <s>보류</s> <code>v0.3</code> <a href="https://example.com?x=1&amp;y=2">링크</a></p>"#
        ));
        assert!(xhtml_frag.contains(r#"<p data-tag="important">배포 일정 엄수</p>"#));
        assert!(xhtml_frag.contains(r#"<p data-tag="question">권한 스코프 추가 필요?</p>"#));
        assert!(xhtml_frag
            .contains("<ul><li>백엔드<ol><li>파서 구현</li><li>스토리지 연동</li></ol></li></ul>"));
        assert!(xhtml_frag.contains("<blockquote>첫째 인용<br />둘째 인용</blockquote>"));
        assert!(xhtml_frag.contains(
            r#"<table border="1"><tr><th>항목</th><th>상태</th></tr><tr><td>파서</td><td>완료</td></tr><tr><td>테스트</td><td>진행중</td></tr></table>"#
        ));
        assert!(xhtml_frag.contains(
            r#"<pre><code class="language-rust">let ok = 1 &lt; 2 &amp;&amp; 3 &gt; 1;</code></pre>"#
        ));
        assert!(
            xhtml_frag.contains("첫 줄<br />둘째 줄 <code>&lt;unsafe&gt;</code> &lt;raw-xss&gt;")
        );
        assert!(!xhtml_frag.contains("<raw-xss>"));
        assert!(xhtml_frag.contains("<hr />"));
        assert!(xhtml_frag.contains(r#"<p><img src="name:shot1" alt="preview.png" /></p>"#));

        // Parse the generated XHTML back into OnenotePageDetail!
        let wrapped = format!(
            "<!DOCTYPE html><html><head><title>스프린트 계획</title></head><body><div id=\"div:1\">{xhtml_frag}</div></body></html>"
        );
        let reparsed = parse_onenote_page_xhtml(sample_summary(""), &wrapped);
        assert_eq!(reparsed.summary.title, "스프린트 계획");
        assert!(reparsed.summary.has_todo);
        assert!(reparsed.body_markdown.contains("- [ ] API 스펙 확정"));
        assert!(reparsed.body_markdown.contains("- [x] **DB 스키마**"));
        assert!(reparsed.body_markdown.contains("| 항목 | 상태 |"));
        assert!(reparsed.body_markdown.contains("```rust"));
        assert_eq!(reparsed.resources.len(), 1);
        assert_eq!(reparsed.resources[0].resource_url, "name:shot1");
    }

    #[test]
    fn page_updates_target_existing_text_without_replacing_layout() {
        let detail = parse_onenote_page_xhtml(
            sample_summary("Status"),
            r#"<html><body>
                <div id="div:left" style="position:absolute;left:0">
                    <p id="p:status" data-id="status" style="text-align:center"><span style="color:#008800">READY</span> <a href="https://example.invalid">Evidence</a><img src="https://example.invalid/image" alt="Chart" width="48"></p>
                    <table id="table:keep"><tr><td>Canary</td></tr></table>
                </div>
                <div id="div:right" style="position:absolute;left:100px"><p id="p:keep">Side panel sentinel</p></div>
            </body></html>"#,
        );
        assert!(
            build_replace_page_body_commands(&detail, None, &detail.body_markdown)
                .unwrap()
                .is_empty()
        );
        let title = build_replace_page_body_commands(
            &detail,
            Some("Updated & verified"),
            &detail.body_markdown,
        )
        .unwrap();
        assert_eq!(
            title,
            [replace_element("title", "Updated &amp; verified".into())]
        );

        let markdown = detail.body_markdown.replace("READY", "APPROVED");
        let commands = build_replace_page_body_commands(&detail, None, &markdown).unwrap();
        let explicit = build_replace_block_text_patch(&detail, "p:status", "READY", "APPROVED")
            .unwrap()
            .unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].target, explicit.target);
        assert_eq!(commands[0].action, explicit.action);
        assert_eq!(
            Html::parse_fragment(&commands[0].content),
            Html::parse_fragment(&explicit.content)
        );
        let expected = find_block_by_element_id(&detail, "p:status")
            .unwrap()
            .raw_html
            .as_ref()
            .unwrap()
            .replace("READY", "APPROVED");
        assert_eq!(commands[0].target, "p:status");
        assert_eq!(
            Html::parse_fragment(&commands[0].content),
            Html::parse_fragment(&expected)
        );

        let error =
            build_replace_page_body_commands(&detail, None, "Flatten the page").unwrap_err();
        assert!(error.to_string().contains("--block-id"));
        let error = build_checked_block_replacement(&detail, "div:left", "No layout").unwrap_err();
        assert!(error.to_string().contains("Graph does not support"));
    }

    #[test]
    fn block_text_replace_counts_visible_text_across_inline_formatting_and_respects_boundaries() {
        // 1. Duplicate where the second occurrence crosses <b> boundary must be rejected as ambiguous.
        let both_detail = parse_onenote_page_xhtml(
            sample_summary("Dup across bold"),
            r#"<html><body>
                <div id="div:left" style="position:absolute;left:0">
                    <p id="p:test">alpha beta / alpha <b>beta</b></p>
                </div>
                <div id="div:right" style="position:absolute;left:100px"><p id="p:side">untouched</p></div>
            </body></html>"#,
        );
        let err = build_replace_block_text_patch(&both_detail, "p:test", "alpha beta", "NEW")
            .unwrap_err();
        assert!(
            err.to_string().contains("ambiguous"),
            "expected ambiguity error, got: {err}"
        );
        // Even a no-op replacement on an ambiguous phrase must fail.
        let err =
            build_replace_block_text_patch(&both_detail, "p:test", "alpha beta", "alpha beta")
                .unwrap_err();
        assert!(err.to_string().contains("ambiguous"));

        // Reversed order (first crosses <b>, second is plain) must also be rejected as ambiguous.
        let rev_detail = parse_onenote_page_xhtml(
            sample_summary("Dup reversed"),
            r#"<html><body><div id="div:1"><p id="p:test">alpha <b>beta</b> / alpha beta</p></div></body></html>"#,
        );
        let err =
            build_replace_block_text_patch(&rev_detail, "p:test", "alpha beta", "NEW").unwrap_err();
        assert!(err.to_string().contains("ambiguous"));

        // 2. Single occurrence spanning a formatting boundary must be rejected.
        let split_detail = parse_onenote_page_xhtml(
            sample_summary("Split bold"),
            r#"<html><body><div id="div:1"><p id="p:test">alpha <b>beta</b></p></div></body></html>"#,
        );
        let err = build_replace_block_text_patch(&split_detail, "p:test", "alpha beta", "NEW")
            .unwrap_err();
        assert!(err.to_string().contains("single text node"));

        // 3. Unique occurrence succeeds and preserves inline HTML + no-op returns None.
        let unique_detail = parse_onenote_page_xhtml(
            sample_summary("Unique"),
            r#"<html><body>
                <div id="div:left" style="position:absolute;left:0">
                    <p id="p:test"><a href="https://example.invalid">ref</a> <b>alpha</b> beta</p>
                </div>
                <div id="div:right" style="position:absolute;left:100px"><p id="p:side">untouched</p></div>
            </body></html>"#,
        );
        let patch = build_replace_block_text_patch(&unique_detail, "p:test", "alpha", "NEW")
            .unwrap()
            .expect("unique replacement emits one patch");
        assert_eq!(patch.target, "p:test");
        assert_eq!(patch.action, "replace");
        assert_eq!(
            Html::parse_fragment(&patch.content),
            Html::parse_fragment(
                r#"<p id="p:test"><a href="https://example.invalid">ref</a> <b>NEW</b> beta</p>"#
            )
        );
        assert!(
            build_replace_block_text_patch(&unique_detail, "p:test", "alpha", "alpha")
                .unwrap()
                .is_none()
        );

        // 4. Line breaks (<br />), paragraphs (<p>), and table cells (<td>) preserve boundaries:
        //    - text across a boundary does NOT falsely concatenate into a duplicate match
        //    - duplicate matches in separate lines/cells of the same target block ARE detected
        let boundary_detail = parse_onenote_page_xhtml(
            sample_summary("Boundaries"),
            r#"<html><body>
                <div id="div:1">
                    <p id="p:br-unique">alpha beta / alpha <br />beta</p>
                    <p id="p:br-dup">alpha beta<br />alpha <b>beta</b></p>
                    <table id="table:unique">
                        <tr><td>alpha </td><td>beta</td></tr>
                        <tr><td>alpha beta</td><td>keep</td></tr>
                    </table>
                    <table id="table:dup">
                        <tr><td>alpha beta</td><td>alpha <b>beta</b></td></tr>
                    </table>
                </div>
            </body></html>"#,
        );
        let br_patch =
            build_replace_block_text_patch(&boundary_detail, "p:br-unique", "alpha beta", "NEW")
                .unwrap()
                .expect("line break must not merge 'alpha ' + 'beta' into a duplicate");
        assert!(br_patch.content.contains("NEW / alpha "));

        let br_dup_err =
            build_replace_block_text_patch(&boundary_detail, "p:br-dup", "alpha beta", "NEW")
                .unwrap_err();
        assert!(br_dup_err.to_string().contains("ambiguous"));

        let tbl_patch =
            build_replace_block_text_patch(&boundary_detail, "table:unique", "alpha beta", "NEW")
                .unwrap()
                .expect("table cell boundary must not merge adjacent cells");
        assert!(tbl_patch.content.contains("<td>NEW</td>"));
        assert!(tbl_patch.content.contains("<td>alpha </td>"));

        let tbl_dup_err =
            build_replace_block_text_patch(&boundary_detail, "table:dup", "alpha beta", "NEW")
                .unwrap_err();
        assert!(tbl_dup_err.to_string().contains("ambiguous"));
    }

    #[test]
    fn implicit_page_update_keeps_exact_node_alignment_while_explicit_block_replace_rejects_visible_duplicate(
    ) {
        // Single-div page: explicit block replace rejects the visible duplicate across <b>,
        // while implicit full-page Markdown update keeps exact-node replacement on p:test
        // instead of falling back to replacing div:only structurally.
        let single_div = parse_onenote_page_xhtml(
            sample_summary("Single Div"),
            r#"<html><body><div id="div:only"><p id="p:test" style="text-align:center">alpha beta / alpha <b>beta</b></p></div></body></html>"#,
        );
        assert!(
            build_replace_block_text_patch(&single_div, "p:test", "alpha beta", "NEW")
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        let single_edited_md = single_div.body_markdown.replacen("alpha beta", "NEW", 1);
        let single_cmds =
            build_replace_page_body_commands(&single_div, None, &single_edited_md).unwrap();
        assert_eq!(single_cmds.len(), 1);
        assert_eq!(
            single_cmds[0].target, "p:test",
            "implicit page update must target p:test surgically rather than replacing div:only"
        );
        assert_eq!(
            Html::parse_fragment(&single_cmds[0].content),
            Html::parse_fragment(
                r#"<p id="p:test" style="text-align:center">NEW / alpha <b>beta</b></p>"#
            )
        );

        // Multi-region page: implicit full-page Markdown update still edits p:test surgically
        // and preserves the sibling region and inline bold formatting.
        let multi_region = parse_onenote_page_xhtml(
            sample_summary("Multi Region"),
            r#"<html><body>
                <div id="div:left" style="position:absolute;left:0">
                    <p id="p:test">alpha beta / alpha <b>beta</b></p>
                </div>
                <div id="div:right" style="position:absolute;left:100px">
                    <p id="p:side">untouched</p>
                </div>
            </body></html>"#,
        );
        assert!(
            build_replace_block_text_patch(&multi_region, "p:test", "alpha beta", "NEW")
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        let multi_edited_md = multi_region.body_markdown.replacen("alpha beta", "NEW", 1);
        let multi_cmds =
            build_replace_page_body_commands(&multi_region, None, &multi_edited_md).unwrap();
        assert_eq!(multi_cmds.len(), 1);
        assert_eq!(multi_cmds[0].target, "p:test");
        assert_eq!(
            Html::parse_fragment(&multi_cmds[0].content),
            Html::parse_fragment(r#"<p id="p:test">NEW / alpha <b>beta</b></p>"#)
        );
    }

    #[test]
    fn changed_body_without_generated_ids_rejects_replacement() {
        let detail = parse_onenote_page_xhtml(
            sample_summary("No IDs"),
            "<html><body><div><p>Before replacement</p></div></body></html>",
        );
        let error =
            build_replace_page_body_commands(&detail, None, "After replacement").unwrap_err();
        assert!(error.to_string().contains("no generated ID"));
        assert!(error.to_string().contains("append"));
    }

    #[test]
    fn test_multipart_new_page_and_append_payloads_and_page_replace() {
        // 1. Single-part new page (no images)
        let simple_page = OutgoingOnenotePage {
            title: "단일 페이지 & <테스트>".to_string(),
            markdown_body: "본문 내용".to_string(),
            inline_images: Vec::new(),
            level: None,
        };
        let (bytes_single, ct_single) = compile_new_page_payload(&simple_page);
        assert_eq!(ct_single, "application/xhtml+xml; charset=utf-8");
        let xhtml_str = String::from_utf8(bytes_single).unwrap();
        assert!(xhtml_str.contains("<title>단일 페이지 &amp; &lt;테스트&gt;</title>"));
        assert!(xhtml_str.contains("<meta name=\"created\" content=\""));
        assert!(xhtml_str.contains("<p>본문 내용</p>"));

        // 2. Multipart new page (with inline image)
        let img = InlineImageUpload {
            temp_id: "part1".to_string(),
            mime_type: "image/png".to_string(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            file_name: Some("diagram.png".to_string()),
        };
        let multi_page = OutgoingOnenotePage {
            title: "이미지 페이지".to_string(),
            markdown_body: "설명 텍스트".to_string(),
            inline_images: vec![img.clone()],
            level: Some(1),
        };
        let (bytes_multi, ct_multi) = compile_new_page_payload(&multi_page);
        let boundary = ct_multi
            .strip_prefix("multipart/form-data; boundary=")
            .expect("expected multipart content-type");
        let multi_lossy = String::from_utf8_lossy(&bytes_multi);
        assert!(multi_lossy.contains(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"Presentation\""
        )));
        assert!(multi_lossy.contains("Content-Type: application/xhtml+xml; charset=utf-8"));
        assert!(multi_lossy.contains("src=\"name:part1\""));
        assert!(multi_lossy
            .contains("Content-Disposition: form-data; name=\"part1\"; filename=\"diagram.png\""));
        assert!(multi_lossy.ends_with(&format!("--{boundary}--\r\n")));

        // 3. Append payload: JSON without images, Multipart with images
        let (append_json, append_ct) =
            build_append_markdown_payload(Some("div:{abc}{32}"), "- [ ] 추가 할일", &[]);
        assert_eq!(append_ct, "application/json");
        let parsed_cmds: Vec<OnenotePatchCommand> = serde_json::from_slice(&append_json).unwrap();
        assert_eq!(parsed_cmds.len(), 1);
        assert_eq!(parsed_cmds[0].target, "div:{abc}{32}");
        assert_eq!(parsed_cmds[0].action, "append");
        assert_eq!(
            parsed_cmds[0].content,
            r#"<p data-tag="to-do">추가 할일</p>"#
        );

        let (append_mp, append_mp_ct) =
            build_append_markdown_payload(None, "캡처 첨부", std::slice::from_ref(&img));
        assert!(append_mp_ct.starts_with("multipart/form-data; boundary="));
        let append_mp_str = String::from_utf8_lossy(&append_mp);
        assert!(append_mp_str.contains("Content-Disposition: form-data; name=\"Commands\""));
        assert!(append_mp_str.contains("\"target\":\"body\""));
        assert!(append_mp_str.contains("name=\"part1\"; filename=\"diagram.png\""));

        // 4. Replace block & Replace full page body
        let block_patch = build_replace_block_patch("p:{guid}{99}", "**수정됨**");
        assert_eq!(block_patch.target, "p:{guid}{99}");
        assert_eq!(block_patch.action, "replace");
        assert_eq!(block_patch.content, "<p><strong>수정됨</strong></p>");

        let detail = parse_onenote_page_xhtml(
            sample_summary("기존 제목"),
            r#"<html><head><title>기존 제목</title></head><body><div id="div:{main}{1}"><p id="p:1">예전 본문</p></div></body></html>"#,
        );
        let page_cmds =
            build_replace_page_body_commands(&detail, Some("새 제목 & v2"), "## 새 섹션\n\n내용")
                .unwrap();
        assert_eq!(page_cmds.len(), 2);
        assert_eq!(page_cmds[0].target, "title");
        assert_eq!(page_cmds[0].content, "새 제목 &amp; v2");
        assert_eq!(page_cmds[1].target, "div:{main}{1}");
        assert_eq!(page_cmds[1].action, "replace");
        assert_eq!(
            page_cmds[1].content,
            r#"<div id="div:{main}{1}"><h2>새 섹션</h2><p>내용</p></div>"#
        );
    }

    #[test]
    fn regression_onenote_bug_01_widens_anchor_in_node_and_refuses_ambiguous_div_fallback() {
        // UTF-8 repeated-char insertion & repeated-zero replacement inside plain and absolute divs
        for container in [
            r#"<div id="div:abs" style="position:absolute;left:10px">"#,
            r#"<div id="div:plain">"#,
        ] {
            let xhtml = format!(
                r#"<html><body>{container}<p id="p:ko" data-id="ko-1" style="color:navy">안건 안건</p><p id="p:n" data-id="n-1" style="margin:0">000 400 40 400</p><p id="p:sib">유지</p></div></body></html>"#
            );
            let detail = parse_onenote_page_xhtml(sample_summary("UTF8"), &xhtml);
            let edited = detail
                .body_markdown
                .replace("안건 안건", "안건 안건들")
                .replace("400 40 400", "400 45 400");
            let cmds = build_replace_page_body_commands(&detail, None, &edited).unwrap();
            assert_eq!(cmds.len(), 2);
            assert_eq!(cmds[0].target, "p:ko");
            assert_eq!(
                Html::parse_fragment(&cmds[0].content),
                Html::parse_fragment(
                    r#"<p id="p:ko" data-id="ko-1" style="color:navy">안건 안건들</p>"#
                )
            );
            assert_eq!(cmds[1].target, "p:n");
            assert_eq!(
                Html::parse_fragment(&cmds[1].content),
                Html::parse_fragment(
                    r#"<p id="p:n" data-id="n-1" style="margin:0">000 400 45 400</p>"#
                )
            );
        }

        // Insertion right after heading prefix "# " with repeated char must not latch onto "# "
        let heading_detail = parse_onenote_page_xhtml(
            sample_summary("H"),
            r#"<html><body><div id="div:h"><h1 id="h1:1">a a</h1></div></body></html>"#,
        );
        let h_cmds = build_replace_page_body_commands(&heading_detail, None, "# x a a").unwrap();
        assert_eq!(h_cmds.len(), 1);
        assert_eq!(h_cmds[0].target, "h1:1");
        assert_eq!(
            Html::parse_fragment(&h_cmds[0].content),
            Html::parse_fragment(r#"<h1 id="h1:1">x a a</h1>"#)
        );
    }

    #[test]
    fn regression_onenote_bug_05_cell_order_nested_table_and_li_child_todos() {
        let xhtml = r#"<html><body>
            <div id="div:1">
                <table id="table:outer">
                    <tr>
                        <td>앞<img id="img:1" alt="Diagram" src="https://example.invalid/r1" /><table id="table:inner"><tr><td>INNERCELLZEBRA</td><td>77</td></tr><tr><td>Deep</td><td>Row</td></tr></table>뒤</td>
                    </tr>
                </table>
                <ul id="ul:1">
                    <li id="li:s"><span style="color:blue" data-tag="to-do,important">Span item</span><ul><li id="li:sub"><span data-tag="to-do">Sub item</span></li></ul></li>
                    <li id="li:p_noid"><p data-tag="to-do">No-id p item</p></li>
                    <li id="li:p_id"><p id="p:inner" data-tag="to-do:completed">Id p item</p></li>
                </ul>
            </div>
        </body></html>"#;

        let detail = parse_onenote_page_xhtml(sample_summary("B05"), xhtml);
        assert_eq!(detail.blocks[0].element_id.as_deref(), Some("table:outer"));
        if let OnenoteBlockKind::Table { rows, .. } = &detail.blocks[0].kind {
            assert_eq!(
                rows.len(),
                1,
                "outer table must not collect inner table rows"
            );
        } else {
            panic!("expected outer table first");
        }
        let md = &detail.body_markdown;
        assert!(
            md.find("앞").unwrap() < md.find("![Diagram](https://example.invalid/r1)").unwrap()
        );
        assert!(
            md.find("![Diagram](https://example.invalid/r1)").unwrap()
                < md.find("INNERCELLZEBRA 77").unwrap()
        );
        assert!(md.find("INNERCELLZEBRA 77").unwrap() < md.find("Deep Row").unwrap());
        assert!(md.find("Deep Row").unwrap() < md.find("뒤").unwrap());
        assert_eq!(md.matches("INNERCELLZEBRA").count(), 1);
        assert_eq!(detail.body_plain.matches("INNERCELLZEBRA").count(), 1);

        // li>span with nested ul preserves nested ul & important tag while targeting li:s
        let span_blk = find_block_by_element_id(&detail, "li:s").unwrap();
        assert_eq!(
            span_blk.tag,
            Some(OnenoteTagKind::Todo { completed: false })
        );
        let patch_s = build_todo_state_patch(span_blk, true).unwrap();
        assert_eq!(patch_s.target, "li:s");
        assert_eq!(
            Html::parse_fragment(&patch_s.content),
            Html::parse_fragment(
                r#"<li id="li:s" data-tag="to-do:completed,important"><span style="color:blue">Span item</span><ul><li id="li:sub"><span data-tag="to-do">Sub item</span></li></ul></li>"#
            )
        );

        // li>p without id falls back to li:p_noid
        let p_noid_blk = find_block_by_element_id(&detail, "li:p_noid").unwrap();
        assert_eq!(
            p_noid_blk.tag,
            Some(OnenoteTagKind::Todo { completed: false })
        );
        let patch_pn = build_todo_state_patch(p_noid_blk, true).unwrap();
        assert_eq!(patch_pn.target, "li:p_noid");
        assert_eq!(
            Html::parse_fragment(&patch_pn.content),
            Html::parse_fragment(
                r#"<li id="li:p_noid" data-tag="to-do:completed"><p>No-id p item</p></li>"#
            )
        );

        // li>p with id targets p:inner directly
        let p_id_blk = find_block_by_element_id(&detail, "p:inner").unwrap();
        assert_eq!(p_id_blk.tag, Some(OnenoteTagKind::Todo { completed: true }));
        let patch_pi = build_todo_state_patch(p_id_blk, false).unwrap();
        assert_eq!(patch_pi.target, "p:inner");
        assert_eq!(
            Html::parse_fragment(&patch_pi.content),
            Html::parse_fragment(r#"<p id="p:inner" data-tag="to-do">Id p item</p>"#)
        );
    }

    #[test]
    fn markdown_link_url_keeps_balanced_parentheses() {
        // Balanced parentheses stay inside the URL; trailing text is untouched.
        let html = markdown_to_onenote_html_fragment(
            "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)) is fast",
            &[],
        );
        assert_eq!(
            html,
            r#"<p><a href="https://en.wikipedia.org/wiki/Rust_(programming_language)">Rust</a> is fast</p>"#
        );

        // No parentheses in the URL.
        let html = markdown_to_onenote_html_fragment("[a](https://example.com/u) and (note)", &[]);
        assert_eq!(
            html,
            r#"<p><a href="https://example.com/u">a</a> and (note)</p>"#
        );

        // Nested parentheses.
        let html = markdown_to_onenote_html_fragment("[n](https://h/((x)))!", &[]);
        assert_eq!(html, r#"<p><a href="https://h/((x))">n</a>!</p>"#);

        // Escaped paren inside destination.
        let html = markdown_to_onenote_html_fragment(r"[e](https://h/a\)b) rest", &[]);
        assert_eq!(html, r#"<p><a href="https://h/a)b">e</a> rest</p>"#);

        // Image form with balanced parens.
        let html = markdown_to_onenote_html_fragment("![alt](https://h/a_(1).png)", &[]);
        assert_eq!(
            html,
            r#"<p><img src="https://h/a_(1).png" alt="alt" /></p>"#
        );

        // Empty URL does not emit an unsafe empty <a>.
        let html = markdown_to_onenote_html_fragment("[a]()", &[]);
        assert!(!html.contains("<a "), "{html}");
    }

    #[test]
    fn markdown_to_xhtml_keeps_parenthesised_link_and_image_urls() {
        let html = markdown_to_onenote_html_fragment(
            "See [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)) now.\n\n![diagram](https://h/a_(1).png)",
            &[],
        );
        assert!(
            html.contains(r#"href="https://en.wikipedia.org/wiki/Rust_(programming_language)""#),
            "{html}"
        );
        assert!(html.contains(" now."), "{html}");
        assert!(!html.contains(") now."), "{html}");
        assert!(html.contains("https://h/a_(1).png"), "{html}");
    }

    #[test]
    fn xhtml_walkers_strip_xml_office_svg_canvas_noscript_template_and_display_none() {
        let xhtml = r#"<!DOCTYPE html>
<html>
  <head><title>Noise Check</title><style>.x { color: red; }</style></head>
  <body>
    <xml><o:p>meta</o:p></xml>
    <svg><desc>secret</desc><rect width="10" height="10"/></svg>
    <canvas>canvas-fallback</canvas>
    <noscript>noscript-text</noscript>
    <template><p>template-text</p></template>
    <div style="display:none">hidden</div>
    <p>Visible<span style="display: none !important">inline-hidden</span><svg><desc>inline-svg</desc></svg><o:p>inline-op</o:p></p>
    <table>
      <tr>
        <td>CellVisible<xml><o:p>cell-meta</o:p></xml><svg><desc>cell-svg</desc></svg><span style="display:none">cell-hidden</span></td>
      </tr>
    </table>
  </body>
</html>"#;

        let parsed = parse_onenote_page_xhtml(sample_summary("Noise Check"), xhtml);
        let plain = &parsed.body_plain;
        let md = &parsed.body_markdown;

        assert!(
            plain.contains("Visible"),
            "expected Visible in plain: {plain}"
        );
        assert!(
            plain.contains("CellVisible"),
            "expected CellVisible in plain: {plain}"
        );
        for leaked in [
            "meta",
            "secret",
            "canvas-fallback",
            "noscript-text",
            "template-text",
            "hidden",
            "inline-hidden",
            "inline-svg",
            "inline-op",
            "cell-meta",
            "cell-svg",
            "cell-hidden",
        ] {
            assert!(
                !plain.contains(leaked),
                "leaked noise token '{leaked}' in body_plain:\n{plain}"
            );
            assert!(
                !md.contains(leaked),
                "leaked noise token '{leaked}' in body_markdown:\n{md}"
            );
        }
    }
}
