use bitefoundry_html::layout::{wrap_styled_spans, WrapPrefix};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    models::{OnenotePageSummary, OnenoteSection},
    ui::{
        app::{AppState, UiState},
        chrome::selection_offset,
        hitmap::{ButtonId, HitMap, HitTarget, ScrollbarId},
        nav_pane::{onenote_badge_color, ONENOTE_BRAND_BG, ONENOTE_PURPLE},
        theme::Theme,
    },
};

use super::rich::truncate_clean;

/// Renders Row 0: `[ ▌Section1 ] [ ▌Section2 ] ... [+Section S]`.
pub fn draw_section_ribbon(
    frame: &mut Frame,
    area: Rect,
    sections: &[&OnenoteSection],
    active_section_key: Option<&str>,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    if area.width == 0 {
        return;
    }

    let add_label = "[+Section S]";
    let add_w = UnicodeWidthStr::width(add_label) as u16;

    if sections.is_empty() {
        let hint = " No sections yet ";
        let hint_w = UnicodeWidthStr::width(hint) as u16;
        let mut spans = vec![Span::styled(hint, theme.muted_style())];
        if area.width > hint_w + add_w {
            spans.push(Span::styled(
                add_label,
                Style::default()
                    .fg(ONENOTE_PURPLE)
                    .add_modifier(Modifier::BOLD),
            ));
            hitmap.add_line(
                area.x + hint_w,
                area.y,
                add_w,
                HitTarget::Button(ButtonId::OnenoteNewSection),
            );
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    let active_idx = active_section_key
        .and_then(|k| sections.iter().position(|s| s.section_key == k))
        .unwrap_or(0);

    let labels: Vec<String> = sections.iter().map(|s| ribbon_tab_label(s)).collect();
    // Rendered tab: "[ " (2) + "▌" (1) + label (W) + " ]" (2) = W + 5; stride with " " = W + 6
    let strides: Vec<usize> = labels
        .iter()
        .map(|l| UnicodeWidthStr::width(l.as_str()) + 6)
        .collect();
    let (start_idx, end_idx) =
        ribbon_window(&strides, active_idx, area.width as usize, add_w as usize);
    let hidden_after = sections.len() - end_idx;

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    // Overflow cues: `‹` / `›` act as the nearest hidden tab, so a click or
    // wheel on them moves to it and scrolls the ribbon (kept distinct from real tabs for DnD).
    if start_idx > 0 {
        spans.push(Span::styled(
            format!("{RIBBON_CUE_LEFT} "),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(
            x,
            area.y,
            1,
            HitTarget::OnenoteSectionOverflow(start_idx - 1),
        );
        x = x.saturating_add(RIBBON_CUE_W);
    }

    for (idx, sec) in sections.iter().enumerate().take(end_idx).skip(start_idx) {
        let is_active = active_section_key == Some(sec.section_key.as_str());
        let short_name = labels[idx].clone();
        let tab_w = (strides[idx] - 1) as u16;
        if x.saturating_sub(area.x) + tab_w > area.width {
            break;
        }

        let badge_color = onenote_badge_color(sec.color.as_deref(), idx);
        if is_active {
            let active_bg = ONENOTE_BRAND_BG;
            spans.push(Span::styled(
                "[ ",
                Style::default()
                    .fg(Color::White)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                "▌",
                Style::default()
                    .fg(badge_color)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{short_name} ]"),
                Style::default()
                    .fg(Color::White)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled("[ ", theme.muted_style()));
            spans.push(Span::styled("▌", Style::default().fg(badge_color)));
            spans.push(Span::styled(short_name, Style::default().fg(theme.fg)));
            spans.push(Span::styled(" ]", theme.muted_style()));
        }
        spans.push(Span::raw(" "));
        hitmap.add_line(x, area.y, tab_w, HitTarget::OnenoteSectionTab(idx));
        x = x.saturating_add(tab_w + 1);
    }

    if hidden_after > 0 && x.saturating_sub(area.x) + RIBBON_CUE_W <= area.width {
        spans.push(Span::styled(
            format!("{RIBBON_CUE_RIGHT} "),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(x, area.y, 1, HitTarget::OnenoteSectionOverflow(end_idx));
        x = x.saturating_add(RIBBON_CUE_W);
    }

    if x.saturating_sub(area.x) + add_w <= area.width {
        spans.push(Span::styled(
            add_label,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(
            x,
            area.y,
            add_w,
            HitTarget::Button(ButtonId::OnenoteNewSection),
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

const RIBBON_CUE_LEFT: char = '‹';
const RIBBON_CUE_RIGHT: char = '›';
/// Columns an overflow cue takes: the glyph and a 1-col gap.
const RIBBON_CUE_W: u16 = 2;

/// Ribbon tab text: `Group / Section` for a section inside a section group,
/// each part shortened so one tab stays compact.
pub(super) fn ribbon_tab_label(sec: &OnenoteSection) -> String {
    let name = truncate_clean(&sec.display_name, 16);
    match sec.section_group_name() {
        Some(group) => format!("{} / {name}", truncate_clean(group, 10)),
        None => name,
    }
}

/// The `[start, end)` range of tabs (given their strides) the ribbon shows in
/// `width` columns next to the `add_w`-wide add button. All tabs when they
/// fit; otherwise room for both overflow cues is reserved and the window ends
/// at the active tab when it lies past the first screenful, then extends right.
pub(super) fn ribbon_window(
    strides: &[usize],
    active_idx: usize,
    width: usize,
    add_w: usize,
) -> (usize, usize) {
    let total: usize = strides.iter().sum();
    if total + add_w <= width || strides.is_empty() {
        return (0, strides.len());
    }
    let budget = width.saturating_sub(add_w + 2 * RIBBON_CUE_W as usize);
    let active_idx = active_idx.min(strides.len() - 1);
    let mut start = active_idx;
    let mut used = strides[active_idx];
    while start > 0 && used + strides[start - 1] <= budget {
        start -= 1;
        used += strides[start];
    }
    let mut end = active_idx + 1;
    while end < strides.len() && used + strides[end] <= budget {
        used += strides[end];
        end += 1;
    }
    (start, end)
}

/// Renders Row 1: Action Toolbar.
pub(super) fn draw_action_toolbar(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    let buttons: [(&str, ButtonId); 11] = [
        ("[+Pg n]", ButtonId::OnenoteNewPage),
        ("[Add a]", ButtonId::OnenoteAppend),
        ("[Edit e]", ButtonId::OnenoteEditBlock),
        ("[Todo x]", ButtonId::OnenoteToggleTodo),
        ("[Url u]", ButtonId::OnenoteLinks),
        ("[Href h]", ButtonId::OnenoteToggleHrefs),
        ("[Img v]", ButtonId::ImagePreview),
        ("[H: HTML]", ButtonId::HtmlPreview),
        ("[Att A]", ButtonId::Attachments),
        ("[Web o]", ButtonId::OnenoteOpenWeb),
        ("[Del D]", ButtonId::OnenoteDeletePage),
    ];

    let total_raw_w: u16 = buttons
        .iter()
        .map(|(lbl, _)| UnicodeWidthStr::width(*lbl) as u16)
        .sum();
    let gap: u16 = if total_raw_w + (buttons.len().saturating_sub(1) as u16) <= area.width {
        1
    } else {
        0
    };

    let mut spans = Vec::new();
    let mut x = area.x;
    let btn_style = Style::default()
        .fg(ONENOTE_PURPLE)
        .add_modifier(Modifier::BOLD);

    for (idx, &(label, btn_id)) in buttons.iter().enumerate() {
        let w = UnicodeWidthStr::width(label) as u16;
        if x.saturating_sub(area.x) + w > area.width {
            break;
        }
        let style = if btn_id == ButtonId::OnenoteDeletePage {
            Style::default().fg(theme.error)
        } else if btn_id == ButtonId::HtmlPreview {
            Style::default()
                .fg(theme.accent_soft)
                .add_modifier(Modifier::BOLD)
        } else {
            btn_style
        };
        spans.push(Span::styled(label, style));
        hitmap.add_line(x, area.y, w, HitTarget::Button(btn_id));
        x = x.saturating_add(w);
        if gap > 0 && idx + 1 < buttons.len() && x.saturating_sub(area.x) < area.width {
            spans.push(Span::raw(" "));
            x = x.saturating_add(gap);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Formats a page row label with authentic OneNote subpage indentation (`level 0`, `1`, `2+`).
pub fn format_page_row_label(page: &OnenotePageSummary) -> (&'static str, String) {
    format_page_row_label_with_ascii(page, false)
}

pub(super) fn format_page_row_label_with_ascii(
    page: &OnenotePageSummary,
    ascii: bool,
) -> (&'static str, String) {
    let title = if page.title.trim().is_empty() {
        "(Untitled page)".to_string()
    } else {
        page.title.trim().to_string()
    };
    if ascii {
        return match page.level {
            lvl if lvl <= 0 => {
                let prefix = if page.has_todo { "[ ] " } else { "* " };
                (prefix, title)
            }
            1 => {
                let prefix = if page.has_todo { "  +- [ ] " } else { "  +- " };
                (prefix, title)
            }
            _ => {
                let prefix = if page.has_todo {
                    "    +- [ ] "
                } else {
                    "    +- "
                };
                (prefix, title)
            }
        };
    }
    match page.level {
        lvl if lvl <= 0 => {
            let prefix = if page.has_todo { "☐ " } else { "• " };
            (prefix, title)
        }
        1 => {
            let prefix = if page.has_todo {
                "  └─ ☐ "
            } else {
                "  └─ "
            };
            (prefix, title)
        }
        _ => {
            let prefix = if page.has_todo {
                "    └─ ☐ "
            } else {
                "    └─ "
            };
            (prefix, title)
        }
    }
}

pub(super) fn draw_page_list_column(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &mut UiState,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    let title = format!(" Pages ({}) ", app.pages.len());
    let block = Block::default()
        .borders(Borders::RIGHT | Borders::TOP)
        .title(Line::from(Span::styled(
            crate::ui::chrome::truncate_width(&title, area.width.saturating_sub(1) as usize),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        )))
        .border_style(theme.border_style(false));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    hitmap.add(area, HitTarget::PanePages);
    ui.pane_pages_rect = inner;

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if app.pages.is_empty() {
        let msg = if app.loading_onenote_pages {
            "Loading pages..."
        } else {
            "No pages (press n)"
        };
        let wrapped = wrap_styled_spans(
            &[Span::styled(msg, theme.muted_style())],
            inner.width as usize,
            WrapPrefix::empty(),
        );
        frame.render_widget(Paragraph::new(wrapped), inner);
        return;
    }

    let active_idx = app
        .active_page_key
        .as_deref()
        .and_then(|k| app.pages.iter().position(|p| p.page_key == k))
        .unwrap_or(0);
    let height = inner.height as usize;
    let max_off = app.pages.len().saturating_sub(height);
    let offset = ui
        .page_list_scroll
        .map(|s| s.min(max_off))
        .unwrap_or_else(|| selection_offset(active_idx, height, app.pages.len()));
    let width = inner.width as usize;

    let ascii = ui.icons.is_ascii();
    let mut lines = Vec::with_capacity(height);
    for (idx, page) in app.pages.iter().enumerate().skip(offset).take(height) {
        let is_active = app.active_page_key.as_deref() == Some(page.page_key.as_str());
        let (prefix, clean_title) = format_page_row_label_with_ascii(page, ascii);
        let avail_w = width.saturating_sub(UnicodeWidthStr::width(prefix)).max(3);
        let body = truncate_clean(&clean_title, avail_w);
        let pad = width
            .saturating_sub(UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(body.as_str()));

        let row_style = if is_active {
            Style::default()
                .fg(Color::White)
                .bg(ONENOTE_BRAND_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        };
        let prefix_style = if is_active {
            row_style
        } else if page.has_todo {
            Style::default().fg(ONENOTE_PURPLE)
        } else {
            theme.muted_style()
        };

        lines.push(Line::from(vec![
            Span::styled(prefix, prefix_style),
            Span::styled(body, row_style),
            Span::styled(" ".repeat(pad), row_style),
        ]));
        hitmap.add_line(
            inner.x,
            inner.y + (lines.len() as u16 - 1),
            inner.width,
            HitTarget::OnenotePageItem(idx),
        );
    }

    frame.render_widget(Paragraph::new(lines), inner);

    if app.pages.len() > height && inner.width >= 4 {
        let track = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
        let geom =
            bitefoundry_tui_mouse::ScrollbarGeom::new(track, app.pages.len(), height, offset);
        if ui.scrollbar_drag.active_id() == Some(ScrollbarId::PageList)
            || ui.hover.is_hovered(track)
        {
            bitefoundry_tui_mouse::render_scrollbar(
                frame.buffer_mut(),
                geom,
                theme.muted_style(),
                Style::default().fg(theme.accent),
                bitefoundry_tui_mouse::ScrollbarStyle::BareHairline,
            );
        }
        hitmap.add(
            track,
            HitTarget::Scrollbar {
                id: ScrollbarId::PageList,
                geom,
            },
        );
    }
}

pub(super) fn draw_compact_page_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    theme: &Theme,
    ascii: bool,
    hitmap: &mut HitMap,
) {
    if app.pages.is_empty() {
        frame.render_widget(
            Paragraph::new(" No pages (n: new page)").style(theme.muted_style()),
            area,
        );
        return;
    }

    let total = app.pages.len();
    let idx = app
        .active_page_key
        .as_deref()
        .and_then(|k| app.pages.iter().position(|p| p.page_key == k))
        .unwrap_or(0);
    let prev_idx = (idx + total - 1) % total;
    let next_idx = (idx + 1) % total;

    let prev_btn = if ascii { "[< K]" } else { "[◀ K]" };
    let next_btn = if ascii { "[J >]" } else { "[J ▶]" };
    let prev_w = UnicodeWidthStr::width(prev_btn) as u16;
    let next_w = UnicodeWidthStr::width(next_btn) as u16;
    let mid_budget = area.width.saturating_sub(prev_w + next_w + 2).max(6) as usize;
    let page_title = app
        .pages
        .get(idx)
        .map(|p| p.title.as_str())
        .unwrap_or("(Untitled)");
    let mid_label = if ascii {
        format!(" [D] {}/{}: {} ", idx + 1, total, page_title)
    } else {
        format!(" 📄 {}/{}: {} ", idx + 1, total, page_title)
    };
    let mid_trunc = crate::ui::chrome::truncate_width(&mid_label, mid_budget);

    let spans = vec![
        Span::styled(
            prev_btn,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(mid_trunc.clone(), Style::default().fg(theme.fg)),
        Span::styled(
            next_btn,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    hitmap.add_line(area.x, area.y, prev_w, HitTarget::OnenotePageStep(prev_idx));
    let next_x = area.x + prev_w + UnicodeWidthStr::width(mid_trunc.as_str()) as u16;
    if next_x < area.x + area.width {
        hitmap.add_line(
            next_x,
            area.y,
            next_w.min(area.x + area.width - next_x),
            HitTarget::OnenotePageStep(next_idx),
        );
    }
}
