use bitefoundry_html::layout::{wrap_styled_spans, WrapPrefix};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use smallvec::{smallvec, SmallVec};
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::RenderedTerminalImage,
    models::{OnenoteBlock, OnenoteBlockKind, OnenoteTagKind, RichSpan},
    ui::{hitmap::HitTarget, nav_pane::ONENOTE_PURPLE, theme::Theme},
};

use super::{
    rich::{render_unicode_table, spans_plain_text, truncate_clean, wrap_rich_spans},
    RenderedLine,
};

fn tag_badge(tag: Option<&OnenoteTagKind>, theme: &Theme) -> Option<(&'static str, Style, bool)> {
    match tag? {
        OnenoteTagKind::Todo { completed: false } => Some((
            "☐ ",
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
            true,
        )),
        OnenoteTagKind::Todo { completed: true } => Some((
            "☑ ",
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD),
            true,
        )),
        OnenoteTagKind::Important => Some((
            "★ ",
            Style::default()
                .fg(Color::Rgb(245, 194, 66))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Question => Some((
            "❓ ",
            Style::default()
                .fg(Color::Rgb(86, 212, 221))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Critical => Some((
            "❗ ",
            Style::default()
                .fg(Color::Rgb(242, 95, 92))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Highlight => Some((
            "🖍 ",
            Style::default()
                .fg(Color::Rgb(255, 226, 102))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Idea => Some((
            "💡 ",
            Style::default()
                .fg(Color::Rgb(245, 194, 66))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Custom(_) => Some(("🏷 ", theme.accent_style(), false)),
    }
}

struct BlockRenderCtx<'a> {
    block_idx: usize,
    selected: bool,
    sel_marker: &'static str,
    sel_marker_style: Style,
    row_bg: Option<Color>,
    todo_completed: bool,
    badge_info: Option<(&'static str, Style, bool)>,
    block_hit: HitTarget,
    theme: &'a Theme,
    width: usize,
}

fn render_heading_block(
    out: &mut Vec<RenderedLine>,
    ctx: &BlockRenderCtx<'_>,
    level: u8,
    spans: &[RichSpan],
) {
    let heading_color = match level {
        1 => ONENOTE_PURPLE,
        2 => Color::Rgb(110, 168, 255),
        3 => Color::Rgb(86, 212, 221),
        _ => ctx.theme.fg,
    };
    let prefix_hashes = format!("{} ", "#".repeat(level.clamp(1, 6) as usize));
    let mut base_style = Style::default()
        .fg(heading_color)
        .add_modifier(Modifier::BOLD);
    if let Some(bg) = ctx.row_bg {
        base_style = base_style.bg(bg);
    }
    if ctx.todo_completed {
        base_style = base_style.add_modifier(Modifier::DIM | Modifier::CROSSED_OUT);
    }

    render_rich_text_lines(
        out,
        ctx.block_idx,
        ctx.sel_marker,
        ctx.sel_marker_style,
        &prefix_hashes,
        base_style,
        None,
        ctx.badge_info,
        spans,
        base_style,
        ctx.row_bg,
        ctx.theme,
        ctx.width,
    );

    if level <= 2 {
        let max_seg_w = spans_plain_text(spans)
            .split('\n')
            .map(|s| UnicodeWidthStr::width(s.trim_end_matches('\r')))
            .max()
            .unwrap_or(0);
        let text_w = max_seg_w + (level as usize) + 1;
        let rule_char = if level == 1 { "═" } else { "─" };
        let max_rule_w = ctx.width.saturating_sub(4);
        let rule_len = text_w.min(max_rule_w).max(6.min(max_rule_w));
        let rule = rule_char.repeat(rule_len);
        out.push(RenderedLine::clickable(
            Line::from(vec![
                Span::raw("  "),
                Span::styled(rule, Style::default().fg(heading_color)),
            ]),
            ctx.block_hit,
        ));
    }
}

fn render_code_block(
    out: &mut Vec<RenderedLine>,
    ctx: &BlockRenderCtx<'_>,
    lang: Option<&str>,
    code: &str,
) {
    let sel_w = UnicodeWidthStr::width(ctx.sel_marker);
    let box_w = ctx
        .width
        .saturating_sub(sel_w + 2)
        .min(ctx.width.saturating_sub(sel_w))
        .max(6);
    let lang_raw = lang
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("code");
    let lang_label = truncate_clean(lang_raw, box_w.saturating_sub(5).max(1));
    let top_label = format!("─ {lang_label} ");
    let top_rem = box_w.saturating_sub(UnicodeWidthStr::width(top_label.as_str()) + 2);
    let border_st = if ctx.selected {
        Style::default().fg(ONENOTE_PURPLE)
    } else {
        ctx.theme.muted_style()
    };
    let code_bg = Color::Rgb(28, 30, 38);
    let code_st = Style::default().fg(Color::Rgb(220, 228, 240)).bg(code_bg);

    out.push(RenderedLine::clickable(
        Line::from(vec![
            Span::styled(ctx.sel_marker, ctx.sel_marker_style),
            Span::styled(format!("┌{top_label}{}┐", "─".repeat(top_rem)), border_st),
        ]),
        ctx.block_hit,
    ));

    let inner_code_w = box_w.saturating_sub(4).max(2);
    let wrapped = wrap_styled_spans(
        &[Span::styled(code.to_string(), code_st)],
        inner_code_w,
        WrapPrefix::empty(),
    );
    for line in wrapped {
        let pad = inner_code_w.saturating_sub(line.width());
        let mut row_spans = vec![
            Span::styled(ctx.sel_marker, ctx.sel_marker_style),
            Span::styled("│ ", border_st.bg(code_bg)),
        ];
        row_spans.extend(line.spans);
        if pad > 0 {
            row_spans.push(Span::styled(" ".repeat(pad), code_st));
        }
        row_spans.push(Span::styled(" │", border_st.bg(code_bg)));
        out.push(RenderedLine::clickable(
            Line::from(row_spans),
            ctx.block_hit,
        ));
    }

    out.push(RenderedLine::clickable(
        Line::from(vec![
            Span::styled(ctx.sel_marker, ctx.sel_marker_style),
            Span::styled(
                format!("└{}┘", "─".repeat(box_w.saturating_sub(2))),
                border_st,
            ),
        ]),
        ctx.block_hit,
    ));
}

fn push_resource_chip_lines(
    out: &mut Vec<RenderedLine>,
    ctx: &BlockRenderCtx<'_>,
    chip: String,
    chip_style: Style,
    resource_index: usize,
) {
    let sel_w = UnicodeWidthStr::width(ctx.sel_marker);
    let first_p = [Span::styled(ctx.sel_marker, ctx.sel_marker_style)];
    let cont_p = [Span::styled(" ".repeat(sel_w), ctx.sel_marker_style)];
    let off = sel_w as u16;
    for line in wrap_styled_spans(
        &[Span::styled(chip, chip_style)],
        ctx.width,
        WrapPrefix {
            first: &first_p,
            cont: &cont_p,
        },
    ) {
        let hit_w = (line.width() as u16).saturating_sub(off);
        let inline_hits: SmallVec<[(u16, u16, HitTarget); 2]> = if hit_w > 0 {
            smallvec![(off, hit_w, HitTarget::OnenoteResource(resource_index))]
        } else {
            SmallVec::new()
        };
        out.push(RenderedLine::with_inline(
            line,
            Some(ctx.block_hit),
            inline_hits,
        ));
    }
}

fn render_image_block(
    out: &mut Vec<RenderedLine>,
    ctx: &BlockRenderCtx<'_>,
    resource_index: usize,
    alt: Option<&str>,
    img_w: Option<u32>,
    img_h: Option<u32>,
    image_thumb: Option<&RenderedTerminalImage>,
) {
    let dim_tag = match (img_w, img_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => format!(" ({w}x{h})"),
        _ => String::new(),
    };
    let alt_tag = alt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|a| format!(" \"{a}\""))
        .unwrap_or_default();
    let chip = format!(
        "[IMG #{}{dim_tag}{alt_tag} — v preview]",
        resource_index + 1
    );
    let mut chip_style = Style::default()
        .fg(ONENOTE_PURPLE)
        .add_modifier(Modifier::BOLD);
    if let Some(bg) = ctx.row_bg {
        chip_style = chip_style.bg(bg);
    }
    push_resource_chip_lines(out, ctx, chip, chip_style, resource_index);

    if let Some(thumb) = image_thumb {
        for img_line in &thumb.lines {
            let mut spans = vec![Span::styled("    ", Style::default())];
            spans.extend(img_line.spans.clone());
            out.push(RenderedLine::with_inline(
                Line::from(spans),
                Some(ctx.block_hit),
                smallvec![(4, thumb.cols, HitTarget::OnenoteResource(resource_index))],
            ));
        }
    }
}

fn render_attachment_block(
    out: &mut Vec<RenderedLine>,
    ctx: &BlockRenderCtx<'_>,
    resource_index: usize,
    name: &str,
    mime_type: &str,
) {
    let is_html = crate::ui::app::is_html_resource_meta(Some(mime_type), Some(name));
    let is_md = crate::ui::app::is_markdown_resource_meta(Some(mime_type), Some(name));
    let chip = if is_html {
        format!("[HTML {name} ({mime_type}) — Enter/click preview]")
    } else if is_md {
        format!("[MD {name} ({mime_type}) — Enter/click preview]")
    } else {
        format!("[FILE {name} ({mime_type}) — A download]")
    };
    let mut chip_style = ctx.theme.accent_style().add_modifier(Modifier::BOLD);
    if let Some(bg) = ctx.row_bg {
        chip_style = chip_style.bg(bg);
    }
    push_resource_chip_lines(out, ctx, chip, chip_style, resource_index);
}

pub(super) fn render_block_into(
    out: &mut Vec<RenderedLine>,
    block_idx: usize,
    block: &OnenoteBlock,
    selected: bool,
    image_thumb: Option<&RenderedTerminalImage>,
    theme: &Theme,
    width: usize,
) {
    let sel_marker = if selected { "▸ " } else { "  " };
    let sel_marker_style = if selected {
        Style::default()
            .fg(ONENOTE_PURPLE)
            .bg(theme.selection_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let row_bg = if matches!(block.tag, Some(OnenoteTagKind::Highlight)) {
        Some(Color::Rgb(72, 60, 16))
    } else if selected {
        Some(theme.selection_bg)
    } else {
        None
    };

    let ctx = BlockRenderCtx {
        block_idx,
        selected,
        sel_marker,
        sel_marker_style,
        row_bg,
        todo_completed: matches!(block.tag, Some(OnenoteTagKind::Todo { completed: true })),
        badge_info: tag_badge(block.tag.as_ref(), theme),
        block_hit: HitTarget::OnenoteBlock(block_idx),
        theme,
        width,
    };

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            render_heading_block(out, &ctx, *level, spans);
        }
        OnenoteBlockKind::Paragraph { spans } => {
            let base_style = default_rich_base_style(ctx.todo_completed, ctx.row_bg, ctx.theme);
            render_rich_text_lines(
                out,
                ctx.block_idx,
                ctx.sel_marker,
                ctx.sel_marker_style,
                "",
                Style::default(),
                None,
                ctx.badge_info,
                spans,
                base_style,
                ctx.row_bg,
                ctx.theme,
                ctx.width,
            );
        }
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            let max_indent = ctx.width.saturating_sub(14);
            let indent_w = ((*depth).min(6) as usize * 2).min(max_indent);
            let indent = " ".repeat(indent_w);
            let bullet = if *ordered {
                format!("{indent}{}. ", index.unwrap_or(1))
            } else {
                format!("{indent}• ")
            };
            let mut bullet_style = Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = ctx.row_bg {
                bullet_style = bullet_style.bg(bg);
            }
            let base_style = default_rich_base_style(ctx.todo_completed, ctx.row_bg, ctx.theme);
            render_rich_text_lines(
                out,
                ctx.block_idx,
                ctx.sel_marker,
                ctx.sel_marker_style,
                &bullet,
                bullet_style,
                None,
                ctx.badge_info,
                spans,
                base_style,
                ctx.row_bg,
                ctx.theme,
                ctx.width,
            );
        }
        OnenoteBlockKind::Quote { spans } => {
            let mut bar_style = Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = ctx.row_bg {
                bar_style = bar_style.bg(bg);
            }
            let base_style = default_rich_base_style(ctx.todo_completed, ctx.row_bg, ctx.theme);
            render_rich_text_lines(
                out,
                ctx.block_idx,
                ctx.sel_marker,
                ctx.sel_marker_style,
                "│ ",
                bar_style,
                Some(("│ ", bar_style)),
                ctx.badge_info,
                spans,
                base_style,
                ctx.row_bg,
                ctx.theme,
                ctx.width,
            );
        }
        OnenoteBlockKind::Table { headers, rows } => {
            let sel_w = UnicodeWidthStr::width(ctx.sel_marker);
            for line in render_unicode_table(
                headers,
                rows,
                ctx.selected,
                ctx.theme,
                ctx.width.saturating_sub(sel_w),
            ) {
                let mut prefixed = vec![Span::styled(ctx.sel_marker, ctx.sel_marker_style)];
                prefixed.extend(line.spans);
                out.push(RenderedLine::clickable(Line::from(prefixed), ctx.block_hit));
            }
        }
        OnenoteBlockKind::CodeBlock { lang, code } => {
            render_code_block(out, &ctx, lang.as_deref(), code);
        }
        OnenoteBlockKind::Image {
            resource_index,
            alt,
            width: img_w,
            height: img_h,
            ..
        } => {
            render_image_block(
                out,
                &ctx,
                *resource_index,
                alt.as_deref(),
                *img_w,
                *img_h,
                image_thumb,
            );
        }
        OnenoteBlockKind::Attachment {
            resource_index,
            name,
            mime_type,
            ..
        } => {
            render_attachment_block(out, &ctx, *resource_index, name, mime_type);
        }
        OnenoteBlockKind::Divider => {
            out.push(RenderedLine::clickable(
                Line::from(vec![
                    Span::styled(ctx.sel_marker, ctx.sel_marker_style),
                    Span::styled(
                        "─".repeat(ctx.width.saturating_sub(4).min(64)),
                        ctx.theme.muted_style(),
                    ),
                ]),
                ctx.block_hit,
            ));
        }
    }
}

fn default_rich_base_style(todo_completed: bool, row_bg: Option<Color>, theme: &Theme) -> Style {
    let mut base_style = if todo_completed {
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::DIM | Modifier::CROSSED_OUT)
    } else {
        Style::default().fg(theme.fg)
    };
    if let Some(bg) = row_bg {
        base_style = base_style.bg(bg);
    }
    base_style
}

#[allow(clippy::too_many_arguments)]
fn render_rich_text_lines(
    out: &mut Vec<RenderedLine>,
    block_idx: usize,
    sel_marker: &'static str,
    sel_marker_style: Style,
    lead_prefix: &str,
    lead_style: Style,
    cont_lead: Option<(&str, Style)>,
    badge_info: Option<(&'static str, Style, bool)>,
    spans: &[RichSpan],
    base_style: Style,
    row_bg: Option<Color>,
    theme: &Theme,
    width: usize,
) {
    let block_hit = HitTarget::OnenoteBlock(block_idx);
    let badge_w = badge_info
        .as_ref()
        .map(|(txt, _, _)| UnicodeWidthStr::width(*txt))
        .unwrap_or(0);
    let lead_w = UnicodeWidthStr::width(lead_prefix);

    let mut first_prefix = vec![Span::styled(sel_marker, sel_marker_style)];
    let mut first_inline_hits: SmallVec<[(u16, u16, HitTarget); 2]> = SmallVec::new();
    let mut col_off = UnicodeWidthStr::width(sel_marker) as u16;

    if !lead_prefix.is_empty() {
        first_prefix.push(Span::styled(lead_prefix.to_string(), lead_style));
        col_off = col_off.saturating_add(lead_w as u16);
    }
    if let Some((b_txt, mut b_st, is_todo)) = badge_info {
        if let Some(bg) = row_bg {
            b_st = b_st.bg(bg);
        }
        let bw = UnicodeWidthStr::width(b_txt) as u16;
        if is_todo {
            first_inline_hits.push((col_off, bw.max(2), HitTarget::OnenoteTodoToggle(block_idx)));
        }
        first_prefix.push(Span::styled(b_txt, b_st));
    }

    let mut cont_prefix = vec![Span::styled(sel_marker, sel_marker_style)];
    let mut pad_st = Style::default();
    if let Some(bg) = row_bg {
        pad_st = pad_st.bg(bg);
    }
    if let Some((c_txt, c_st)) = cont_lead {
        cont_prefix.push(Span::styled(c_txt.to_string(), c_st));
        if badge_w > 0 {
            cont_prefix.push(Span::styled(" ".repeat(badge_w), pad_st));
        }
    } else if lead_w + badge_w > 0 {
        cont_prefix.push(Span::styled(" ".repeat(lead_w + badge_w), pad_st));
    }

    let wrapped = wrap_rich_spans(
        spans,
        width,
        WrapPrefix {
            first: &first_prefix,
            cont: &cont_prefix,
        },
        base_style,
        theme,
    );

    for (line_idx, line) in wrapped.into_iter().enumerate() {
        let inline_hits = if line_idx == 0 {
            std::mem::take(&mut first_inline_hits)
        } else {
            SmallVec::new()
        };
        out.push(RenderedLine::with_inline(
            line,
            Some(block_hit),
            inline_hits,
        ));
    }
}
