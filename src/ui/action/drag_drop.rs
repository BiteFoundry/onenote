//! Native page-list -> section-ribbon drag-and-drop helpers.

use bitefoundry_tui_mouse::{DragDropOutcome, DragStep, DropFeedback, DropPosition};
use ratatui::{
    crossterm::event::KeyModifiers,
    layout::{Position, Rect},
};

use crate::{
    models::{split_onenote_entity_key, OnenoteScope},
    ui::{
        app::{AppState, Focus, OnenoteDragPayload, OnenoteDropTarget, UiState},
        hitmap::HitTarget,
    },
};

use super::{navigation::sync_narrow_from_focus, Action};

/// Handles left-button press on a wide-list `HitTarget::OnenotePageItem(idx)`:
/// double-click opens inline editor, `Alt+Down` preserves text drag-selection,
/// and plain / `Ctrl+Down` arms a pending page drag (`copy_only` when `Ctrl` is held).
pub(super) fn handle_page_item_click(
    idx: usize,
    col: u16,
    row: u16,
    modifiers: KeyModifiers,
    app: &mut AppState,
    ui: &mut UiState,
) {
    ui.overlays.clear();
    ui.focus = Focus::Pages;
    sync_narrow_from_focus(ui);
    ui.page_list_scroll = None;
    let click_kind = ui.clicks.record(Position::new(col, row));
    if let Some(p) = app.pages.get(idx) {
        let key = p.page_key.clone();
        app.select_page(key, ui);
    }
    if click_kind.is_double() {
        ui.item_drag.cancel();
        ui.focus = Focus::Canvas;
        sync_narrow_from_focus(ui);
        if app.active_page_detail().is_some() {
            app.open_inline_editor(ui, None);
        }
    } else if modifiers.contains(KeyModifiers::ALT) {
        ui.item_drag.cancel();
        ui.drag_selection
            .on_down(ui.pane_pages_rect, Position::new(col, row));
    } else {
        arm_page_item_drag(
            idx,
            col,
            row,
            modifiers.contains(KeyModifiers::CONTROL),
            app,
            ui,
        );
    }
}

/// Arms a pending drag gesture for a wide-list page row.
pub(super) fn arm_page_item_drag(
    idx: usize,
    col: u16,
    row: u16,
    copy_only: bool,
    app: &AppState,
    ui: &mut UiState,
) {
    let Some(page) = app.pages.get(idx) else {
        ui.item_drag.cancel();
        return;
    };
    let title = if page.title.trim().is_empty() {
        "(Untitled page)".to_string()
    } else {
        page.title.trim().to_string()
    };
    let source_section_key = if !page.section_id.trim().is_empty() {
        page.scope.make_entity_key(&page.section_id)
    } else {
        app.active_section_key.clone().unwrap_or_default()
    };
    let payload = OnenoteDragPayload {
        page_key: page.page_key.clone(),
        page_id: page.id.clone(),
        title: title.clone(),
        source_section_key,
        copy_only,
    };
    ui.item_drag
        .begin_pending(payload, title, Position::new(col, row));
}

/// Evaluates drop feedback for the hovered screen coordinate while a page drag is active.
///
/// Only real `HitTarget::OnenoteSectionTab` tabs are eligible drop targets; ribbon overflow cues
/// (`OnenoteSectionOverflow`) and all other regions return `None`.
pub(super) fn resolve_page_drop_feedback(
    app: &AppState,
    ui: &UiState,
    col: u16,
    row: u16,
) -> Option<DropFeedback<OnenoteDropTarget>> {
    let payload = ui.item_drag.active_payload()?;
    let Some(HitTarget::OnenoteSectionTab(sec_idx)) = ui.hitmap.hit(row, col) else {
        return None;
    };
    let sections = app.sections_for_active_notebook();
    let sec = sections.get(sec_idx)?;
    let target_rect = ui
        .hitmap
        .region_of(HitTarget::OnenoteSectionTab(sec_idx))
        .unwrap_or_else(|| Rect::new(col, row, 1, 1));
    let target = OnenoteDropTarget {
        section_key: sec.section_key.clone(),
        section_id: sec.id.clone(),
        section_name: sec.display_name.clone(),
    };

    if sec.section_key == payload.source_section_key {
        return Some(DropFeedback::invalid(
            DropPosition::Into(target),
            target_rect,
            "Already in section",
        ));
    }

    let (src_scope, _) = split_onenote_entity_key(&payload.page_key);
    if matches!(sec.scope, OnenoteScope::Site { .. })
        || matches!(src_scope, OnenoteScope::Site { .. })
    {
        return Some(DropFeedback::invalid(
            DropPosition::Into(target),
            target_rect,
            "Site scope copy unsupported by Graph",
        ));
    }

    let label = if payload.copy_only {
        format!("Copy → {}", target.section_name)
    } else {
        target.section_name.clone()
    };
    Some(DropFeedback::valid(
        DropPosition::Into(target),
        target_rect,
        label,
    ))
}

/// Advances an engaged item drag on `MouseDrag` and updates drop feedback.
pub(super) fn handle_item_drag_move(col: u16, row: u16, app: &AppState, ui: &mut UiState) {
    let pos = Position::new(col, row);
    match ui.item_drag.on_drag(pos) {
        DragStep::Activated | DragStep::Moved => {
            let feedback = resolve_page_drop_feedback(app, ui, col, row);
            ui.item_drag.set_feedback(feedback);
        }
        DragStep::StillPending | DragStep::NotEngaged => {}
    }
}

/// Completes an engaged item drag on `MouseUp`, returning the drop action when valid.
pub(super) fn handle_item_drag_up(
    col: u16,
    row: u16,
    app: &AppState,
    ui: &mut UiState,
) -> Option<Action> {
    if ui.item_drag.is_active() {
        let feedback = resolve_page_drop_feedback(app, ui, col, row);
        ui.item_drag.set_feedback(feedback);
    }
    match ui.item_drag.on_up(Position::new(col, row)) {
        DragDropOutcome::Dropped {
            payload,
            target: DropPosition::Into(dest),
        } => Some(Action::CopyOrMovePageToSection {
            page_key: payload.page_key,
            dest_section_key: dest.section_key,
            copy_only: payload.copy_only,
        }),
        DragDropOutcome::Dropped { .. }
        | DragDropOutcome::ClickedWithoutDrag(_)
        | DragDropOutcome::Cancelled
        | DragDropOutcome::Ignored => None,
    }
}
