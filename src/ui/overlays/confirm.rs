//! Intentional-friction confirmation dialog powered by `bitefoundry_tui_chrome`.
//!
//! - [`ConfirmFriction::Standard`] accepts `Enter` / `y` / `Y` for safe local confirmations
//!   (such as quitting the TUI).
//! - [`ConfirmFriction::DestructiveUppercaseY`] requires uppercase `'Y'` (`Shift+Y` or Korean
//!   `Shift+ㅛ`) ONLY for irreversible remote actions (such as permanently deleting a OneNote page);
//!   `Enter` and lowercase `'y'` / `'ㅛ'` are safely ignored.

#[cfg(test)]
use bitefoundry_tui_chrome::ConfirmFriction;
use bitefoundry_tui_chrome::{render_confirm_modal_with_layout, ConfirmOutcome, ConfirmSpec};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    Frame,
};

use crate::ui::{
    action::Action,
    app::UiState,
    hitmap::{ButtonId, HitMap, HitTarget},
    overlays::OverlayOutcome,
};

#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    pub spec: ConfirmSpec,
    pub on_confirm: Option<Action>,
}

impl ConfirmDialog {
    /// Creates a [`ConfirmFriction::Standard`] confirmation dialog for safe local actions.
    pub fn new(message: impl Into<String>, on_confirm: Option<Action>) -> Self {
        Self {
            spec: ConfirmSpec::standard("Confirm", message),
            on_confirm,
        }
    }

    /// Creates a confirmation dialog directly from a [`ConfirmSpec`].
    pub fn from_spec(spec: ConfirmSpec, on_confirm: Option<Action>) -> Self {
        Self { spec, on_confirm }
    }

    /// Creates a [`ConfirmFriction::DestructiveUppercaseY`] confirmation dialog with
    /// structured blast-radius rows for irreversible remote mutations.
    pub fn destructive(
        title: impl Into<String>,
        summary: impl Into<String>,
        blast_radius: Vec<(String, String)>,
        on_confirm: Option<Action>,
    ) -> Self {
        let mut spec = ConfirmSpec::destructive(title, summary);
        for (k, v) in blast_radius {
            spec = spec.with_blast_radius(k, v);
        }
        Self { spec, on_confirm }
    }

    /// Evaluates a raw [`KeyEvent`] directly through [`ConfirmSpec::handle_key`], honoring
    /// Korean 2-beolsik IME normalization and [`ConfirmFriction::DestructiveUppercaseY`].
    pub fn handle_key(&mut self, key: KeyEvent) -> OverlayOutcome {
        match self.spec.handle_key(key) {
            ConfirmOutcome::Confirmed => {
                let action = self.on_confirm.clone().unwrap_or(Action::Noop);
                OverlayOutcome::CloseAndDispatch(action)
            }
            ConfirmOutcome::Cancelled => OverlayOutcome::Close,
            ConfirmOutcome::Ignored => OverlayOutcome::Handled,
        }
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        match action {
            Action::Activate => self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::Input(ch) => {
                let mods = if ch.is_ascii_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                self.handle_key(KeyEvent::new(KeyCode::Char(*ch), mods))
            }
            Action::CloseOverlay => {
                self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            }
            Action::Quit => OverlayOutcome::NotHandled,
            Action::QuitConfirm => {
                if matches!(self.on_confirm, Some(Action::Quit)) {
                    OverlayOutcome::Handled
                } else {
                    OverlayOutcome::NotHandled
                }
            }
            _ => OverlayOutcome::Handled,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let layout = render_confirm_modal_with_layout(
            frame.buffer_mut(),
            area,
            &self.spec,
            &ui.theme.styles,
        );
        if layout.modal.is_empty() {
            return;
        }
        hitmap.add(layout.modal, HitTarget::OverlayBody);
        if !layout.ok_button.is_empty() {
            hitmap.add(layout.ok_button, HitTarget::Button(ButtonId::ConfirmOk));
        }
        if !layout.cancel_button.is_empty() {
            hitmap.add(
                layout.cancel_button,
                HitTarget::Button(ButtonId::ConfirmCancel),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn confirm_dispatches_and_cancel_closes() {
        let mut dialog = ConfirmDialog::new("Quit Microsoft OneNote TUI?", Some(Action::Quit));
        assert_eq!(dialog.spec.friction, ConfirmFriction::Standard);
        assert!(matches!(
            dialog.handle(&Action::Activate),
            OverlayOutcome::CloseAndDispatch(Action::Quit)
        ));
        assert!(matches!(
            dialog.handle(&Action::Input('y')),
            OverlayOutcome::CloseAndDispatch(Action::Quit)
        ));
        assert!(matches!(
            dialog.handle(&Action::CloseOverlay),
            OverlayOutcome::Close
        ));
        assert!(matches!(
            dialog.handle(&Action::Input('n')),
            OverlayOutcome::Close
        ));
    }

    #[test]
    fn destructive_confirm_rejects_enter_and_lowercase_y_and_accepts_shift_y_and_korean_shift_yo() {
        let delete = Action::DeleteOnenotePage {
            page_key: "me|p1".to_string(),
        };
        let mut dialog = ConfirmDialog::destructive(
            "Delete OneNote Page",
            "Permanently delete this page from Microsoft OneNote.",
            vec![
                ("Page".to_string(), "Q4 Architecture RFC".to_string()),
                ("Section".to_string(), "Architecture".to_string()),
                ("Notebook".to_string(), "Acme Engineering".to_string()),
                (
                    "Action".to_string(),
                    "Delete page permanently from OneNote".to_string(),
                ),
            ],
            Some(delete.clone()),
        );
        assert_eq!(dialog.spec.friction, ConfirmFriction::DestructiveUppercaseY);

        // Muscle-memory Enter, lowercase 'y', and unshifted Korean 'ㅛ' MUST be ignored.
        assert_eq!(dialog.handle(&Action::Activate), OverlayOutcome::Handled);
        assert_eq!(dialog.handle(&Action::Input('y')), OverlayOutcome::Handled);
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::NONE)),
            OverlayOutcome::Handled
        );

        // Shift+Y and Korean Shift+ㅛ confirm.
        assert_eq!(
            dialog.handle(&Action::Input('Y')),
            OverlayOutcome::CloseAndDispatch(delete.clone())
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT)),
            OverlayOutcome::CloseAndDispatch(delete.clone())
        );
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('ㅛ'), KeyModifiers::SHIFT)),
            OverlayOutcome::CloseAndDispatch(delete.clone())
        );

        // Esc / n / Korean ㅜ cancel.
        assert_eq!(dialog.handle(&Action::CloseOverlay), OverlayOutcome::Close);
        assert_eq!(dialog.handle(&Action::Input('n')), OverlayOutcome::Close);
        assert_eq!(
            dialog.handle_key(KeyEvent::new(KeyCode::Char('ㅜ'), KeyModifiers::NONE)),
            OverlayOutcome::Close
        );
    }

    #[test]
    fn renders_in_test_backend() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let ui = UiState::new();
        let dialog = ConfirmDialog::new("Quit?", None);
        let mut hitmap = HitMap::new();
        terminal
            .draw(|frame| dialog.draw(frame, frame.area(), &ui, &mut hitmap))
            .unwrap();
        let text = buffer_text(&terminal);
        // Tonal themes render bare keycaps; non-tonal ones keep `[..]` brackets.
        let keycap = |k: &str| {
            if ui.theme.supports_tonal_surfaces() {
                k.to_string()
            } else {
                format!("[{k}]")
            }
        };
        let cancel = format!("{} Cancel", keycap("Esc/n"));
        assert!(
            text.contains(&format!("{} Confirm", keycap("Enter/y"))),
            "text:\n{text}"
        );
        assert!(text.contains(&cancel), "text:\n{text}");
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmOk))
            .is_some());
        assert!(hitmap
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());

        let dest = ConfirmDialog::destructive(
            "Delete OneNote Page",
            "This cannot be undone.",
            vec![
                ("Page".to_string(), "Q4 Architecture RFC".to_string()),
                ("Section".to_string(), "Architecture".to_string()),
            ],
            None,
        );
        let mut hitmap2 = HitMap::new();
        terminal
            .draw(|frame| dest.draw(frame, frame.area(), &ui, &mut hitmap2))
            .unwrap();
        let dest_text = buffer_text(&terminal);
        assert!(
            dest_text.contains("Delete OneNote Page"),
            "text:\n{dest_text}"
        );
        assert!(
            dest_text.contains("Q4 Architecture RFC"),
            "text:\n{dest_text}"
        );
        assert!(
            dest_text.contains(&format!("{} Confirm", keycap("Shift+Y"))),
            "text:\n{dest_text}"
        );
        assert!(dest_text.contains(&cancel), "text:\n{dest_text}");
        assert!(hitmap2
            .region_of(HitTarget::Button(ButtonId::ConfirmOk))
            .is_some());
        assert!(hitmap2
            .region_of(HitTarget::Button(ButtonId::ConfirmCancel))
            .is_some());
    }
}
