//! Microsoft OneNote modal forms (`src/ui/overlays/onenote_form/`):
//! - `B`: Create Notebook (`CreateNotebook`)
//! - `S`: Create Section (`CreateSection`)
//! - `n`: Create Page (`CreatePage`, supports Markdown + `Ctrl+V` clipboard image paste + `Ctrl+F` File Picker)
//! - `a`: Append Markdown block (`AppendMarkdown`, supports `- [ ]` tasks + `Ctrl+V` clipboard image paste + `Ctrl+F` File Picker)
//! - `e`: Surgically edit selected block (`EditBlock`, pre-filled with selected block's Markdown)

mod input;
mod render;

#[cfg(test)]
mod tests;

use crate::{
    img_preview::{self, RenderedTerminalImage},
    models::InlineImageUpload,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnenoteFormMode {
    CreateNotebook,
    CreateSection {
        notebook_key: String,
        notebook_name: String,
    },
    CreatePage {
        section_key: String,
        section_name: String,
        level: i32,
    },
    AppendMarkdown {
        page_key: String,
        page_title: String,
    },
    EditBlock {
        page_key: String,
        page_title: String,
        element_id: String,
        block_index: usize,
        base_content: String,
    },
}

#[derive(Debug, Clone)]
pub struct OnenoteFormOverlay {
    pub mode: OnenoteFormMode,
    pub title: String,
    pub body: String,
    pub pending_images: Vec<InlineImageUpload>,
    pub pending_preview: Option<RenderedTerminalImage>,
    pub field: usize,
    pub button_idx: usize,
    pub body_scroll: usize,
    pub follow_body_bottom: bool,
    pub error: Option<String>,
}

impl OnenoteFormOverlay {
    pub fn create_notebook() -> Self {
        Self {
            mode: OnenoteFormMode::CreateNotebook,
            title: String::new(),
            body: String::new(),
            pending_images: Vec::new(),
            pending_preview: None,
            field: 0,
            button_idx: 0,
            body_scroll: 0,
            follow_body_bottom: true,
            error: None,
        }
    }

    pub fn create_section(notebook_key: String, notebook_name: String) -> Self {
        Self {
            mode: OnenoteFormMode::CreateSection {
                notebook_key,
                notebook_name,
            },
            title: String::new(),
            body: String::new(),
            pending_images: Vec::new(),
            pending_preview: None,
            field: 0,
            button_idx: 0,
            body_scroll: 0,
            follow_body_bottom: true,
            error: None,
        }
    }

    pub fn create_page(section_key: String, section_name: String, level: i32) -> Self {
        Self {
            mode: OnenoteFormMode::CreatePage {
                section_key,
                section_name,
                level,
            },
            title: String::new(),
            body: String::new(),
            pending_images: Vec::new(),
            pending_preview: None,
            field: 0,
            button_idx: 0,
            body_scroll: 0,
            follow_body_bottom: true,
            error: None,
        }
    }

    pub fn append_markdown(page_key: String, page_title: String) -> Self {
        Self {
            mode: OnenoteFormMode::AppendMarkdown {
                page_key,
                page_title,
            },
            title: String::new(),
            body: String::new(),
            pending_images: Vec::new(),
            pending_preview: None,
            field: 0,
            button_idx: 0,
            body_scroll: 0,
            follow_body_bottom: true,
            error: None,
        }
    }

    pub fn edit_block(
        page_key: String,
        page_title: String,
        element_id: String,
        block_index: usize,
        initial_markdown: String,
    ) -> Self {
        Self {
            mode: OnenoteFormMode::EditBlock {
                page_key,
                page_title,
                element_id,
                block_index,
                base_content: initial_markdown.clone(),
            },
            title: String::new(),
            body: initial_markdown,
            pending_images: Vec::new(),
            pending_preview: None,
            field: 0,
            button_idx: 0,
            body_scroll: 0,
            follow_body_bottom: true,
            error: None,
        }
    }

    pub fn canonical_draft_key(&self) -> Option<String> {
        match &self.mode {
            OnenoteFormMode::CreatePage { section_key, .. } => {
                Some(format!("create:{section_key}"))
            }
            OnenoteFormMode::AppendMarkdown { page_key, .. } => Some(format!("append:{page_key}")),
            OnenoteFormMode::EditBlock {
                page_key,
                element_id,
                ..
            } => Some(format!("edit:{page_key}:{element_id}")),
            _ => None,
        }
    }

    pub fn field_count(&self) -> usize {
        match self.mode {
            // 0 = name, 1 = buttons
            OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. } => 2,
            // 0 = title, 1 = body, 2 = buttons
            OnenoteFormMode::CreatePage { .. } => 3,
            // 0 = body, 1 = buttons
            OnenoteFormMode::AppendMarkdown { .. } | OnenoteFormMode::EditBlock { .. } => 2,
        }
    }

    pub(super) fn button_field_index(&self) -> usize {
        self.field_count() - 1
    }

    pub fn accepts_text(&self) -> bool {
        self.field != self.button_field_index()
    }

    pub(super) fn is_multiline_body_field(&self) -> bool {
        match self.mode {
            OnenoteFormMode::CreatePage { .. } => self.field == 1,
            OnenoteFormMode::AppendMarkdown { .. } | OnenoteFormMode::EditBlock { .. } => {
                self.field == 0
            }
            _ => false,
        }
    }

    pub fn has_multiline_body(&self) -> bool {
        matches!(
            self.mode,
            OnenoteFormMode::CreatePage { .. }
                | OnenoteFormMode::AppendMarkdown { .. }
                | OnenoteFormMode::EditBlock { .. }
        )
    }

    pub fn focus_submit_button(&mut self) {
        self.field = self.button_field_index();
        self.button_idx = 0;
    }

    pub fn focus_cancel_button(&mut self) {
        self.field = self.button_field_index();
        self.button_idx = 1;
    }

    pub fn supports_images(&self) -> bool {
        matches!(
            self.mode,
            OnenoteFormMode::CreatePage { .. } | OnenoteFormMode::AppendMarkdown { .. }
        )
    }

    pub fn select(&mut self, index: usize) {
        if index < self.field_count() {
            self.field = index;
        }
    }

    pub fn stage_inline_image(
        &mut self,
        bytes: Vec<u8>,
        mime_type: &str,
        file_name: Option<String>,
    ) {
        self.pending_preview =
            img_preview::decode_and_render_halfblocks(&bytes, 22, 4, (20, 22, 26)).ok();
        let temp_id = (self.pending_images.len() + 1).to_string();
        self.pending_images.push(InlineImageUpload {
            temp_id,
            mime_type: mime_type.to_string(),
            bytes,
            file_name,
        });
    }

    pub fn attach_inline_image(&mut self, img: InlineImageUpload) {
        self.stage_inline_image(img.bytes, &img.mime_type, img.file_name);
    }

    /// Returns `(draft_key, NoteDraftEntry)` using canonical keys across Esc-stash, quit, and conflict recovery.
    pub fn draft_entry_snapshot(&self) -> Option<(String, crate::config::NoteDraftEntry)> {
        let key = self.canonical_draft_key()?;
        match &self.mode {
            OnenoteFormMode::CreatePage { .. } => {
                if self.title.trim().is_empty()
                    && self.body.trim().is_empty()
                    && self.pending_images.is_empty()
                {
                    None
                } else {
                    Some((
                        key,
                        crate::config::NoteDraftEntry {
                            title: self.title.clone(),
                            body: self.body.clone(),
                            base_content: None,
                            inline_images: self.pending_images.clone(),
                        },
                    ))
                }
            }
            OnenoteFormMode::AppendMarkdown { .. } => {
                if self.body.trim().is_empty() && self.pending_images.is_empty() {
                    None
                } else {
                    Some((
                        key,
                        crate::config::NoteDraftEntry {
                            title: String::new(),
                            body: self.body.clone(),
                            base_content: None,
                            inline_images: self.pending_images.clone(),
                        },
                    ))
                }
            }
            OnenoteFormMode::EditBlock { base_content, .. } => {
                if self.body.trim().is_empty() || self.body == *base_content {
                    None
                } else {
                    Some((
                        key,
                        crate::config::NoteDraftEntry {
                            title: String::new(),
                            body: self.body.clone(),
                            base_content: Some(base_content.clone()),
                            ..Default::default()
                        },
                    ))
                }
            }
            _ => None,
        }
    }

    pub(super) fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.mode {
            OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. } => {
                (self.field == 0).then_some(&mut self.title)
            }
            OnenoteFormMode::CreatePage { .. } => match self.field {
                0 => Some(&mut self.title),
                1 => Some(&mut self.body),
                _ => None,
            },
            OnenoteFormMode::AppendMarkdown { .. } | OnenoteFormMode::EditBlock { .. } => {
                (self.field == 0).then_some(&mut self.body)
            }
        }
    }
}
