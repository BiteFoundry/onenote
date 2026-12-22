use crate::ui::{action::Action, composer, overlays::OverlayOutcome};

use super::{OnenoteFormMode, OnenoteFormOverlay};

impl OnenoteFormOverlay {
    fn paste_from_system_clipboard(&mut self) {
        let Ok(mut cb) = arboard::Clipboard::new() else {
            self.error = Some("Unable to open system clipboard".to_string());
            return;
        };

        if let Ok(text) = cb.get_text() {
            if !text.is_empty() {
                let is_body = self.is_multiline_body_field();
                if let Some(buf) = self.active_text_mut() {
                    if is_body {
                        buf.push_str(&composer::normalize(&text));
                    } else {
                        buf.push_str(&text.replace(['\r', '\n'], " "));
                    }
                }
                return;
            }
        }

        if self.supports_images() {
            if let Ok(img) = cb.get_image() {
                let width = img.width as u32;
                let height = img.height as u32;
                match composer::encode_rgba_to_png(width, height, img.bytes.into_owned()) {
                    Ok(png_bytes) => {
                        let n = self.pending_images.len() + 1;
                        self.stage_inline_image(
                            png_bytes,
                            "image/png",
                            Some(format!("clipboard-{n}.png")),
                        );
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(format!("Failed to encode clipboard image: {err}"));
                    }
                }
            }
        }
    }

    pub fn submit(&mut self) -> OverlayOutcome {
        match &self.mode {
            OnenoteFormMode::CreateNotebook => {
                let name = self.title.trim().to_string();
                if name.is_empty() {
                    self.field = 0;
                    self.error = Some("Enter a notebook name".to_string());
                    return OverlayOutcome::Handled;
                }
                OverlayOutcome::CloseAndDispatch(Action::OnenoteCreateNotebook { name })
            }
            OnenoteFormMode::CreateSection { notebook_key, .. } => {
                let name = self.title.trim().to_string();
                if name.is_empty() {
                    self.field = 0;
                    self.error = Some("Enter a section name".to_string());
                    return OverlayOutcome::Handled;
                }
                OverlayOutcome::CloseAndDispatch(Action::OnenoteCreateSection {
                    notebook_key: notebook_key.clone(),
                    name,
                })
            }
            OnenoteFormMode::CreatePage {
                section_key, level, ..
            } => {
                let title = self.title.trim().to_string();
                if title.is_empty() {
                    self.field = 0;
                    self.error = Some("Enter a page title".to_string());
                    return OverlayOutcome::Handled;
                }
                self.title.clone_from(&title);
                OverlayOutcome::CloseAndDispatch(Action::OnenoteCreatePage {
                    section_key: section_key.clone(),
                    title,
                    markdown_body: self.body.clone(),
                    inline_images: self.pending_images.clone(),
                    level: *level,
                })
            }
            OnenoteFormMode::AppendMarkdown { page_key, .. } => {
                if self.body.trim().is_empty() && self.pending_images.is_empty() {
                    self.field = 0;
                    self.error =
                        Some("Enter Markdown content or paste/attach an image".to_string());
                    return OverlayOutcome::Handled;
                }
                OverlayOutcome::CloseAndDispatch(Action::OnenoteAppendMarkdown {
                    page_key: page_key.clone(),
                    markdown: self.body.clone(),
                    inline_images: self.pending_images.clone(),
                })
            }
            OnenoteFormMode::EditBlock {
                page_key,
                element_id,
                base_content,
                ..
            } => {
                if self.body.trim().is_empty() {
                    self.field = 0;
                    self.error = Some("Enter updated block Markdown content".to_string());
                    return OverlayOutcome::Handled;
                }
                OverlayOutcome::CloseAndDispatch(Action::OnenoteEditBlockSubmit {
                    page_key: page_key.clone(),
                    element_id: element_id.clone(),
                    markdown: self.body.clone(),
                    base_content: base_content.clone(),
                })
            }
        }
    }

    pub fn handle(&mut self, action: &Action) -> OverlayOutcome {
        let total_fields = self.field_count();
        let btn_field = self.button_field_index();

        match action {
            Action::Input(ch) => {
                self.error = None;
                if self.field == btn_field {
                    if *ch == ' ' {
                        return if self.button_idx == 0 {
                            self.submit()
                        } else {
                            OverlayOutcome::Close
                        };
                    }
                    return OverlayOutcome::Handled;
                }
                let is_body = self.is_multiline_body_field();
                if let Some(buf) = self.active_text_mut() {
                    buf.push(*ch);
                    if is_body {
                        self.follow_body_bottom = true;
                    }
                }
                OverlayOutcome::Handled
            }
            Action::Paste(text) => {
                self.error = None;
                let is_body = self.is_multiline_body_field();
                if let Some(buf) = self.active_text_mut() {
                    if is_body {
                        buf.push_str(&composer::normalize(text));
                        self.follow_body_bottom = true;
                    } else {
                        buf.push_str(&text.replace(['\r', '\n'], " "));
                    }
                }
                OverlayOutcome::Handled
            }
            Action::PasteClipboard => {
                self.error = None;
                self.paste_from_system_clipboard();
                if self.is_multiline_body_field() {
                    self.follow_body_bottom = true;
                }
                OverlayOutcome::Handled
            }
            Action::ClearPendingImages => {
                self.pending_images.clear();
                self.pending_preview = None;
                OverlayOutcome::Handled
            }
            Action::Backspace => {
                self.error = None;
                let is_body = self.is_multiline_body_field();
                if let Some(buf) = self.active_text_mut() {
                    buf.pop();
                    if is_body {
                        self.follow_body_bottom = true;
                    }
                }
                OverlayOutcome::Handled
            }
            Action::InsertNewline | Action::Newline => {
                if self.is_multiline_body_field() {
                    if let Some(buf) = self.active_text_mut() {
                        buf.push('\n');
                    }
                    self.follow_body_bottom = true;
                    OverlayOutcome::Handled
                } else {
                    self.submit()
                }
            }
            Action::OverlaySubmit => self.submit(),
            Action::Tab => {
                self.field = (self.field + 1) % total_fields;
                OverlayOutcome::Handled
            }
            Action::PrevFocus => {
                self.field = (self.field + total_fields - 1) % total_fields;
                OverlayOutcome::Handled
            }
            Action::MoveDown if self.is_multiline_body_field() => {
                self.body_scroll = self.body_scroll.saturating_add(1);
                OverlayOutcome::Handled
            }
            Action::MoveUp if self.is_multiline_body_field() => {
                self.body_scroll = self.body_scroll.saturating_sub(1);
                self.follow_body_bottom = false;
                OverlayOutcome::Handled
            }
            Action::PageDown if self.is_multiline_body_field() => {
                self.body_scroll = self.body_scroll.saturating_add(6);
                OverlayOutcome::Handled
            }
            Action::PageUp if self.is_multiline_body_field() => {
                self.body_scroll = self.body_scroll.saturating_sub(6);
                self.follow_body_bottom = false;
                OverlayOutcome::Handled
            }
            Action::MouseScroll { delta, .. } if self.has_multiline_body() => {
                if *delta < 0 {
                    self.body_scroll = self
                        .body_scroll
                        .saturating_sub(delta.unsigned_abs() as usize);
                    self.follow_body_bottom = false;
                } else {
                    self.body_scroll = self.body_scroll.saturating_add(*delta as usize);
                }
                OverlayOutcome::Handled
            }
            Action::MoveDown if !self.is_multiline_body_field() => {
                self.field = (self.field + 1) % total_fields;
                OverlayOutcome::Handled
            }
            Action::MoveUp if !self.is_multiline_body_field() => {
                self.field = (self.field + total_fields - 1) % total_fields;
                OverlayOutcome::Handled
            }
            Action::CursorLeft | Action::CursorRight if self.field == btn_field => {
                self.button_idx = 1 - self.button_idx;
                OverlayOutcome::Handled
            }
            Action::Activate => {
                if self.field == btn_field {
                    return if self.button_idx == 0 {
                        self.submit()
                    } else {
                        OverlayOutcome::Close
                    };
                }
                if self.is_multiline_body_field() {
                    if let Some(buf) = self.active_text_mut() {
                        buf.push('\n');
                    }
                    self.follow_body_bottom = true;
                    return OverlayOutcome::Handled;
                }
                if matches!(
                    self.mode,
                    OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. }
                ) {
                    return self.submit();
                }
                self.field = (self.field + 1) % total_fields;
                OverlayOutcome::Handled
            }
            Action::CloseOverlay => OverlayOutcome::Close,
            Action::Quit | Action::QuitConfirm => OverlayOutcome::NotHandled,
            _ => OverlayOutcome::Handled,
        }
    }
}
