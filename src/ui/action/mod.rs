//! Central TUI `Action` enum and state dispatcher (`action::dispatch`).

mod drag_drop;
mod mouse;
mod mutations;
mod navigation;
mod overlays;
pub mod registry;
mod workspace;

#[cfg(test)]
mod tests;

pub use registry::{leader_title, OnenoteActionId, OnenoteActionScope, ONENOTE_ACTIONS};

use std::path::PathBuf;

use ratatui::crossterm::event::KeyModifiers;

use crate::{
    models::InlineImageUpload,
    sync::SyncCommand,
    ui::{
        app::{AppState, Focus, UiState},
        hitmap::{ButtonId, HitTarget},
        overlays::{Overlay, OverlayKind, OverlayOutcome},
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Noop,
    Quit,
    QuitConfirm,
    RefreshAll,
    SetFocus(Focus),
    NextFocus,
    PrevFocus,
    ToggleZoom,
    Unzoom,
    PreviewScrollDown,
    PreviewScrollUp,
    PreviewScrollHalfPageDown,
    PreviewScrollHalfPageUp,
    BeginLeader(char),
    LeaderChord(char),
    CancelLeader,
    GoNotebooks,
    GoPages,
    GoReader,
    MoveUp,
    MoveDown,
    CursorUp,
    CursorDown,
    CursorLeft,
    CursorRight,
    CursorHome,
    CursorEnd,
    PageUp,
    PageDown,
    ScrollTop,
    ScrollBottom,
    Activate,
    Tab,
    Input(char),
    Newline,
    InsertNewline,
    Backspace,
    Delete,
    Undo,
    Redo,
    Paste(String),
    PasteClipboard,
    ClearPendingImages,
    OverlaySubmit,
    CloseOverlay,
    StartInlineEdit,
    InlineToggleMode,
    InlineSave,
    InlineClose,
    OpenOverlay(OverlayKind),
    OpenSearch,
    OpenSearchWithQuery(String),
    OpenFilePicker,
    OpenLinkExtractor,
    OpenImagePreview,
    OpenImagePreviewAt(usize),
    LoadPreviewImage,
    OpenHtmlPreview,
    OpenHtmlContent {
        title: String,
        html: String,
    },
    OpenHtmlResource(usize),
    ServeHtmlPreviewInBrowser,
    OpenContextMenu {
        col: u16,
        row: u16,
    },
    RequestExternalEditor,

    // OneNote Navigation & Actions
    SelectNotebook(String),
    SelectSection(String),
    SelectPage(String),
    OnenoteNextSection,
    OnenotePrevSection,
    OpenOnenoteCreateNotebook,
    OpenOnenoteCreateSection,
    OpenOnenoteCreatePage {
        level: i32,
    },
    OpenOnenoteAppend,
    OpenOnenoteEditBlock,
    OnenoteCreateNotebook {
        name: String,
    },
    OnenoteCreateSection {
        notebook_key: String,
        name: String,
    },
    OnenoteCreatePage {
        section_key: String,
        title: String,
        markdown_body: String,
        inline_images: Vec<InlineImageUpload>,
        level: i32,
    },
    OnenoteAppendMarkdown {
        page_key: String,
        markdown: String,
        inline_images: Vec<InlineImageUpload>,
    },
    OnenoteEditBlockSubmit {
        page_key: String,
        element_id: String,
        markdown: String,
        base_content: String,
    },
    OnenoteToggleTodo(Option<usize>),
    ConfirmDeleteOnenotePage,
    DeleteOnenotePage {
        page_key: String,
    },
    CopyOrMovePageToSection {
        page_key: String,
        dest_section_key: String,
        copy_only: bool,
    },
    OnenoteOpenWeb,
    DownloadResource(usize),
    CopyActivePageMarkdown,
    /// Copies the committed mouse drag selection (Ctrl+C / `y`).
    CopyDragSelection,
    /// Clears the committed mouse drag selection (Esc).
    ClearDragSelection,
    CopyActivePageLink,
    CopyActivePageId,

    // Search
    SearchLocalPages(String),
    JumpToSearchHit(usize),

    // Links & Files
    OpenUrl(String),
    CopyUrlToClipboard(String),
    AttachFormFile(PathBuf),

    // Settings & Layout
    ToggleNavRail,
    ToggleNotify,
    ToggleInlineImages,
    ToggleShowLinkUrls,
    ToggleDensity,
    ToggleMouseCapture,
    OpenThemePicker,
    PreviewThemeTokens(Box<bitefoundry_theme::ThemeTokens>),
    ApplyTheme {
        id: String,
        label: String,
        tokens: Box<bitefoundry_theme::ThemeTokens>,
    },
    RevertThemePreview(Option<Box<bitefoundry_theme::ThemeTokens>>),
    CycleTheme,
    CycleImageProtocol,
    ShowDownloadDir,
    ShowToast(String),
    CheckForUpdates,
    ApplySelfUpdate,

    // Mouse
    MouseClick {
        target: HitTarget,
        col: u16,
        row: u16,
        modifiers: KeyModifiers,
    },
    MouseRightClick {
        col: u16,
        row: u16,
    },
    MouseMiddleClick {
        col: u16,
        row: u16,
    },
    MouseDrag {
        col: u16,
        row: u16,
    },
    MouseUp {
        col: u16,
        row: u16,
    },
    MouseMove {
        col: u16,
        row: u16,
    },
    MouseScroll {
        delta: i32,
        column: u16,
        row: u16,
    },
    MouseScrollHorizontal {
        delta: i32,
        column: u16,
        row: u16,
    },
    MouseZoom {
        delta: i32,
        column: u16,
        row: u16,
    },
}

/// Dispatches an `Action` against `AppState` and `UiState`. Returns `true` when the TUI should quit.
pub fn dispatch(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    // Block right-clicks while any modal overlay is open, except when replacing an open ContextMenu
    // by right-clicking outside the menu itself. Right-clicking during an active item drag cancels it.
    if let Action::MouseRightClick { col, row } = action {
        if ui.item_drag.is_active() {
            ui.item_drag.cancel();
            return false;
        }
        ui.item_drag.cancel();
        if !ui.overlays.is_empty() {
            if ui.overlays.len() == 1 && matches!(ui.overlays.last(), Some(Overlay::ContextMenu(_)))
            {
                if matches!(
                    ui.hitmap.hit(row, col),
                    Some(HitTarget::OverlayBody | HitTarget::OverlayItem { .. })
                ) {
                    return false;
                }
                ui.overlays.pop();
            } else {
                return false;
            }
        }
        return dispatch_inner(Action::MouseRightClick { col, row }, app, ui);
    }

    // Allow top overlay to handle actions first unless it's a mouse event or global capture toggle.
    if !ui.overlays.is_empty()
        && !matches!(
            action,
            Action::MouseClick { .. }
                | Action::MouseMiddleClick { .. }
                | Action::MouseDrag { .. }
                | Action::MouseUp { .. }
                | Action::MouseMove { .. }
                | Action::MouseScroll { .. }
                | Action::MouseScrollHorizontal { .. }
                | Action::MouseZoom { .. }
                | Action::ToggleMouseCapture
                | Action::CopyDragSelection
                | Action::ClearDragSelection
        )
    {
        // Special case: Ctrl+F inside OnenoteForm opens FilePicker on top of OnenoteForm!
        if matches!(action, Action::OpenFilePicker)
            && matches!(ui.overlays.last(), Some(Overlay::OnenoteForm(_)))
        {
            ui.overlays.push(Overlay::file_picker());
            return false;
        }
        // Special case: Ctrl+E inside OnenoteForm requests external editor
        if matches!(action, Action::RequestExternalEditor)
            && matches!(ui.overlays.last(), Some(Overlay::OnenoteForm(_)))
        {
            ui.editor_requested = true;
            return false;
        }

        let outcome = if let Some(mut top) = ui.overlays.pop() {
            let outcome = top.handle(&action, app, ui);
            match &outcome {
                OverlayOutcome::Close => {
                    // Auto-stash draft whenever a OneNote form is closed without submitting
                    // (Esc, backdrop click, Cancel button click, or Enter/Space on Cancel).
                    if let Overlay::OnenoteForm(ref form) = top {
                        if let Some((key, entry)) = form.draft_entry_snapshot() {
                            app.save_draft_entry(key, entry);
                        }
                    }
                    if matches!(top, Overlay::ImagePreview(_)) {
                        app.image_cache.retain(|k, _| !k.starts_with("hd:"));
                    }
                }
                OverlayOutcome::CloseAndDispatch(_) => {}
                _ => {
                    ui.overlays.push(top);
                }
            }
            outcome
        } else {
            OverlayOutcome::NotHandled
        };

        match outcome {
            OverlayOutcome::Handled | OverlayOutcome::Close => return false,
            OverlayOutcome::Dispatch(next) | OverlayOutcome::CloseAndDispatch(next) => {
                return dispatch_inner(next, app, ui);
            }
            OverlayOutcome::NotHandled => {}
        }
    }

    // Esc cancels any engaged item drag before reaching the inline editor or pane unzoom.
    if ui.overlays.is_empty()
        && ui.item_drag.is_engaged()
        && matches!(action, Action::CloseOverlay | Action::InlineClose)
    {
        ui.item_drag.cancel();
        return false;
    }

    // Route actions to the active in-place inline canvas editor when no modal overlay is open.
    if ui.overlays.is_empty() && ui.inline_editor.is_some() {
        match &action {
            Action::InlineToggleMode => {
                if let Some(ref mut ed) = ui.inline_editor {
                    ed.toggle_mode();
                }
                return false;
            }
            Action::InlineSave => {
                app.flush_inline_editor(ui, false);
                return false;
            }
            Action::InlineClose => {
                app.flush_inline_editor(ui, true);
                return false;
            }
            Action::RequestExternalEditor => {
                ui.editor_requested = true;
                return false;
            }
            Action::MouseClick {
                target: HitTarget::InlineEditorBody,
                col,
                row,
                ..
            } => {
                ui.item_drag.cancel();
                if let Some(ref mut ed) = ui.inline_editor {
                    ed.handle_click(*col, *row);
                    let editor_area = ed.last_editor_area;
                    if editor_area.width > 0 && editor_area.height > 0 {
                        ui.begin_drag_selection(
                            editor_area,
                            ratatui::layout::Position::new(*col, *row),
                        );
                    }
                }
                return false;
            }
            Action::MouseScroll { delta, column, row } => {
                let over_other_pane = matches!(
                    ui.hitmap.hit(*row, *column),
                    Some(
                        HitTarget::NavRow(_)
                            | HitTarget::PaneNav
                            | HitTarget::OnenotePageItem(_)
                            | HitTarget::OnenotePageStep(_)
                            | HitTarget::PanePages
                            | HitTarget::OnenoteSectionTab(_)
                            | HitTarget::OnenoteSectionOverflow(_)
                    )
                );
                if !over_other_pane {
                    if let Some(ref mut ed) = ui.inline_editor {
                        ed.handle_scroll(*delta);
                    }
                    return false;
                }
            }
            Action::MouseClick {
                target: HitTarget::Button(ButtonId::InlineToggleMode),
                ..
            } => {
                if let Some(ref mut ed) = ui.inline_editor {
                    ed.toggle_mode();
                }
                return false;
            }
            Action::MouseClick {
                target: HitTarget::Button(ButtonId::InlineSave),
                ..
            } => {
                app.flush_inline_editor(ui, false);
                return false;
            }
            Action::MouseClick {
                target: HitTarget::Button(ButtonId::InlineDone),
                ..
            } => {
                app.flush_inline_editor(ui, true);
                return false;
            }
            Action::Input(_)
            | Action::Paste(_)
            | Action::PasteClipboard
            | Action::InsertNewline
            | Action::Newline
            | Action::Activate
            | Action::Tab
            | Action::Backspace
            | Action::Delete
            | Action::Undo
            | Action::Redo
            | Action::CursorLeft
            | Action::CursorRight
            | Action::CursorUp
            | Action::CursorDown
            | Action::MoveUp
            | Action::MoveDown
            | Action::CursorHome
            | Action::CursorEnd
            | Action::PageUp
            | Action::PageDown
            | Action::ScrollTop
            | Action::ScrollBottom => {
                if let Some(ref mut ed) = ui.inline_editor {
                    ed.handle_action(&action);
                }
                return false;
            }
            _ => {}
        }
    }

    let quit = dispatch_inner(action, app, ui);
    if !ui.overlays.is_empty() && ui.item_drag.is_engaged() {
        ui.item_drag.cancel();
    }
    quit
}

pub(super) fn dispatch_inner(action: Action, app: &mut AppState, ui: &mut UiState) -> bool {
    let action = match action {
        Action::Noop => return false,
        Action::Quit => return true,
        Action::QuitConfirm => {
            let message = if ui
                .inline_editor
                .as_ref()
                .is_some_and(|ed| ed.has_unsaved_edits())
            {
                "Quit Microsoft OneNote TUI? Unsaved edits will be kept as a local draft."
            } else {
                "Quit Microsoft OneNote TUI?"
            };
            ui.overlays
                .push(Overlay::confirm(message, Some(Action::Quit)));
            return false;
        }
        Action::RefreshAll => {
            app.syncing = true;
            app.sync_summary = "Syncing OneNote...".to_string();
            app.push_focus_to_sync();
            app.sync_ctrl.request(SyncCommand::RefreshAll);
            ui.info("Refreshing OneNote notebooks, sections, and pages...");
            return false;
        }
        other => other,
    };

    let action = match navigation::try_dispatch(action, app, ui) {
        Ok(quit) => return quit,
        Err(action) => action,
    };
    let action = match overlays::try_dispatch(action, app, ui) {
        Ok(quit) => return quit,
        Err(action) => action,
    };
    let action = match mutations::try_dispatch(action, app, ui) {
        Ok(quit) => return quit,
        Err(action) => action,
    };
    let action = match workspace::try_dispatch(action, app, ui) {
        Ok(quit) => return quit,
        Err(action) => action,
    };
    let _unhandled = match mouse::try_dispatch(action, app, ui) {
        Ok(quit) => return quit,
        Err(action) => action,
    };
    false
}
