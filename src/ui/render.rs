//! Top-level 3-tier responsive OneNote layout, frame rendering pipeline, narrow bar, and status bar.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use super::{
    action::{leader_title, OnenoteActionScope, ONENOTE_ACTIONS},
    app::{AppState, Focus, NarrowPane, UiState},
    hitmap::{ButtonId, DividerId, HitMap, HitTarget},
    nav_pane, onenote_view, theme,
    toast::ToastKind,
};

pub fn draw(frame: &mut Frame, app: &mut AppState, ui: &mut UiState) -> Option<(u16, u16)> {
    let area = frame.area();
    ui.term_width = area.width;
    ui.term_height = area.height;
    ui.pending_pixel_graphics.clear();
    ui.link_hits.clear();
    ui.pane_nav_rect = Rect::default();
    ui.pane_pages_rect = Rect::default();
    ui.pane_canvas_rect = Rect::default();
    ui.modal_body_rect = Rect::default();

    let mut hitmap = HitMap::new();
    let theme = ui.theme.clone();

    // Base canvas clear
    frame.render_widget(
        Block::default()
            .borders(Borders::NONE)
            .style(Style::default().bg(theme.bg_canvas).fg(theme.fg_primary)),
        area,
    );

    if area.width < 12 || area.height < 4 {
        let status = Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1);
        draw_status_bar(frame, status, app, ui, &mut hitmap);
        ui.hitmap = hitmap;
        return None;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let body = rows[0];
    let status = rows[1];

    let mut cursor_pos = None;
    if ui.zoomed_pane.is_some() {
        cursor_pos = onenote_view::draw(frame, body, app, ui, &mut hitmap);
    } else if area.width < 80 {
        // Narrow mode: compact top switcher + active pane
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(2)])
            .split(body);
        draw_narrow_bar(frame, split[0], ui, &mut hitmap);
        match ui.narrow_pane {
            NarrowPane::Notebooks => {
                ui.pane_nav_rect = split[1];
                nav_pane::draw(frame, split[1], app, ui, &mut hitmap);
            }
            NarrowPane::Pages | NarrowPane::Canvas => {
                cursor_pos = onenote_view::draw(frame, split[1], app, ui, &mut hitmap);
            }
        }
    } else if ui.show_nav_rail {
        let default_nav_w = if area.width >= 120 { 26 } else { 22 };
        let max_nav_w = (area.width / 2).max(16);
        let nav_w = ui
            .nav_rail_width
            .unwrap_or(default_nav_w)
            .clamp(16, max_nav_w);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(nav_w),
                Constraint::Length(1),
                Constraint::Min(30),
            ])
            .split(body);
        ui.pane_nav_rect = cols[0];
        nav_pane::draw(frame, cols[0], app, ui, &mut hitmap);
        let div_hit =
            bitefoundry_tui_mouse::divider_hit_rect(cols[1].x, cols[1].y, cols[1].height, 1);
        let div_highlighted =
            ui.divider_drag.active_id() == Some(DividerId::NavRail) || ui.hover.is_hovered(div_hit);
        let sep_glyph = if ui.icons.is_ascii() { "|" } else { "│" };
        if div_highlighted || !theme.supports_tonal_surfaces() || ui.icons.is_ascii() {
            draw_vertical_divider(frame, cols[1], &theme, div_highlighted, sep_glyph);
        }
        cursor_pos = onenote_view::draw(frame, cols[2], app, ui, &mut hitmap);
        hitmap.add(div_hit, HitTarget::PaneDivider(DividerId::NavRail));
    } else {
        cursor_pos = onenote_view::draw(frame, body, app, ui, &mut hitmap);
    }

    draw_status_bar(frame, status, app, ui, &mut hitmap);

    // Docked `which-key` leader popup when awaiting follow-up chord (`g`, `y`).
    if ui.overlays.is_empty() {
        if let Some(leader) = ui.leader {
            let scope = OnenoteActionScope::from_focus(ui.focus());
            let title = leader_title(leader.leader);
            let popup_area = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
            let _ = bitefoundry_tui_chrome::render_which_key_for_leader(
                frame.buffer_mut(),
                popup_area,
                &ONENOTE_ACTIONS,
                leader.leader,
                scope,
                title,
                &ui.theme.styles,
            );
        }
    }

    // Active item drag-and-drop overlay: rendered above workspace panes and strictly below modals.
    if ui.overlays.is_empty() && ui.item_drag.is_active() {
        let accent_style = Style::default()
            .bg(theme.accent)
            .fg(theme.bg_canvas)
            .add_modifier(Modifier::BOLD);
        let ghost_style = Style::default()
            .bg(theme.bg_elevated)
            .fg(theme.fg_primary)
            .add_modifier(Modifier::BOLD);
        let invalid_style = Style::default()
            .bg(theme.error)
            .fg(theme.bg_canvas)
            .add_modifier(Modifier::BOLD);
        bitefoundry_tui_mouse::render_drag_drop_overlay(
            frame.buffer_mut(),
            &ui.item_drag,
            accent_style,
            ghost_style,
            invalid_style,
        );
    }

    // Render overlay stack (bottom to top).
    // Register a full-screen backdrop before each overlay so only the top-most modal
    // can receive mouse clicks (preventing click-through to lower modals or main UI).
    let mut overlays = std::mem::take(&mut ui.overlays);
    if !overlays.is_empty() {
        cursor_pos = None;
    }
    let last_idx = overlays.len().saturating_sub(1);
    for (idx, ov) in overlays.iter_mut().enumerate() {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let needs_scrim = !matches!(
            ov,
            super::overlays::Overlay::ContextMenu(_)
                | super::overlays::Overlay::ThemePicker(_)
                | super::overlays::Overlay::Confirm(_)
                | super::overlays::Overlay::FilePicker(_)
                | super::overlays::Overlay::PathInput(_)
                | super::overlays::Overlay::Attachments(_)
                | super::overlays::Overlay::Links(_)
                | super::overlays::Overlay::HtmlPreview(_)
        );
        if needs_scrim && idx == last_idx {
            bitefoundry_tui_chrome::apply_backdrop_scrim(
                frame.buffer_mut(),
                area,
                ui.theme.tokens(),
            );
        }
        ov.draw(frame, area, app, ui, &mut hitmap);
    }
    ui.overlays = overlays;

    // Last pass: snapshot the selected pane's rows (scroll-aware) and highlight the drag
    // selection. An overlay opened over a main-pane selection drops it.
    if !ui.overlays.is_empty() && ui.drag_selection.pane() != Some(ui.modal_body_rect) {
        ui.drag_selection.clear();
    }
    let sel_scroll = ui.drag_selection_scroll();
    ui.drag_selection
        .record_and_highlight(frame.buffer_mut(), sel_scroll, Style::default());

    ui.hitmap = hitmap;
    cursor_pos
}

fn draw_vertical_divider(
    frame: &mut Frame,
    area: Rect,
    theme: &theme::Theme,
    highlighted: bool,
    glyph: &'static str,
) {
    let color = if highlighted {
        theme.accent
    } else {
        theme.border
    };
    let lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled(glyph, Style::default().fg(color))))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_narrow_bar(frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
    let theme = &ui.theme;
    let bar_bg = theme.bar_surface_bg();
    let tonal = theme.supports_tonal_surfaces() && !ui.icons.is_ascii();
    let pills = if tonal {
        [
            (
                " 1 Notebooks ",
                NarrowPane::Notebooks,
                ButtonId::NarrowNotebooks,
            ),
            (" 2 Pages ", NarrowPane::Pages, ButtonId::NarrowPages),
            (" 3 Note ", NarrowPane::Canvas, ButtonId::NarrowCanvas),
        ]
    } else {
        [
            (
                " [1 Notebooks] ",
                NarrowPane::Notebooks,
                ButtonId::NarrowNotebooks,
            ),
            (" [2 Pages] ", NarrowPane::Pages, ButtonId::NarrowPages),
            (" [3 Note] ", NarrowPane::Canvas, ButtonId::NarrowCanvas),
        ]
    };
    let mut x = area.x;
    let mut spans = Vec::new();
    for (label, pane, btn) in pills {
        let active = ui.narrow_pane == pane;
        let style = if active {
            theme.selection().add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(bar_bg).fg(theme.fg_muted)
        };
        let w = (label.width() as u16).min(area.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        spans.push(Span::styled(label, style));
        hitmap.add_line(x, area.y, w, HitTarget::Button(btn));
        x = x.saturating_add(w);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(bar_bg)),
        area,
    );
}

fn draw_status_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &UiState,
    hitmap: &mut HitMap,
) {
    let theme = &ui.theme;
    let bg = theme.bar_surface_bg();
    let tonal = theme.supports_tonal_surfaces() && !ui.icons.is_ascii();

    let mut left_spans: Vec<Span<'static>> = Vec::new();
    let sep = if ui.icons.is_ascii() { " | " } else { " · " };
    let spinner_glyph = ui.icons.spinner_frame(ui.spinner_tick);
    if let Some(toast) = ui.toasts.current() {
        let fg = match toast.level {
            ToastKind::Info => theme.accent_soft,
            ToastKind::Success => theme.success,
            ToastKind::Warning => theme.warning,
            ToastKind::Error => theme.error,
        };
        left_spans.push(Span::styled(
            format!(" {} ", toast.message),
            Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
        ));
    } else if let Some(task) = ui.tasks.first_running() {
        left_spans.push(Span::styled(
            format!(" {spinner_glyph} {}... ", task.label),
            Style::default().bg(bg).fg(theme.accent_soft),
        ));
    } else {
        let spin = if app.syncing || ui.poll_retrying {
            format!("{spinner_glyph} ")
        } else {
            String::new()
        };
        let focus_tag = match ui.focus {
            Focus::Nav => "Notebooks",
            Focus::Pages => "Pages",
            Focus::Canvas => "Canvas",
            Focus::Overlay => "Modal",
        };
        let zoom_tag = if ui.zoomed_pane.is_some() {
            format!(" [{} ZOOM]", ui.icons.zoom)
        } else {
            String::new()
        };
        let user_tag = app
            .profile
            .as_ref()
            .map(|p| format!("{sep}{}", p.display_name))
            .unwrap_or_default();
        left_spans.push(Span::styled(
            format!(
                " OneNote{sep}{focus_tag}{zoom_tag}{user_tag}{sep}{spin}{} ",
                app.sync_summary
            ),
            Style::default().bg(bg).fg(theme.fg_secondary),
        ));
    }

    let density_label = match (ui.density, tonal) {
        (crate::config::DensityMode::Cozy, true) => " Cozy ",
        (crate::config::DensityMode::Compact, true) => " Cmpct ",
        (crate::config::DensityMode::Cozy, false) => " [Cozy]",
        (crate::config::DensityMode::Compact, false) => " [Cmpct]",
    };
    let wide = area.width >= 90;
    let mut right_buttons: Vec<(&str, ButtonId)> = Vec::with_capacity(8);
    if wide {
        if ui.zoomed_pane.is_some() {
            right_buttons.push((
                if tonal { " z Unzoom " } else { " [z] Unzoom" },
                ButtonId::ZoomToggle,
            ));
        }
        if !ui.hover.capture_enabled {
            right_buttons.push((
                if tonal {
                    " Mouse: OFF "
                } else {
                    " [Mouse: OFF]"
                },
                ButtonId::MouseCaptureToggle,
            ));
        }
    }
    if area.width >= 70 {
        right_buttons.push((
            if tonal { " r Sync " } else { " [r Sync]" },
            ButtonId::Refresh,
        ));
        if wide {
            right_buttons.push((density_label, ButtonId::DensityToggle));
        }
        right_buttons.push((
            if tonal { " / Search " } else { " [/ Search]" },
            ButtonId::Search,
        ));
    }
    if wide {
        right_buttons.push((
            if tonal { " Ctrl+P " } else { " [Ctrl+P]" },
            ButtonId::CommandPalette,
        ));
    }
    if tonal {
        right_buttons
            .extend_from_slice(&[(" , ", ButtonId::Settings), (" ? Help ", ButtonId::Help)]);
    } else {
        right_buttons
            .extend_from_slice(&[(" [,]", ButtonId::Settings), (" [? Help] ", ButtonId::Help)]);
    }
    let right_total: u16 = right_buttons.iter().map(|(l, _)| l.len() as u16).sum();
    let left_w = area.width.saturating_sub(right_total);

    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(Style::default().bg(bg)),
        Rect::new(area.x, area.y, left_w, 1),
    );

    let mut rx = area.x.saturating_add(left_w);
    let btn_style = if tonal {
        theme.surface_pill_label_style(false)
    } else {
        Style::default().bg(bg).fg(theme.fg_muted)
    };
    for (label, btn) in right_buttons {
        let w = (label.len() as u16).min(area.right().saturating_sub(rx));
        if w == 0 {
            break;
        }
        frame.render_widget(
            Paragraph::new(Span::styled(label, btn_style)).style(Style::default().bg(bg)),
            Rect::new(rx, area.y, w, 1),
        );
        hitmap.add_line(rx, area.y, w, HitTarget::Button(btn));
        rx = rx.saturating_add(w);
    }
}
