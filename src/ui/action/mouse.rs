//! Mouse click, right-click context menu, and scroll wheel dispatching.

use crate::ui::{
    app::{AppState, Focus, UiState},
    hitmap::{ButtonId, HitTarget},
    overlays::{context_menu::ContextTarget, Overlay, OverlayKind, OverlayOutcome},
};

use super::{
    dispatch, dispatch_inner,
    navigation::{
        move_notebook_selection, move_page_selection, move_section_selection,
        sync_narrow_from_focus,
    },
    Action,
};

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::MouseRightClick { col, row } => {
            if !ui.overlays.is_empty() {
                return Ok(false);
            }
            let target = match ui.hitmap.hit_under_overlay(row, col) {
                Some(HitTarget::OnenotePageItem(idx)) => {
                    ui.focus = Focus::Pages;
                    sync_narrow_from_focus(ui);
                    if let Some(p) = app.pages.get(idx) {
                        let key = p.page_key.clone();
                        if app.active_page_key.as_deref() != Some(key.as_str()) {
                            app.select_page(key, ui);
                        }
                    }
                    ContextTarget::PageItem
                }
                Some(HitTarget::PanePages) => {
                    ui.focus = Focus::Pages;
                    sync_narrow_from_focus(ui);
                    ContextTarget::PageItem
                }
                Some(HitTarget::OnenoteBlock(idx) | HitTarget::OnenoteTodoToggle(idx)) => {
                    ui.focus = Focus::Canvas;
                    sync_narrow_from_focus(ui);
                    ui.onenote_selected_block = idx;
                    ContextTarget::CanvasBlock
                }
                Some(HitTarget::OnenoteResource(_) | HitTarget::PaneCanvas) => {
                    ui.focus = Focus::Canvas;
                    sync_narrow_from_focus(ui);
                    ContextTarget::CanvasBlock
                }
                Some(HitTarget::NavRow(idx)) => {
                    ui.focus = Focus::Nav;
                    sync_narrow_from_focus(ui);
                    if let Some(nb) = app.notebooks.get(idx) {
                        let key = nb.notebook_key.clone();
                        if app.active_notebook_key.as_deref() != Some(key.as_str()) {
                            app.select_notebook(key, ui);
                        }
                    }
                    ContextTarget::Global
                }
                Some(HitTarget::PaneNav) => {
                    ui.focus = Focus::Nav;
                    sync_narrow_from_focus(ui);
                    ContextTarget::Global
                }
                Some(HitTarget::OnenoteSectionTab(idx)) => {
                    let secs: Vec<String> = app
                        .sections_for_active_notebook()
                        .into_iter()
                        .map(|s| s.section_key.clone())
                        .collect();
                    if let Some(sk) = secs.get(idx) {
                        if app.active_section_key.as_deref() != Some(sk.as_str()) {
                            app.select_section(sk.clone(), ui);
                        }
                    }
                    ContextTarget::Global
                }
                _ => match ui.focus {
                    Focus::Pages => ContextTarget::PageItem,
                    Focus::Canvas => ContextTarget::CanvasBlock,
                    _ => ContextTarget::Global,
                },
            };
            let menu = app.build_context_menu(target, (col, row));
            ui.overlays.push(Overlay::context_menu(menu));
            Ok(false)
        }
        Action::MouseClick { target, col, row } => {
            Ok(handle_mouse_click(target, col, row, app, ui))
        }
        Action::MouseScroll { delta, column, row } => {
            if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last_mut() {
                let _ = preview.handle(&Action::MouseScroll { delta, column, row });
                return Ok(false);
            }
            if matches!(
                ui.overlays.last(),
                Some(Overlay::HtmlPreview(_) | Overlay::OnenoteForm(_) | Overlay::Help(_))
            ) {
                if let Some(mut top) = ui.overlays.pop() {
                    let _ = top.handle(&Action::MouseScroll { delta, column, row }, app, ui);
                    ui.overlays.push(top);
                }
                return Ok(false);
            }
            if !ui.overlays.is_empty() {
                let act = if delta < 0 {
                    Action::MoveUp
                } else {
                    Action::MoveDown
                };
                return Ok(dispatch(act, app, ui));
            }
            match ui.hitmap.hit(row, column) {
                Some(HitTarget::NavRow(_) | HitTarget::PaneNav) => {
                    move_notebook_selection(app, ui, if delta < 0 { -1 } else { 1 });
                }
                Some(HitTarget::OnenotePageItem(_) | HitTarget::PanePages) => {
                    move_page_selection(app, ui, if delta < 0 { -1 } else { 1 });
                }
                Some(HitTarget::OnenoteSectionTab(_)) => {
                    move_section_selection(app, ui, if delta < 0 { -1 } else { 1 });
                }
                _ => {
                    if delta < 0 {
                        ui.onenote_scroll = ui
                            .onenote_scroll
                            .saturating_sub(delta.unsigned_abs() as usize);
                    } else {
                        ui.onenote_scroll = ui.onenote_scroll.saturating_add(delta as usize);
                    }
                    ui.onenote_follow_selection = false;
                }
            }
            Ok(false)
        }
        other => Err(other),
    }
}

fn handle_mouse_click(
    target: HitTarget,
    col: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    match target {
        HitTarget::OverlayBackdrop => dispatch(Action::CloseOverlay, app, ui),
        HitTarget::OverlayBody => {
            if matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))) {
                let outcome = if let Some(Overlay::HtmlPreview(mut preview)) = ui.overlays.pop() {
                    let res = preview.handle_click(col, row, ui);
                    match &res {
                        OverlayOutcome::Close | OverlayOutcome::CloseAndDispatch(_) => {}
                        _ => ui.overlays.push(Overlay::HtmlPreview(preview)),
                    }
                    res
                } else {
                    OverlayOutcome::Handled
                };
                match outcome {
                    OverlayOutcome::Dispatch(next) | OverlayOutcome::CloseAndDispatch(next) => {
                        return dispatch_inner(next, app, ui);
                    }
                    _ => {}
                }
            }
            false
        }
        HitTarget::OverlayItem { index } => {
            let is_form = matches!(ui.overlays.last(), Some(Overlay::OnenoteForm(_)));
            if let Some(top) = ui.overlays.last_mut() {
                top.select(index);
            }
            if is_form {
                // Clicking a text input field in OnenoteForm only focuses that field;
                // never submit, jump focus away, or insert '\n'.
                false
            } else {
                dispatch(Action::Activate, app, ui)
            }
        }
        HitTarget::PaneNav => {
            ui.overlays.clear();
            ui.focus = Focus::Nav;
            sync_narrow_from_focus(ui);
            false
        }
        HitTarget::PanePages => {
            ui.overlays.clear();
            ui.focus = Focus::Pages;
            sync_narrow_from_focus(ui);
            false
        }
        HitTarget::PaneCanvas => {
            ui.overlays.clear();
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            if app.active_page_detail().is_some() {
                app.open_inline_editor(ui, None);
            }
            false
        }
        HitTarget::InlineEditorBody => {
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            if let Some(ref mut ed) = ui.inline_editor {
                ed.handle_click(col, row);
            }
            false
        }
        HitTarget::NavRow(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Nav;
            sync_narrow_from_focus(ui);
            if let Some(nb) = app.notebooks.get(idx) {
                let key = nb.notebook_key.clone();
                app.select_notebook(key, ui);
            }
            false
        }
        HitTarget::OnenoteSectionTab(idx) => {
            ui.overlays.clear();
            let secs: Vec<String> = app
                .sections_for_active_notebook()
                .into_iter()
                .map(|s| s.section_key.clone())
                .collect();
            if let Some(sk) = secs.get(idx) {
                app.select_section(sk.clone(), ui);
            }
            false
        }
        HitTarget::OnenotePageItem(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Pages;
            sync_narrow_from_focus(ui);
            if let Some(p) = app.pages.get(idx) {
                let key = p.page_key.clone();
                app.select_page(key, ui);
            }
            false
        }
        HitTarget::OnenoteBlock(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            ui.onenote_selected_block = idx;
            app.open_inline_editor(ui, Some(idx));
            false
        }
        HitTarget::OnenoteTodoToggle(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            ui.onenote_selected_block = idx;
            app.spawn_toggle_todo(idx, ui);
            false
        }
        HitTarget::OnenoteResource(res_idx) => {
            ui.overlays.clear();
            let res_meta = app
                .active_page_detail()
                .and_then(|d| d.resources.get(res_idx))
                .map(|r| (r.is_image, r.mime_type.clone(), r.file_name.clone()));
            match res_meta {
                Some((_, mime, name))
                    if crate::ui::app::is_markup_resource_meta(Some(&mime), name.as_deref()) =>
                {
                    dispatch(Action::OpenHtmlResource(res_idx), app, ui)
                }
                Some((true, _, _)) => dispatch(Action::OpenImagePreviewAt(res_idx), app, ui),
                _ => {
                    app.spawn_download_resource(res_idx, ui);
                    false
                }
            }
        }
        HitTarget::Button(btn) => {
            if !matches!(
                btn,
                ButtonId::ConfirmOk
                    | ButtonId::ConfirmCancel
                    | ButtonId::FormSubmit
                    | ButtonId::FormCancel
                    | ButtonId::HtmlToggleRaw
                    | ButtonId::HtmlServeBrowser
            ) {
                ui.overlays.clear();
            }
            match btn {
                ButtonId::ConfirmOk => dispatch(Action::Activate, app, ui),
                ButtonId::ConfirmCancel => {
                    if matches!(ui.overlays.last(), Some(Overlay::HtmlPreview(_))) {
                        // `[✕ Esc]` closes HtmlPreview immediately even while editing an `<input>`.
                        ui.overlays.pop();
                        false
                    } else {
                        dispatch(Action::CloseOverlay, app, ui)
                    }
                }
                ButtonId::FormSubmit => {
                    if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
                        form.focus_submit_button();
                    }
                    dispatch(Action::OverlaySubmit, app, ui)
                }
                ButtonId::FormCancel => {
                    if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
                        form.focus_cancel_button();
                    }
                    dispatch(Action::CloseOverlay, app, ui)
                }
                ButtonId::InlineToggleMode => {
                    if let Some(ref mut ed) = ui.inline_editor {
                        ed.toggle_mode();
                    }
                    false
                }
                ButtonId::InlineSave => {
                    app.flush_inline_editor(ui, false);
                    false
                }
                ButtonId::InlineDone => {
                    app.flush_inline_editor(ui, true);
                    false
                }
                ButtonId::HtmlPreview => dispatch(Action::OpenHtmlPreview, app, ui),
                ButtonId::HtmlToggleRaw => {
                    if let Some(Overlay::HtmlPreview(ref mut preview)) = ui.overlays.last_mut() {
                        preview.toggle_raw_mode();
                    }
                    false
                }
                ButtonId::HtmlServeBrowser => {
                    dispatch_inner(Action::ServeHtmlPreviewInBrowser, app, ui)
                }
                ButtonId::Search => dispatch(Action::OpenSearch, app, ui),
                ButtonId::CommandPalette => {
                    dispatch(Action::OpenOverlay(OverlayKind::CommandPalette), app, ui)
                }
                ButtonId::DensityToggle => dispatch(Action::ToggleDensity, app, ui),
                ButtonId::Help => dispatch(Action::OpenOverlay(OverlayKind::Help), app, ui),
                ButtonId::Settings => dispatch(Action::OpenOverlay(OverlayKind::Settings), app, ui),
                ButtonId::Refresh => dispatch(Action::RefreshAll, app, ui),
                ButtonId::OnenoteNewNotebook => {
                    dispatch(Action::OpenOnenoteCreateNotebook, app, ui)
                }
                ButtonId::OnenoteNewSection => dispatch(Action::OpenOnenoteCreateSection, app, ui),
                ButtonId::OnenoteNewPage => {
                    dispatch(Action::OpenOnenoteCreatePage { level: 0 }, app, ui)
                }
                ButtonId::OnenoteAppend => dispatch(Action::OpenOnenoteAppend, app, ui),
                ButtonId::OnenoteEditBlock => dispatch(Action::OpenOnenoteEditBlock, app, ui),
                ButtonId::OnenoteToggleTodo => dispatch(Action::OnenoteToggleTodo(None), app, ui),
                ButtonId::OnenoteDeletePage => dispatch(Action::ConfirmDeleteOnenotePage, app, ui),
                ButtonId::OnenoteOpenWeb => dispatch(Action::OnenoteOpenWeb, app, ui),
                ButtonId::OnenoteLinks => dispatch(Action::OpenLinkExtractor, app, ui),
                ButtonId::OnenoteToggleHrefs => dispatch(Action::ToggleShowLinkUrls, app, ui),
                ButtonId::Attachments => {
                    dispatch(Action::OpenOverlay(OverlayKind::Attachments), app, ui)
                }
                ButtonId::ImagePreview => dispatch(Action::OpenImagePreview, app, ui),
                ButtonId::NarrowNotebooks => dispatch(Action::SetFocus(Focus::Nav), app, ui),
                ButtonId::NarrowPages => dispatch(Action::SetFocus(Focus::Pages), app, ui),
                ButtonId::NarrowCanvas => dispatch(Action::SetFocus(Focus::Canvas), app, ui),
            }
        }
    }
}
