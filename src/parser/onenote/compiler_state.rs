//! GFM Markdown -> OneNote XHTML compiler state, frame finalization, and multipart payload builders.

use bitefoundry_html::pulldown_cmark::{BlockQuoteKind, Options, Parser, TextMergeStream};
use chrono::Utc;

use crate::models::{InlineImageUpload, OutgoingOnenotePage};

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
pub(super) struct RenderedListItem {
    pub(super) task_tag: Option<&'static str>,
    pub(super) html: String,
    pub(super) has_nested_block: bool,
}

#[derive(Debug)]
pub(super) struct ParagraphState {
    pub(super) segments: Vec<(Option<&'static str>, String)>,
    pub(super) current_tag: Option<&'static str>,
    pub(super) current_html: String,
    pub(super) at_line_start: bool,
    pub(super) pending_soft_break: bool,
    pub(super) allow_tag_split: bool,
    pub(super) open_u: usize,
}

impl ParagraphState {
    pub(super) fn new(allow_tag_split: bool) -> Self {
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

    pub(super) fn flush_pending_break(&mut self) {
        if self.pending_soft_break {
            self.current_html.push_str("<br />");
            self.pending_soft_break = false;
        }
    }

    pub(super) fn close_open_u(&mut self) {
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
pub(super) struct BlockQuoteState {
    pub(super) kind: Option<BlockQuoteKind>,
    pub(super) buf: String,
    pub(super) para_count: usize,
    pub(super) has_non_para_block: bool,
    pub(super) first_para_inner: Option<String>,
    pub(super) seen_any_content: bool,
}

#[derive(Debug)]
pub(super) struct ListState {
    pub(super) ordered: bool,
    pub(super) start: Option<u64>,
    pub(super) is_top_level: bool,
    pub(super) items: Vec<RenderedListItem>,
}

#[derive(Debug)]
pub(super) struct ListItemState {
    pub(super) task_tag: Option<&'static str>,
    pub(super) buf: String,
    pub(super) para_count: usize,
    pub(super) has_nested_block: bool,
    pub(super) open_u: usize,
}

#[derive(Debug)]
pub(super) struct HeadingState {
    pub(super) level: u8,
    pub(super) tag_attr: Option<&'static str>,
    pub(super) buf: String,
    pub(super) at_start: bool,
    pub(super) open_u: usize,
}

#[derive(Debug)]
pub(super) struct CodeBlockState {
    pub(super) lang: String,
    pub(super) buf: String,
}

#[derive(Debug)]
pub(super) struct ImageCapture {
    pub(super) dest_url: String,
    pub(super) alt: String,
}

#[derive(Debug)]
pub(super) enum ContainerFrame {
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
pub(super) struct OnenoteXhtmlCompiler {
    pub(super) root: String,
    pub(super) frames: Vec<ContainerFrame>,
    pub(super) inline_depth: usize,
    pub(super) link_open_stack: Vec<bool>,
    pub(super) image_capture: Option<ImageCapture>,
}

impl OnenoteXhtmlCompiler {
    pub(super) fn finalize_frame(&mut self, frame: ContainerFrame) {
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

pub(super) fn gfm_callout_style(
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

pub(super) fn parse_gfm_callout_prefix(trimmed_start: &str) -> Option<(BlockQuoteKind, &str)> {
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

pub(super) fn is_inline_br_tag(trimmed: &str) -> bool {
    trimmed.eq_ignore_ascii_case("<br>")
        || trimmed.eq_ignore_ascii_case("<br/>")
        || trimmed.eq_ignore_ascii_case("<br />")
}

pub(super) fn parse_tag_prefix(trimmed_start: &str) -> Option<(&'static str, &str)> {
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

pub(super) fn is_safe_onenote_link_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("onenote:")
}

pub(super) fn is_safe_onenote_image_src(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("name:")
        || lower.starts_with("data:image/")
}

pub(super) fn push_xml_escaped_char(out: &mut String, ch: char) {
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

pub(super) fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        push_xml_escaped_char(&mut out, ch);
    }
    out
}

pub(super) fn escape_xml_attr(input: &str) -> String {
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

pub(super) fn build_multipart_payload(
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

pub(super) fn sanitize_mime_token(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '"'))
        .collect()
}

pub(super) fn default_ext_for_mime(mime: &str) -> &'static str {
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
