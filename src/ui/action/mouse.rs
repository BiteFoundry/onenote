//! Mouse click, right-click context menu, drag, hover, scrollbar, divider, and scroll wheel dispatching.

use bitefoundry_tui_mouse::{
    encode_osc52, encode_osc52_tmux, extract_selection_text, ScrollbarAction,
};
use ratatui::layout::Position;

use crate::ui::{
    app::{AppState, Focus, UiState},
    composer,
    hitmap::{ButtonId, DividerId, HitTarget, ScrollbarId},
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

fn apply_scrollbar_offset(id: ScrollbarId, offset: usize, ui: &mut UiState) {
    match id {
        ScrollbarId::Canvas => {
            if let Some(ref mut ed) = ui.inline_editor {
                ed.scroll_offset = offset;
                ed.follow_cursor = false;
            } else {
                ui.onenote_scroll = offset;
                ui.onenote_follow_selection = false;
            }
        }
        ScrollbarId::PageList => {
            ui.page_list_scroll = Some(offset);
        }
        ScrollbarId::ImagePreview => {
            if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last_mut() {
                preview.scroll_y = offset.min(u16::MAX as usize) as u16;
            }
        }
    }
}

fn current_scrollbar_offset(id: ScrollbarId, ui: &UiState) -> usize {
    match id {
        ScrollbarId::Canvas => {
            if let Some(ref ed) = ui.inline_editor {
                ed.scroll_offset
            } else {
                ui.onenote_scroll
            }
        }
        ScrollbarId::PageList => ui.page_list_scroll.unwrap_or(0),
        ScrollbarId::ImagePreview => {
            if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last() {
                preview.scroll_y as usize
            } else {
                0
            }
        }
    }
}

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::MouseMove { col, row } => {
            if !ui.hover.capture_enabled {
                return Ok(false);
            }
            ui.hover.set_coords(col, row);
            if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
                ui.theme_picker_hover = ui.theme_picker_layout.row_at(col, row);
            } else {
                ui.theme_picker_hover = None;
            }
            Ok(false)
        }
        Action::MouseDrag { col, row } => {
            if let Some(div_id) = ui.divider_drag.active_id() {
                match div_id {
                    DividerId::NavRail => {
                        let max_w = (ui.term_width / 2).max(16);
                        if let Some(new_w) = ui.divider_drag.update(col, 16, max_w) {
                            ui.nav_rail_width = Some(new_w);
                        }
                    }
                    DividerId::PageList => {
                        let max_w = ui.last_body_width.saturating_sub(30).max(16);
                        if let Some(new_w) = ui.divider_drag.update(col, 16, max_w) {
                            ui.page_list_width = Some(new_w);
                        }
                    }
                }
                return Ok(false);
            }
            if let (Some(sb_id), Some(new_offset)) =
                (ui.scrollbar_drag.active_id(), ui.scrollbar_drag.update(row))
            {
                apply_scrollbar_offset(sb_id, new_offset, ui);
                return Ok(false);
            }
            let _ = ui.drag_selection.on_drag(Position::new(col, row));
            Ok(false)
        }
        Action::MouseUp { col, row } => {
            if let Some(div_id) = ui.divider_drag.active_id() {
                if let Some(final_w) = ui.divider_drag.end() {
                    match div_id {
                        DividerId::NavRail => ui.nav_rail_width = Some(final_w),
                        DividerId::PageList => ui.page_list_width = Some(final_w),
                    }
                }
                return Ok(false);
            }
            if ui.scrollbar_drag.end().is_some() {
                return Ok(false);
            }
            if let Some((pane, anchor, cursor)) = ui.drag_selection.on_up(Position::new(col, row)) {
                if let Some(ref buf) = ui.last_frame_buf {
                    let text = extract_selection_text(buf, pane, anchor, cursor);
                    if !text.is_empty() {
                        let _ = composer::copy_to_clipboard(&text);
                        let seq = if std::env::var_os("TMUX").is_some() {
                            encode_osc52_tmux(&text)
                        } else {
                            encode_osc52(&text)
                        };
                        ui.pending_osc52 = Some(seq);
                        let chars = text.chars().count();
                        ui.success(format!("Copied selection ({chars} chars)"));
                    }
                }
                ui.last_frame_buf = None;
            }
            Ok(false)
        }
        Action::MouseMiddleClick { col, row } => {
            if ui.overlays.is_empty() {
                if let Some(url) = ui.link_hits.hit(col, row).map(str::to_string) {
                    return Ok(dispatch_inner(Action::OpenUrl(url), app, ui));
                }
            }
            Ok(false)
        }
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
        Action::MouseScrollHorizontal { delta, column, row } => {
            if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last_mut() {
                let _ = preview.handle(&Action::MouseScrollHorizontal { delta, column, row });
            }
            Ok(false)
        }
        Action::MouseZoom { delta, column, row } => {
            if let Some(Overlay::ImagePreview(preview)) = ui.overlays.last_mut() {
                let outcome = preview.handle(&Action::MouseZoom { delta, column, row });
                if let OverlayOutcome::Dispatch(next) = outcome {
                    return Ok(dispatch_inner(next, app, ui));
                }
            }
            Ok(false)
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
                    if let Some(ref mut ed) = ui.inline_editor {
                        ed.handle_scroll(delta);
                    } else {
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
            }
            Ok(false)
        }
        other => Err(other),
    }
}

fn handle_theme_picker_click(col: u16, row: u16, app: &mut AppState, ui: &mut UiState) -> bool {
    let layout = ui.theme_picker_layout.clone();
    if !layout.is_in_modal(col, row) {
        let fallback = match ui.overlays.pop() {
            Some(Overlay::ThemePicker(picker)) => picker
                .original_entry()
                .map(|entry| Box::new(entry.tokens.clone())),
            other => {
                if let Some(ov) = other {
                    ui.overlays.push(ov);
                }
                None
            }
        };
        ui.theme_picker_hover = None;
        ui.theme_picker_layout = bitefoundry_theme::ThemePickerLayout::default();
        return dispatch_inner(Action::RevertThemePreview(fallback), app, ui);
    }

    if layout.is_in_filter(col, row) {
        if let Some(Overlay::ThemePicker(picker)) = ui.overlays.last_mut() {
            picker.filter_active = true;
        }
        return false;
    }

    if let Some(idx) = layout.row_at(col, row) {
        let click_kind = ui.clicks.record(Position::new(col, row));
        enum ThemeClickOutcome {
            None,
            Preview(Box<bitefoundry_theme::ThemeTokens>),
            Confirm {
                id: String,
                label: String,
                tokens: Box<bitefoundry_theme::ThemeTokens>,
            },
        }
        let outcome = if let Some(Overlay::ThemePicker(picker)) = ui.overlays.last_mut() {
            if picker.selected == idx || click_kind.is_double() {
                let _ = picker.select_filtered(idx);
                if let Some(entry) = picker.confirm() {
                    ThemeClickOutcome::Confirm {
                        id: entry.id.clone(),
                        label: entry.label.clone(),
                        tokens: Box::new(entry.tokens.clone()),
                    }
                } else {
                    ThemeClickOutcome::None
                }
            } else if let Some(entry) = picker.select_filtered(idx) {
                ThemeClickOutcome::Preview(Box::new(entry.tokens.clone()))
            } else {
                ThemeClickOutcome::None
            }
        } else {
            ThemeClickOutcome::None
        };

        match outcome {
            ThemeClickOutcome::Preview(tokens) => {
                return dispatch_inner(Action::PreviewThemeTokens(tokens), app, ui);
            }
            ThemeClickOutcome::Confirm { id, label, tokens } => {
                ui.overlays.pop();
                return dispatch_inner(Action::ApplyTheme { id, label, tokens }, app, ui);
            }
            ThemeClickOutcome::None => {}
        }
    }
    false
}

fn handle_mouse_click(
    target: HitTarget,
    col: u16,
    row: u16,
    app: &mut AppState,
    ui: &mut UiState,
) -> bool {
    // Active ThemePicker handles all clicks inside/outside modal via ThemePickerLayout.
    if matches!(ui.overlays.last(), Some(Overlay::ThemePicker(_))) {
        return handle_theme_picker_click(col, row, app, ui);
    }

    match target {
        HitTarget::PaneDivider(id) => {
            ui.clicks.reset();
            let initial_w = match id {
                DividerId::NavRail => {
                    ui.nav_rail_width
                        .unwrap_or(if ui.term_width >= 120 { 26 } else { 22 })
                }
                DividerId::PageList => ui.page_list_width.unwrap_or_else(|| {
                    if ui.last_page_col_width > 0 {
                        ui.last_page_col_width
                    } else {
                        ((ui.last_body_width as usize * 30) / 100).clamp(26, 32) as u16
                    }
                }),
            };
            ui.divider_drag.start(id, col, initial_w);
            false
        }
        HitTarget::Scrollbar { id, geom } => {
            ui.clicks.reset();
            let cur = current_scrollbar_offset(id, ui);
            match geom.click_action(row) {
                ScrollbarAction::ThumbGrab { grab_offset } => {
                    ui.scrollbar_drag.start(id, geom, grab_offset);
                }
                ScrollbarAction::PageUp => {
                    apply_scrollbar_offset(id, cur.saturating_sub(geom.page_step()), ui);
                }
                ScrollbarAction::PageDown => {
                    apply_scrollbar_offset(
                        id,
                        cur.saturating_add(geom.page_step()).min(geom.max_scroll()),
                        ui,
                    );
                }
                ScrollbarAction::JumpTo(offset) => {
                    apply_scrollbar_offset(id, offset, ui);
                }
            }
            false
        }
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
            } else if ui.modal_body_rect.width > 0 && ui.modal_body_rect.height > 0 {
                ui.drag_selection
                    .on_down(ui.modal_body_rect, Position::new(col, row));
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
            ui.drag_selection
                .on_down(ui.pane_nav_rect, Position::new(col, row));
            false
        }
        HitTarget::PanePages => {
            ui.overlays.clear();
            ui.focus = Focus::Pages;
            sync_narrow_from_focus(ui);
            ui.drag_selection
                .on_down(ui.pane_pages_rect, Position::new(col, row));
            false
        }
        HitTarget::PaneCanvas => {
            ui.overlays.clear();
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            let click_kind = ui.clicks.record(Position::new(col, row));
            if click_kind.is_double() {
                if app.active_page_detail().is_some() {
                    app.open_inline_editor(ui, None);
                }
            } else {
                ui.drag_selection
                    .on_down(ui.pane_canvas_rect, Position::new(col, row));
            }
            false
        }
        HitTarget::InlineEditorBody => {
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            if let Some(ref mut ed) = ui.inline_editor {
                ed.handle_click(col, row);
                let editor_area = ed.last_editor_area;
                if editor_area.width > 0 && editor_area.height > 0 {
                    ui.drag_selection
                        .on_down(editor_area, Position::new(col, row));
                }
            }
            false
        }
        HitTarget::NavRow(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Nav;
            sync_narrow_from_focus(ui);
            let click_kind = ui.clicks.record(Position::new(col, row));
            if let Some(nb) = app.notebooks.get(idx) {
                let key = nb.notebook_key.clone();
                app.select_notebook(key, ui);
            }
            if click_kind.is_double() {
                ui.focus = Focus::Pages;
                sync_narrow_from_focus(ui);
            } else {
                ui.drag_selection
                    .on_down(ui.pane_nav_rect, Position::new(col, row));
            }
            false
        }
        HitTarget::OnenoteSectionTab(idx) => {
            ui.overlays.clear();
            let click_kind = ui.clicks.record(Position::new(col, row));
            let secs: Vec<String> = app
                .sections_for_active_notebook()
                .into_iter()
                .map(|s| s.section_key.clone())
                .collect();
            if let Some(sk) = secs.get(idx) {
                app.select_section(sk.clone(), ui);
            }
            if click_kind.is_double() {
                ui.focus = Focus::Pages;
                sync_narrow_from_focus(ui);
            }
            false
        }
        HitTarget::OnenotePageItem(idx) => {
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
                ui.focus = Focus::Canvas;
                sync_narrow_from_focus(ui);
                if app.active_page_detail().is_some() {
                    app.open_inline_editor(ui, None);
                }
            } else {
                ui.drag_selection
                    .on_down(ui.pane_pages_rect, Position::new(col, row));
            }
            false
        }
        HitTarget::OnenoteBlock(idx) => {
            ui.overlays.clear();
            ui.focus = Focus::Canvas;
            sync_narrow_from_focus(ui);
            ui.onenote_selected_block = idx;
            let click_kind = ui.clicks.record(Position::new(col, row));
            if click_kind.is_double() {
                app.open_inline_editor(ui, Some(idx));
            } else {
                ui.drag_selection
                    .on_down(ui.pane_canvas_rect, Position::new(col, row));
            }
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
                    | ButtonId::ImagePrev
                    | ButtonId::ImageNext
                    | ButtonId::ImageZoomOut
                    | ButtonId::ImageZoomIn
                    | ButtonId::ImageFit
                    | ButtonId::ImageProtocol
                    | ButtonId::MouseCaptureToggle
            ) {
                ui.overlays.clear();
            }
            match btn {
                ButtonId::ConfirmOk => dispatch(Action::Input('Y'), app, ui),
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
                ButtonId::ImagePrev => dispatch(Action::CursorLeft, app, ui),
                ButtonId::ImageNext => dispatch(Action::CursorRight, app, ui),
                ButtonId::ImageZoomOut => dispatch(Action::Input('-'), app, ui),
                ButtonId::ImageZoomIn => dispatch(Action::Input('+'), app, ui),
                ButtonId::ImageFit => dispatch(Action::Input('0'), app, ui),
                ButtonId::ImageProtocol => dispatch_inner(Action::CycleImageProtocol, app, ui),
                ButtonId::MouseCaptureToggle => dispatch(Action::ToggleMouseCapture, app, ui),
                ButtonId::ZoomToggle => dispatch(Action::ToggleZoom, app, ui),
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
