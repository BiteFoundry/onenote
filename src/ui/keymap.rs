//! Configurable keyboard shortcuts for the Microsoft OneNote TUI (`KeyMap`).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Logical command bound to a key combo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCommand {
    Quit,
    CommandPalette,
    Settings,
    Help,
    Search,
    Refresh,
    ToggleZoom,
    ToggleNavRail,
    ToggleDensity,
    ToggleMouseCapture,
    OpenThemePicker,
    OpenFilePicker,
    OpenContextMenu,
    OpenLinkExtractor,
    ToggleShowLinkUrls,
    OpenImagePreview,
    OpenHtmlPreview,
    OpenAttachments,
    NewNotebook,
    NewSection,
    NewPage,
    AppendMarkdown,
    EditBlock,
    ToggleTodo,
    DeletePage,
    OpenWeb,
    NextSection,
    PrevSection,
    CopySelection,
    PasteClipboard,
    ExternalEditor,
}

#[derive(Debug, Clone, Default)]
pub struct KeyMap;

impl KeyMap {
    /// Resolves global shortcuts that work even when text input is NOT active (or Ctrl combos that always work).
    pub fn resolve_global(&self, key: &KeyEvent, text_input: bool) -> Option<KeyCommand> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl && !alt {
            return match key.code {
                KeyCode::Char('q') | KeyCode::Char('Q') => Some(KeyCommand::Quit),
                KeyCode::Char('p')
                | KeyCode::Char('P')
                | KeyCode::Char('k')
                | KeyCode::Char('K') => Some(KeyCommand::CommandPalette),
                KeyCode::Char(',') => Some(KeyCommand::Settings),
                KeyCode::Char('b') | KeyCode::Char('B') => Some(KeyCommand::ToggleNavRail),
                KeyCode::Char('d') | KeyCode::Char('D') => Some(KeyCommand::ToggleDensity),
                KeyCode::Char('t') | KeyCode::Char('T') => Some(KeyCommand::OpenThemePicker),
                KeyCode::Char('r') | KeyCode::Char('R') => Some(KeyCommand::Refresh),
                KeyCode::Char('f') | KeyCode::Char('F') => Some(KeyCommand::OpenFilePicker),
                KeyCode::Char('v') | KeyCode::Char('V') => Some(KeyCommand::PasteClipboard),
                KeyCode::Char('e') | KeyCode::Char('E') => Some(KeyCommand::ExternalEditor),
                _ => None,
            };
        }

        if alt && !ctrl {
            return match key.code {
                KeyCode::Char('v') | KeyCode::Char('V') => Some(KeyCommand::OpenImagePreview),
                KeyCode::Char('m') | KeyCode::Char('M') => Some(KeyCommand::ToggleMouseCapture),
                _ => None,
            };
        }

        if key.code == KeyCode::F(5) {
            return Some(KeyCommand::Refresh);
        }

        if text_input {
            return None;
        }

        match key.code {
            KeyCode::Char(',') if key.modifiers.is_empty() => Some(KeyCommand::Settings),
            KeyCode::Char('?') => Some(KeyCommand::Help),
            KeyCode::Char('/') => Some(KeyCommand::Search),
            KeyCode::Char('r') | KeyCode::Char('R') => Some(KeyCommand::Refresh),
            KeyCode::Char('.') => Some(KeyCommand::OpenContextMenu),
            KeyCode::Char('u') => Some(KeyCommand::OpenLinkExtractor),
            KeyCode::Char('h') => Some(KeyCommand::ToggleShowLinkUrls),
            KeyCode::Char('H') => Some(KeyCommand::OpenHtmlPreview),
            KeyCode::Char('v') => Some(KeyCommand::OpenImagePreview),
            KeyCode::Char('A') => Some(KeyCommand::OpenAttachments),
            KeyCode::Char('B') => Some(KeyCommand::NewNotebook),
            KeyCode::Char('S') => Some(KeyCommand::NewSection),
            KeyCode::Char('n') => Some(KeyCommand::NewPage),
            KeyCode::Char('a') => Some(KeyCommand::AppendMarkdown),
            KeyCode::Char('e') | KeyCode::Char('i') => Some(KeyCommand::EditBlock),
            KeyCode::Char(' ') | KeyCode::Char('x') => Some(KeyCommand::ToggleTodo),
            KeyCode::Char('D') | KeyCode::Delete => Some(KeyCommand::DeletePage),
            KeyCode::Char('o') => Some(KeyCommand::OpenWeb),
            KeyCode::Char(']') => Some(KeyCommand::NextSection),
            KeyCode::Char('[') => Some(KeyCommand::PrevSection),
            KeyCode::Char('z') | KeyCode::Char('Z') => Some(KeyCommand::ToggleZoom),
            KeyCode::Char('T') => Some(KeyCommand::OpenThemePicker),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_comma_opens_settings_only_in_browse_mode() {
        let km = KeyMap;
        let comma = KeyEvent::new(KeyCode::Char(','), KeyModifiers::NONE);
        let ctrl_comma = KeyEvent::new(KeyCode::Char(','), KeyModifiers::CONTROL);
        assert_eq!(km.resolve_global(&comma, false), Some(KeyCommand::Settings));
        assert_eq!(km.resolve_global(&comma, true), None);
        assert_eq!(
            km.resolve_global(&ctrl_comma, true),
            Some(KeyCommand::Settings)
        );
    }

    #[test]
    fn test_r_and_shift_r_trigger_refresh_only_outside_text_input() {
        let km = KeyMap;
        let lower_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE);
        let upper_r = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT);
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        let f5 = KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE);

        assert_eq!(
            km.resolve_global(&lower_r, false),
            Some(KeyCommand::Refresh)
        );
        assert_eq!(
            km.resolve_global(&upper_r, false),
            Some(KeyCommand::Refresh)
        );
        assert_eq!(km.resolve_global(&lower_r, true), None);
        assert_eq!(km.resolve_global(&upper_r, true), None);

        // Ctrl+R and F5 continue to work even during text input
        assert_eq!(km.resolve_global(&ctrl_r, true), Some(KeyCommand::Refresh));
        assert_eq!(km.resolve_global(&f5, true), Some(KeyCommand::Refresh));
    }

    #[test]
    fn test_ctrl_t_and_shift_t_open_theme_picker() {
        let km = KeyMap;
        let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        let shift_t = KeyEvent::new(KeyCode::Char('T'), KeyModifiers::SHIFT);

        assert_eq!(
            km.resolve_global(&ctrl_t, false),
            Some(KeyCommand::OpenThemePicker)
        );
        assert_eq!(
            km.resolve_global(&ctrl_t, true),
            Some(KeyCommand::OpenThemePicker)
        );
        assert_eq!(
            km.resolve_global(&shift_t, false),
            Some(KeyCommand::OpenThemePicker)
        );
        assert_eq!(km.resolve_global(&shift_t, true), None);
    }
}
