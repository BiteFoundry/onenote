//! Render structured `OnenoteBlock`s and `RichSpan`s to GFM Markdown, plain text, and XHTML.

use crate::models::{OnenoteBlock, OnenoteBlockKind, OnenoteTagKind, RichSpan};

use super::compiler_state::{escape_xml, escape_xml_attr};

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

pub(super) fn spans_to_plain(spans: &[RichSpan]) -> String {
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

pub(super) fn spans_to_onenote_xhtml(spans: &[RichSpan]) -> String {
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

pub(super) fn render_table_to_markdown(
    headers: &[Vec<RichSpan>],
    rows: &[Vec<Vec<RichSpan>>],
) -> String {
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

pub(super) fn tag_inline_prefix_md(tag: &OnenoteTagKind) -> String {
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

pub(super) fn tag_inline_prefix_plain(tag: &OnenoteTagKind) -> String {
    tag_inline_prefix_md(tag)
}
