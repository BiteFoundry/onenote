//! Local file path input overlay (`Ctrl+A` in OneNote Editor or `[+ Attach]`),
//! backed by `bitefoundry_tui_chrome::modals::path_input`.

use std::path::{Path, PathBuf};

use bitefoundry_tui_chrome::modals::{
    expand_path_against, expand_path_with_home as chrome_expand_path_with_home,
    render_path_input_modal, PathInputOutcome, PathInputState as ChromePathInputState,
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    Frame,
};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{HitMap, HitTarget},
    overlays::OverlayOutcome,
};

pub fn expand_path_with_home(input: &str, home: &Path) -> PathBuf {
    expand_path_against(input, home)
}

pub fn expand_path(input: &str) -> PathBuf {
    if let Some(home) = dirs::home_dir() {
        expand_path_against(input, &home)
    } else {
        chrome_expand_path_with_home(input)
    }
}

#[derive(Debug, Clone, Default)]
pub struct PathInputState {
    pub path: String,
    pub error: Option<String>,
}

impl PathInputState {
    pub fn new() -> Self {
        Self::default()
    }

    fn to_chrome_state(&self) -> ChromePathInputState {
        let mut s = ChromePathInputState::new("Attach File · Enter Attach · Esc Cancel")
            .with_caption_field(false)
            .with_hint("File will be attached to the current OneNote page");
        s.path = self.path.clone();
        s.error = self.error.clone();
        s
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        let mut chrome = self.to_chrome_state();
        let outcome = match action {
            Action::Input(ch) => {
                chrome.handle_key(KeyEvent::new(KeyCode::Char(*ch), KeyModifiers::NONE))
            }
            Action::Paste(text) => {
                chrome.handle_paste(text);
                PathInputOutcome::Handled
            }
            Action::Backspace => {
                chrome.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
            }
            Action::Activate | Action::OverlaySubmit => {
                chrome.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            }
            Action::CloseOverlay => PathInputOutcome::Closed,
            Action::Quit | Action::QuitConfirm => return OverlayOutcome::NotHandled,
            _ => PathInputOutcome::Handled,
        };
        self.path = chrome.path;
        self.error = chrome.error;
        match outcome {
            PathInputOutcome::Submitted { path, .. } => {
                OverlayOutcome::CloseAndDispatch(Action::AttachFormFile(path))
            }
            PathInputOutcome::Closed => OverlayOutcome::Close,
            PathInputOutcome::Handled => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let chrome = self.to_chrome_state();
        let rect = render_path_input_modal(frame.buffer_mut(), area, &chrome, &ui.theme.styles);
        if !rect.is_empty() {
            hitmap.add(rect, HitTarget::OverlayBody);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_only_leading_tilde() {
        let home = PathBuf::from("/home/user");
        assert_eq!(expand_path_with_home("~", &home), home);
        assert_eq!(
            expand_path_with_home("~/a/b.png", &home),
            home.join("a/b.png")
        );
        assert_eq!(
            expand_path_with_home(r"~\a\b.png", &home),
            home.join(r"a\b.png")
        );
        assert_eq!(
            expand_path_with_home(" x/~/y ", &home),
            PathBuf::from("x/~/y")
        );
    }

    #[test]
    fn empty_or_missing_path_shows_error() {
        let mut state = PathInputState::new();
        assert!(matches!(
            state.handle(&Action::Activate),
            OverlayOutcome::Handled
        ));
        assert!(state.error.is_some());
    }
}
