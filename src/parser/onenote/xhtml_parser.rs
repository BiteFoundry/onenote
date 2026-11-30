//! OneNote XHTML document walker (`parse_onenote_page_xhtml` and block/list traversal).

use std::sync::LazyLock;

use chrono::Utc;
use scraper::{ElementRef, Html, Node, Selector};

use crate::models::{
    OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary, OnenoteResource,
    OnenoteTagKind, RichSpan, TextStyleFlags,
};

use super::html_helpers::{
    apply_css_style, collapse_html_whitespace, collect_raw_text, detect_code_lang,
    has_display_none, is_ignored_noise_tag, is_monospace_style, non_empty_attr,
    normalize_xhtml_for_html5ever, parse_data_tag, push_inline_text, push_raw_span,
    spans_are_blank, trim_spans,
};
use super::patch::can_replace_element;
use super::render::{onenote_blocks_to_markdown, onenote_blocks_to_plain};

static TITLE_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("head > title, title").expect("valid title selector"));
pub(super) static BODY_SELECTOR: LazyLock<Selector> =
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

pub(super) struct OnenoteXhtmlParser {
    pub(super) blocks: Vec<OnenoteBlock>,
    pub(super) resources: Vec<OnenoteResource>,
    pub(super) loose_spans: Vec<RichSpan>,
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
}
