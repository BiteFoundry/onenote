use bitefoundry_html::layout::{
    render_wrapped_table, wrap_styled_spans, TableBorder, TableSpec, WrapPrefix,
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

use crate::{
    models::{OnenoteBlock, OnenoteBlockKind, OnenoteTagKind, RichSpan},
    ui::{nav_pane::ONENOTE_PURPLE, theme::Theme},
};

pub(super) fn expand_block_hrefs(block: &OnenoteBlock) -> OnenoteBlock {
    let kind = match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => OnenoteBlockKind::Heading {
            level: *level,
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Paragraph { spans } => OnenoteBlockKind::Paragraph {
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => OnenoteBlockKind::ListItem {
            ordered: *ordered,
            index: *index,
            depth: *depth,
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Quote { spans } => OnenoteBlockKind::Quote {
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Table { headers, rows } => OnenoteBlockKind::Table {
            headers: headers
                .iter()
                .map(|c| expand_inline_href_spans(c, true))
                .collect(),
            rows: rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|c| expand_inline_href_spans(c, true))
                        .collect()
                })
                .collect(),
        },
        other => other.clone(),
    };
    OnenoteBlock {
        element_id: block.element_id.clone(),
        tag: block.tag.clone(),
        raw_html: block.raw_html.clone(),
        kind,
    }
}

pub(super) fn style_for_rich_span(span: &RichSpan, base_style: Style, theme: &Theme) -> Style {
    let mut st = base_style;
    if span.style.bold {
        st = st.add_modifier(Modifier::BOLD);
    }
    if span.style.italic {
        st = st.add_modifier(Modifier::ITALIC);
    }
    if span.style.strike {
        st = st.add_modifier(Modifier::CROSSED_OUT);
    }
    if span.style.underline || span.style.link_url.is_some() {
        st = st.add_modifier(Modifier::UNDERLINED);
    }
    if span.style.link_url.is_some() {
        st = st.fg(theme.accent);
    }
    if span.style.code {
        st = st.fg(Color::Rgb(245, 194, 107)).bg(Color::Rgb(36, 38, 48));
    }
    st
}

pub(super) fn rich_spans_to_ratatui(
    spans: &[RichSpan],
    base_style: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
    spans
        .iter()
        .map(|sp| Span::styled(sp.text.clone(), style_for_rich_span(sp, base_style, theme)))
        .collect()
}

pub(super) fn expand_inline_href_spans(
    spans: &[RichSpan],
    show_inline_hrefs: bool,
) -> Vec<RichSpan> {
    if !show_inline_hrefs {
        return spans.to_vec();
    }
    let mut out = Vec::with_capacity(spans.len() * 2);
    for sp in spans {
        out.push(sp.clone());
        if let Some(url) = sp.style.link_url.as_deref() {
            let trimmed = url.trim();
            if !trimmed.is_empty() && !sp.text.contains(trimmed) {
                out.push(RichSpan {
                    text: format!(" ({trimmed})"),
                    style: crate::models::TextStyleFlags::default(),
                });
            }
        }
    }
    out
}

pub(super) fn wrap_rich_spans(
    spans: &[RichSpan],
    max_width: usize,
    prefix: WrapPrefix<'_>,
    base_style: Style,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let styled = rich_spans_to_ratatui(spans, base_style, theme);
    wrap_styled_spans(&styled, max_width, prefix)
}

/// Renders a crisp Unicode box-drawn table (`┌──┬──┐` / `│  │  │` / `├──┼──┤` / `└──┴──┘`) fit to `max_width`
/// via the shared `bitefoundry_html::layout::render_wrapped_table` primitive (lossless multi-line cells,
/// strict `line.width() <= max_width`, stacked fallback on ultra-narrow viewports).
pub fn render_unicode_table(
    headers: &[Vec<RichSpan>],
    rows: &[Vec<Vec<RichSpan>>],
    selected: bool,
    theme: &Theme,
    max_width: usize,
) -> Vec<Line<'static>> {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return Vec::new();
    }

    let border_style = if selected {
        Style::default().fg(ONENOTE_PURPLE)
    } else {
        theme.muted_style()
    };
    let header_style = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let cell_style = Style::default().fg(theme.fg);

    let has_non_empty_header = headers
        .iter()
        .any(|cell| cell.iter().any(|sp| !sp.text.trim().is_empty()));
    let styled_headers: Vec<Vec<Span<'static>>> = if has_non_empty_header {
        (0..col_count)
            .map(|c| {
                headers
                    .get(c)
                    .map(|cell| rich_spans_to_ratatui(cell, header_style, theme))
                    .unwrap_or_default()
            })
            .collect()
    } else {
        Vec::new()
    };

    let styled_rows: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .map(|row| {
            (0..col_count)
                .map(|c| {
                    row.get(c)
                        .map(|cell| rich_spans_to_ratatui(cell, cell_style, theme))
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();

    let spec = TableSpec {
        headers: &styled_headers,
        rows: &styled_rows,
        alignments: &[],
        border: TableBorder::Box,
        prefix: &[],
        border_style,
        header_style,
        cell_style,
    };
    render_wrapped_table(&spec, max_width)
}

/// Converts a single `OnenoteBlock` back into clean Markdown for surgical block editing (`e`).
pub fn block_to_markdown(block: &OnenoteBlock) -> String {
    let todo_prefix = match &block.tag {
        Some(OnenoteTagKind::Todo { completed: false }) => "- [ ] ",
        Some(OnenoteTagKind::Todo { completed: true }) => "- [x] ",
        _ => "",
    };

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            format!(
                "{} {}",
                "#".repeat((*level).clamp(1, 6) as usize),
                spans_to_markdown(spans)
            )
        }
        OnenoteBlockKind::Paragraph { spans } => {
            format!("{todo_prefix}{}", spans_to_markdown(spans))
        }
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            let indent = "  ".repeat(*depth as usize);
            if !todo_prefix.is_empty() {
                format!("{indent}{todo_prefix}{}", spans_to_markdown(spans))
            } else if *ordered {
                format!(
                    "{indent}{}. {}",
                    index.unwrap_or(1),
                    spans_to_markdown(spans)
                )
            } else {
                format!("{indent}- {}", spans_to_markdown(spans))
            }
        }
        OnenoteBlockKind::Quote { spans } => format!("> {}", spans_to_markdown(spans)),
        OnenoteBlockKind::CodeBlock { lang, code } => {
            let l = lang.as_deref().unwrap_or("");
            format!("```{l}\n{code}\n```")
        }
        OnenoteBlockKind::Table { headers, rows } => {
            let cols = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if cols == 0 {
                return String::new();
            }
            let mut md = Vec::new();
            let h_cells: Vec<String> = (0..cols)
                .map(|c| {
                    headers
                        .get(c)
                        .map(|s| spans_to_markdown(s))
                        .unwrap_or_default()
                })
                .collect();
            md.push(format!("| {} |", h_cells.join(" | ")));
            md.push(format!("| {} |", vec!["---"; cols].join(" | ")));
            for r in rows {
                let r_cells: Vec<String> = (0..cols)
                    .map(|c| r.get(c).map(|s| spans_to_markdown(s)).unwrap_or_default())
                    .collect();
                md.push(format!("| {} |", r_cells.join(" | ")));
            }
            md.join("\n")
        }
        OnenoteBlockKind::Image { alt, src, .. } => {
            format!("![{}]({src})", alt.as_deref().unwrap_or("image"))
        }
        OnenoteBlockKind::Attachment { name, src, .. } => format!("[{name}]({src})"),
        OnenoteBlockKind::Divider => "---".to_string(),
    }
}

pub(super) fn spans_plain_text(spans: &[RichSpan]) -> String {
    let mut out = String::new();
    for s in spans {
        out.push_str(&s.text);
    }
    out
}

pub(super) fn spans_to_markdown(spans: &[RichSpan]) -> String {
    crate::parser::onenote::spans_to_markdown(spans)
}

pub(super) fn truncate_clean(text: &str, max_width: usize) -> String {
    crate::ui::chrome::truncate_width(text, max_width)
}

pub(super) fn short_timestamp(iso: &str) -> String {
    if let (Some(date), Some(time)) = (iso.get(0..10), iso.get(11..16)) {
        format!("{date} {time}")
    } else {
        iso.to_string()
    }
}
