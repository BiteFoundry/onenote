//! Terminal keyboard & mouse event -> `Action` translation.

use std::time::Instant;

use bitefoundry_tui_chrome::{
    is_actionable_key, normalize_ime_key, printable_text_char, WHICH_KEY_TIMEOUT,
};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::ui::{
    action::Action,
    app::{Focus, UiState},
    hitmap::HitMap,
    keymap::{KeyCommand, KeyMap},
    overlays::OverlayKind,
};

/// Leader-aware key event resolver that handles active `which-key` leader states
/// (including expiry, `Esc` cancel, and Korean 2-beolsik IME chord normalization)
/// before falling back to [`key_to_action`].
pub fn resolve_key_with_leader(key: KeyEvent, ui: &mut UiState) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    // A committed mouse selection owns Ctrl+C / `y` (copy) and Esc (clear) until cleared.
    if ui.drag_selection.has_selection() {
        let norm = normalize_ime_key(key);
        let ctrl = norm.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !norm
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match norm.code {
            KeyCode::Char('c' | 'C') if ctrl => return Some(Action::CopyDragSelection),
            KeyCode::Char('y') if plain && !ui.accepts_text_input() && ui.overlays.is_empty() => {
                ui.leader = None;
                return Some(Action::CopyDragSelection);
            }
            KeyCode::Esc => return Some(Action::ClearDragSelection),
            _ => {}
        }
    }

    let now = Instant::now();
    if let Some(leader) = ui.leader {
        if leader.is_expired(now, WHICH_KEY_TIMEOUT)
            || !ui.overlays.is_empty()
            || ui.accepts_text_input()
        {
            ui.leader = None;
        } else {
            let norm = normalize_ime_key(key);
            if norm.code == KeyCode::Esc {
                return Some(Action::CancelLeader);
            }
            if matches!(norm.code, KeyCode::Char('c' | 'C'))
                && norm.modifiers.contains(KeyModifiers::CONTROL)
            {
                ui.leader = None;
                return Some(Action::Quit);
            }
            let has_ctrl_or_alt = norm
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if !has_ctrl_or_alt {
                if let KeyCode::Char(ch) = norm.code {
                    return Some(Action::LeaderChord(ch));
                }
            }
            // Any non-chord key cancels the pending leader and falls through normally.
            ui.leader = None;
        }
    }

    key_to_action(key, ui.focus(), &ui.keymap, ui.accepts_text_input())
        .or_else(|| (key.code == KeyCode::BackTab).then_some(Action::PrevFocus))
}

pub fn key_to_action(
    key: KeyEvent,
    focus: Focus,
    keymap: &KeyMap,
    text_input: bool,
) -> Option<Action> {
    if !is_actionable_key(key) {
        return None;
    }

    let raw_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let raw_alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl_only = raw_ctrl && !raw_alt;
    let alt_only = raw_alt && !raw_ctrl;
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Normalize Korean 2-beolsik Hangul jamo in command mode and for single-modifier shortcuts
    // (`Ctrl+...` / `Alt+...`), while keeping plain text typing and Windows AltGr (`Ctrl+Alt+sym`) raw.
    let command_key = if !text_input || (raw_ctrl != raw_alt) {
        normalize_ime_key(key)
    } else {
        key
    };

    // S2.2 List-focus preview scroll (`J`/`K`, `Ctrl+D`/`Ctrl+U` + Korean 2-beolsik IME)
    // scrolls the right-hand Note Canvas directly without moving focus away from list panes.
    if matches!(focus, Focus::Nav | Focus::Pages) && !text_input {
        if ctrl_only && matches!(command_key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
            return Some(Action::PreviewScrollHalfPageDown);
        }
        if ctrl_only && matches!(command_key.code, KeyCode::Char('u') | KeyCode::Char('U')) {
            return Some(Action::PreviewScrollHalfPageUp);
        }
        if !raw_ctrl && !raw_alt {
            match command_key.code {
                KeyCode::Char('J') => return Some(Action::PreviewScrollDown),
                KeyCode::Char('K') => return Some(Action::PreviewScrollUp),
                _ => {}
            }
        }
    }

    // Never let bare single-letter workspace shortcuts hijack keys intended for an open overlay
    // (such as `y`/`Y`/`n` in ConfirmDialog or `q` in HelpOverlay); keep Ctrl/Alt/F5 global.
    if let Some(cmd) = keymap.resolve_global(&command_key, text_input || focus == Focus::Overlay) {
        return Some(match cmd {
            KeyCommand::Quit => Action::QuitConfirm,
            KeyCommand::CommandPalette => Action::OpenOverlay(OverlayKind::CommandPalette),
            KeyCommand::Settings => Action::OpenOverlay(OverlayKind::Settings),
            KeyCommand::Help => Action::OpenOverlay(OverlayKind::Help),
            KeyCommand::Search => Action::OpenSearch,
            KeyCommand::Refresh => Action::RefreshAll,
            KeyCommand::ToggleZoom => Action::ToggleZoom,
            KeyCommand::ToggleNavRail => Action::ToggleNavRail,
            KeyCommand::ToggleDensity => Action::ToggleDensity,
            KeyCommand::ToggleMouseCapture => Action::ToggleMouseCapture,
            KeyCommand::OpenThemePicker => Action::OpenThemePicker,
            KeyCommand::OpenFilePicker => Action::OpenFilePicker,
            KeyCommand::OpenContextMenu => Action::OpenContextMenu { col: 12, row: 5 },
            KeyCommand::OpenLinkExtractor => Action::OpenLinkExtractor,
            KeyCommand::ToggleShowLinkUrls => Action::ToggleShowLinkUrls,
            KeyCommand::OpenImagePreview => Action::OpenImagePreview,
            KeyCommand::OpenHtmlPreview => Action::OpenHtmlPreview,
            KeyCommand::OpenAttachments => Action::OpenOverlay(OverlayKind::Attachments),
            KeyCommand::NewNotebook => Action::OpenOnenoteCreateNotebook,
            KeyCommand::NewSection => Action::OpenOnenoteCreateSection,
            KeyCommand::NewPage => Action::OpenOnenoteCreatePage { level: 0 },
            KeyCommand::AppendMarkdown => Action::OpenOnenoteAppend,
            KeyCommand::EditBlock => Action::StartInlineEdit,
            KeyCommand::ToggleTodo => Action::OnenoteToggleTodo(None),
            KeyCommand::DeletePage => Action::ConfirmDeleteOnenotePage,
            KeyCommand::OpenWeb => Action::OnenoteOpenWeb,
            KeyCommand::NextSection => Action::OnenoteNextSection,
            KeyCommand::PrevSection => Action::OnenotePrevSection,
            KeyCommand::CopySelection => Action::CopyActivePageMarkdown,
            KeyCommand::PasteClipboard => Action::PasteClipboard,
            KeyCommand::ExternalEditor => Action::RequestExternalEditor,
        });
    }

    if focus == Focus::Canvas && text_input {
        if ctrl_only && matches!(command_key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            return Some(Action::InlineSave);
        }
        if ctrl_only && matches!(command_key.code, KeyCode::Char('m') | KeyCode::Char('M')) {
            return Some(Action::InlineToggleMode);
        }
        if ctrl_only && matches!(command_key.code, KeyCode::Char('z') | KeyCode::Char('Z')) {
            return Some(Action::Undo);
        }
        if ctrl_only && matches!(command_key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            return Some(Action::Redo);
        }
        return match key.code {
            KeyCode::Esc => Some(Action::InlineClose),
            KeyCode::Enter => Some(Action::InsertNewline),
            KeyCode::Tab => Some(Action::Tab),
            KeyCode::BackTab => Some(Action::InlineClose),
            KeyCode::Backspace => Some(Action::Backspace),
            KeyCode::Delete => Some(Action::Delete),
            KeyCode::Up => Some(Action::CursorUp),
            KeyCode::Down => Some(Action::CursorDown),
            KeyCode::Left => Some(Action::CursorLeft),
            KeyCode::Right => Some(Action::CursorRight),
            KeyCode::Home => Some(Action::CursorHome),
            KeyCode::End => Some(Action::CursorEnd),
            KeyCode::PageUp => Some(Action::PageUp),
            KeyCode::PageDown => Some(Action::PageDown),
            _ => printable_text_char(key).map(Action::Input),
        };
    }

    if focus == Focus::Overlay {
        if (ctrl_only || alt_only) && command_key.code == KeyCode::Enter {
            return Some(Action::OverlaySubmit);
        }
        if ctrl_only && matches!(command_key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            return Some(Action::OverlaySubmit);
        }
        return match command_key.code {
            KeyCode::Esc => Some(Action::CloseOverlay),
            KeyCode::Enter if shift => Some(Action::Newline),
            KeyCode::Enter => Some(Action::Activate),
            KeyCode::Tab => Some(Action::Tab),
            KeyCode::BackTab => Some(Action::PrevFocus),
            KeyCode::Backspace => Some(Action::Backspace),
            KeyCode::Delete => Some(Action::Delete),
            KeyCode::Up => Some(Action::MoveUp),
            KeyCode::Down => Some(Action::MoveDown),
            KeyCode::Left => Some(Action::CursorLeft),
            KeyCode::Right => Some(Action::CursorRight),
            KeyCode::Home => Some(Action::CursorHome),
            KeyCode::End => Some(Action::CursorEnd),
            KeyCode::PageUp => Some(Action::PageUp),
            KeyCode::PageDown => Some(Action::PageDown),
            _ => printable_text_char(command_key).map(Action::Input),
        };
    }

    match command_key.code {
        KeyCode::Esc => Some(Action::CloseOverlay),
        KeyCode::Tab => Some(Action::NextFocus),
        KeyCode::BackTab => Some(Action::PrevFocus),
        KeyCode::Enter => Some(Action::Activate),
        KeyCode::Up | KeyCode::Char('k') => Some(Action::MoveUp),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::MoveDown),
        KeyCode::Left => Some(Action::PrevFocus),
        KeyCode::Right => Some(Action::NextFocus),
        KeyCode::PageUp => Some(Action::PageUp),
        KeyCode::PageDown => Some(Action::PageDown),
        KeyCode::Home => Some(Action::ScrollTop),
        KeyCode::Char('g') => Some(Action::BeginLeader('g')),
        KeyCode::Char('y') => Some(Action::BeginLeader('y')),
        KeyCode::End | KeyCode::Char('G') => Some(Action::ScrollBottom),
        KeyCode::Char('1') => Some(Action::SetFocus(Focus::Nav)),
        KeyCode::Char('2') => Some(Action::SetFocus(Focus::Pages)),
        KeyCode::Char('3') => Some(Action::SetFocus(Focus::Canvas)),
        KeyCode::Char('q') => Some(Action::QuitConfirm),
        _ => None,
    }
}

pub fn mouse_to_action(mouse: MouseEvent, hitmap: &HitMap) -> Option<Action> {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let target = hitmap.hit(mouse.row, mouse.column)?;
            Some(Action::MouseClick {
                target,
                col: mouse.column,
                row: mouse.row,
                modifiers: mouse.modifiers,
            })
        }
        MouseEventKind::Down(MouseButton::Right) => Some(Action::MouseRightClick {
            col: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Down(MouseButton::Middle) => Some(Action::MouseMiddleClick {
            col: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Drag(MouseButton::Left) => Some(Action::MouseDrag {
            col: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Up(MouseButton::Left) => Some(Action::MouseUp {
            col: mouse.column,
            row: mouse.row,
        }),
        MouseEventKind::Moved => Some(Action::MouseMove {
            col: mouse.column,
            row: mouse.row,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyEventKind;

    use super::*;

    #[test]
    fn key_to_action_filters_release_and_accepts_repeat() {
        let km = KeyMap;
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        let repeat =
            KeyEvent::new_with_kind(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(key_to_action(release, Focus::Canvas, &km, false), None);
        assert_eq!(
            key_to_action(repeat, Focus::Canvas, &km, false),
            Some(Action::MoveDown)
        );
    }

    #[test]
    fn key_to_action_accepts_windows_altgr_symbols_in_text_input() {
        let km = KeyMap;
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        for ch in ['@', '€', '{', '}', '[', ']', '\\', ','] {
            let ev = KeyEvent::new(KeyCode::Char(ch), altgr);
            assert_eq!(
                key_to_action(ev, Focus::Canvas, &km, true),
                Some(Action::Input(ch)),
                "AltGr `{ch}` must insert in inline editor"
            );
            assert_eq!(
                key_to_action(ev, Focus::Overlay, &km, true),
                Some(Action::Input(ch)),
                "AltGr `{ch}` must insert in overlay text input"
            );
        }
    }

    #[test]
    fn key_to_action_normalizes_korean_2beolsik_in_command_mode_only() {
        let km = KeyMap;
        // Command mode: 2-beolsik Hangul jamo normalize to QWERTY commands
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅂ'), KeyModifiers::NONE),
                Focus::Canvas,
                &km,
                false
            ),
            Some(Action::QuitConfirm)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅓ'), KeyModifiers::NONE),
                Focus::Canvas,
                &km,
                false
            ),
            Some(Action::MoveDown)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅏ'), KeyModifiers::NONE),
                Focus::Canvas,
                &km,
                false
            ),
            Some(Action::MoveUp)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅅ'), KeyModifiers::CONTROL),
                Focus::Canvas,
                &km,
                false
            ),
            Some(Action::OpenThemePicker)
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅡ'), KeyModifiers::ALT),
                Focus::Canvas,
                &km,
                false
            ),
            Some(Action::ToggleMouseCapture)
        );

        // Text input mode: plain Hangul jamo & composed syllables are NOT normalized
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㅂ'), KeyModifiers::NONE),
                Focus::Canvas,
                &km,
                true
            ),
            Some(Action::Input('ㅂ'))
        );
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('한'), KeyModifiers::NONE),
                Focus::Overlay,
                &km,
                true
            ),
            Some(Action::Input('한'))
        );
        // Single-modifier Ctrl+s (Ctrl+ㄴ) still works in Korean IME during editing
        assert_eq!(
            key_to_action(
                KeyEvent::new(KeyCode::Char('ㄴ'), KeyModifiers::CONTROL),
                Focus::Canvas,
                &km,
                true
            ),
            Some(Action::InlineSave)
        );
    }
}
