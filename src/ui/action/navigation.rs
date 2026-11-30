//! Focus cycling, list/canvas scrolling, selection stepping, and notebook/section/page navigation.

use std::time::Instant;

use bitefoundry_tui_chrome::{LeaderState, WHICH_KEY_TIMEOUT};

use crate::ui::app::{AppState, Focus, NarrowPane, UiState};

use super::registry::{OnenoteActionScope, ONENOTE_ACTIONS};
use super::{dispatch, Action};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::SetFocus(f) => {
            ui.focus = f;
            sync_narrow_from_focus(ui);
            Ok(false)
        }
        Action::ToggleZoom => {
            if ui.zoomed_pane.is_some() {
                ui.zoomed_pane = None;
            } else {
                ui.focus = Focus::Canvas;
                ui.narrow_pane = NarrowPane::Canvas;
                ui.zoomed_pane = Some(Focus::Canvas);
            }
            Ok(false)
        }
        Action::Unzoom => {
            ui.zoomed_pane = None;
            Ok(false)
        }
        Action::BeginLeader(ch) => {
            let scope = OnenoteActionScope::from_focus(ui.focus());
            if ONENOTE_ACTIONS.is_leader(ch, scope) {
                ui.leader = Some(LeaderState::new(ch, Instant::now()));
            }
            Ok(false)
        }
        Action::CancelLeader => {
            ui.leader = None;
            Ok(false)
        }
        Action::LeaderChord(chord) => {
            if let Some(leader) = ui.leader.take() {
                if !leader.is_expired(Instant::now(), WHICH_KEY_TIMEOUT) {
                    let scope = OnenoteActionScope::from_focus(ui.focus());
                    if let Some(action_id) =
                        ONENOTE_ACTIONS.resolve_leader_chord(leader.leader, chord, scope)
                    {
                        return Ok(dispatch(action_id.to_action(), app, ui));
                    }
                }
            }
            Ok(false)
        }
        Action::GoNotebooks => {
            ui.zoomed_pane = None;
            ui.show_nav_rail = true;
            ui.focus = Focus::Nav;
            ui.narrow_pane = NarrowPane::Notebooks;
            Ok(false)
        }
        Action::GoPages => {
            ui.zoomed_pane = None;
            ui.focus = Focus::Pages;
            ui.narrow_pane = NarrowPane::Pages;
            Ok(false)
        }
        Action::GoReader => {
            ui.focus = Focus::Canvas;
            ui.narrow_pane = NarrowPane::Canvas;
            Ok(false)
        }
        Action::PreviewScrollDown => {
            ui.onenote_scroll = ui.onenote_scroll.saturating_add(3);
            ui.onenote_follow_selection = false;
            Ok(false)
        }
        Action::PreviewScrollUp => {
            ui.onenote_scroll = ui.onenote_scroll.saturating_sub(3);
            ui.onenote_follow_selection = false;
            Ok(false)
        }
        Action::PreviewScrollHalfPageDown => {
            let half = (ui.pane_canvas_rect.height as usize / 2).max(6);
            ui.onenote_scroll = ui.onenote_scroll.saturating_add(half);
            ui.onenote_follow_selection = false;
            Ok(false)
        }
        Action::PreviewScrollHalfPageUp => {
            let half = (ui.pane_canvas_rect.height as usize / 2).max(6);
            ui.onenote_scroll = ui.onenote_scroll.saturating_sub(half);
            ui.onenote_follow_selection = false;
            Ok(false)
        }
        Action::NextFocus => {
            ui.focus = match ui.focus {
                Focus::Nav => Focus::Pages,
                Focus::Pages => Focus::Canvas,
                Focus::Canvas | Focus::Overlay => {
                    if ui.show_nav_rail {
                        Focus::Nav
                    } else {
                        Focus::Pages
                    }
                }
            };
            sync_narrow_from_focus(ui);
            Ok(false)
        }
        Action::PrevFocus => {
            ui.focus = match ui.focus {
                Focus::Nav | Focus::Overlay => Focus::Canvas,
                Focus::Pages => {
                    if ui.show_nav_rail {
                        Focus::Nav
                    } else {
                        Focus::Canvas
                    }
                }
                Focus::Canvas => Focus::Pages,
            };
            sync_narrow_from_focus(ui);
            Ok(false)
        }
        Action::MoveUp | Action::CursorUp => {
            match ui.focus {
                Focus::Nav => move_notebook_selection(app, ui, -1),
                Focus::Pages => move_page_selection(app, ui, -1),
                Focus::Canvas => {
                    if ui.onenote_selected_block > 0 {
                        ui.onenote_selected_block -= 1;
                        ui.onenote_follow_selection = true;
                    } else {
                        ui.onenote_scroll = ui.onenote_scroll.saturating_sub(3);
                    }
                }
                Focus::Overlay => {}
            }
            Ok(false)
        }
        Action::MoveDown | Action::CursorDown => {
            match ui.focus {
                Focus::Nav => move_notebook_selection(app, ui, 1),
                Focus::Pages => move_page_selection(app, ui, 1),
                Focus::Canvas => {
                    let block_count = app
                        .active_page_detail()
                        .map(|d| d.blocks.len())
                        .unwrap_or(0);
                    if block_count > 0 && ui.onenote_selected_block + 1 < block_count {
                        ui.onenote_selected_block += 1;
                        ui.onenote_follow_selection = true;
                    } else {
                        ui.onenote_scroll = ui.onenote_scroll.saturating_add(3);
                    }
                }
                Focus::Overlay => {}
            }
            Ok(false)
        }
        Action::PageUp => {
            match ui.focus {
                Focus::Nav => move_notebook_selection(app, ui, -8),
                Focus::Pages => move_page_selection(app, ui, -8),
                Focus::Canvas | Focus::Overlay => {
                    ui.onenote_scroll = ui.onenote_scroll.saturating_sub(12);
                    ui.onenote_follow_selection = false;
                }
            }
            Ok(false)
        }
        Action::PageDown => {
            match ui.focus {
                Focus::Nav => move_notebook_selection(app, ui, 8),
                Focus::Pages => move_page_selection(app, ui, 8),
                Focus::Canvas | Focus::Overlay => {
                    ui.onenote_scroll = ui.onenote_scroll.saturating_add(12);
                    ui.onenote_follow_selection = false;
                }
            }
            Ok(false)
        }
        Action::ScrollTop => {
            match ui.focus {
                Focus::Nav => {
                    if let Some(first) = app.notebooks.first() {
                        let key = first.notebook_key.clone();
                        if app.active_notebook_key.as_deref() != Some(key.as_str()) {
                            app.select_notebook(key, ui);
                        }
                    }
                }
                Focus::Pages => {
                    if let Some(first) = app.pages.first() {
                        let key = first.page_key.clone();
                        if app.active_page_key.as_deref() != Some(key.as_str()) {
                            app.select_page(key, ui);
                        }
                    }
                }
                Focus::Canvas | Focus::Overlay => {
                    ui.onenote_scroll = 0;
                    ui.onenote_selected_block = 0;
                    ui.onenote_follow_selection = false;
                }
            }
            Ok(false)
        }
        Action::ScrollBottom => {
            match ui.focus {
                Focus::Nav => {
                    if let Some(last) = app.notebooks.last() {
                        let key = last.notebook_key.clone();
                        if app.active_notebook_key.as_deref() != Some(key.as_str()) {
                            app.select_notebook(key, ui);
                        }
                    }
                }
                Focus::Pages => {
                    if let Some(last) = app.pages.last() {
                        let key = last.page_key.clone();
                        if app.active_page_key.as_deref() != Some(key.as_str()) {
                            app.select_page(key, ui);
                        }
                    }
                }
                Focus::Canvas | Focus::Overlay => {
                    let block_count = app
                        .active_page_detail()
                        .map(|d| d.blocks.len())
                        .unwrap_or(0);
                    ui.onenote_selected_block = block_count.saturating_sub(1);
                    ui.onenote_follow_selection = true;
                }
            }
            Ok(false)
        }
        Action::Activate => {
            match ui.focus {
                Focus::Nav => {
                    ui.focus = Focus::Pages;
                    ui.narrow_pane = NarrowPane::Pages;
                }
                Focus::Pages => {
                    ui.focus = Focus::Canvas;
                    ui.narrow_pane = NarrowPane::Canvas;
                    if let Some(pk) = app.active_page_key.clone() {
                        app.request_page_detail(pk);
                    }
                    if app.active_page_detail().is_some() {
                        app.open_inline_editor(ui, None);
                    }
                }
                Focus::Canvas => {
                    // Activate on a todo block toggles it; on an image block opens image preview; otherwise edits inline
                    if let Some(detail) = app.active_page_detail() {
                        if let Some(blk) = detail.blocks.get(ui.onenote_selected_block) {
                            if blk.tag.as_ref().is_some_and(|t| t.is_todo()) {
                                let idx = ui.onenote_selected_block;
                                app.spawn_toggle_todo(idx, ui);
                                return Ok(false);
                            }
                            if let crate::models::OnenoteBlockKind::Image {
                                resource_index, ..
                            } = blk.kind
                            {
                                return Ok(dispatch(
                                    Action::OpenImagePreviewAt(resource_index),
                                    app,
                                    ui,
                                ));
                            }
                            if let crate::models::OnenoteBlockKind::Attachment {
                                resource_index,
                                ref name,
                                ref mime_type,
                                ..
                            } = blk.kind
                            {
                                if crate::ui::app::is_markup_resource_meta(
                                    Some(mime_type),
                                    Some(name),
                                ) {
                                    return Ok(dispatch(
                                        Action::OpenHtmlResource(resource_index),
                                        app,
                                        ui,
                                    ));
                                }
                                app.spawn_download_resource(resource_index, ui);
                                return Ok(false);
                            }
                        }
                    }
                    app.open_inline_editor(ui, Some(ui.onenote_selected_block));
                    return Ok(false);
                }
                Focus::Overlay => {}
            }
            Ok(false)
        }
        Action::SelectNotebook(key) => {
            app.select_notebook(key, ui);
            Ok(false)
        }
        Action::SelectSection(key) => {
            app.select_section(key, ui);
            Ok(false)
        }
        Action::SelectPage(key) => {
            ui.page_list_scroll = None;
            app.select_page(key, ui);
            Ok(false)
        }
        Action::OnenoteNextSection => {
            let secs: Vec<String> = app
                .sections_for_active_notebook()
                .into_iter()
                .map(|s| s.section_key.clone())
                .collect();
            if secs.len() > 1 {
                let cur = app
                    .active_section_key
                    .as_deref()
                    .and_then(|k| secs.iter().position(|s| s == k))
                    .unwrap_or(0);
                let next = (cur + 1) % secs.len();
                app.select_section(secs[next].clone(), ui);
            }
            Ok(false)
        }
        Action::OnenotePrevSection => {
            let secs: Vec<String> = app
                .sections_for_active_notebook()
                .into_iter()
                .map(|s| s.section_key.clone())
                .collect();
            if secs.len() > 1 {
                let cur = app
                    .active_section_key
                    .as_deref()
                    .and_then(|k| secs.iter().position(|s| s == k))
                    .unwrap_or(0);
                let prev = (cur + secs.len() - 1) % secs.len();
                app.select_section(secs[prev].clone(), ui);
            }
            Ok(false)
        }
        other => Err(other),
    }
}

pub(super) fn sync_narrow_from_focus(ui: &mut UiState) {
    match ui.focus {
        Focus::Nav => ui.narrow_pane = NarrowPane::Notebooks,
        Focus::Pages => ui.narrow_pane = NarrowPane::Pages,
        Focus::Canvas => ui.narrow_pane = NarrowPane::Canvas,
        Focus::Overlay => {}
    }
}

pub(super) fn move_notebook_selection(app: &mut AppState, ui: &mut UiState, delta: i32) {
    if app.notebooks.is_empty() {
        return;
    }
    let cur = app
        .active_notebook_key
        .as_deref()
        .and_then(|k| app.notebooks.iter().position(|n| n.notebook_key == k))
        .unwrap_or(0);
    let step = delta.unsigned_abs() as usize;
    let next = if delta < 0 {
        cur.saturating_sub(step)
    } else {
        cur.saturating_add(step).min(app.notebooks.len() - 1)
    };
    if let Some(nb) = app.notebooks.get(next) {
        let key = nb.notebook_key.clone();
        if app.active_notebook_key.as_deref() != Some(key.as_str()) {
            app.select_notebook(key, ui);
        }
    }
}

/// Wheel over the section ribbon: steps the active section (clamped at both
/// ends), which also scrolls the ribbon so the new tab is shown.
pub(super) fn move_section_selection(app: &mut AppState, ui: &mut UiState, delta: i32) {
    let secs: Vec<String> = app
        .sections_for_active_notebook()
        .into_iter()
        .map(|s| s.section_key.clone())
        .collect();
    if secs.is_empty() {
        return;
    }
    let cur = app
        .active_section_key
        .as_deref()
        .and_then(|k| secs.iter().position(|s| s == k))
        .unwrap_or(0);
    let step = delta.unsigned_abs() as usize;
    let next = if delta < 0 {
        cur.saturating_sub(step)
    } else {
        cur.saturating_add(step).min(secs.len() - 1)
    };
    if app.active_section_key.as_deref() != Some(secs[next].as_str()) {
        app.select_section(secs[next].clone(), ui);
    }
}

pub(super) fn move_page_selection(app: &mut AppState, ui: &mut UiState, delta: i32) {
    if app.pages.is_empty() {
        return;
    }
    let cur = app
        .active_page_key
        .as_deref()
        .and_then(|k| app.pages.iter().position(|p| p.page_key == k))
        .unwrap_or(0);
    let step = delta.unsigned_abs() as usize;
    let next = if delta < 0 {
        cur.saturating_sub(step)
    } else {
        cur.saturating_add(step).min(app.pages.len() - 1)
    };
    if let Some(p) = app.pages.get(next) {
        let key = p.page_key.clone();
        ui.page_list_scroll = None;
        if app.active_page_key.as_deref() != Some(key.as_str()) {
            app.select_page(key, ui);
        }
    }
}
