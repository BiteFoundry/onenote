//! Direct in-place OneNote canvas editor (`src/ui/inline_editor/`).
//!
//! Renders directly inside the Note Canvas pane (no modal popup) using `ComposerState`
//! for real 2D cursor navigation, UTF-8 / Korean IME hardware cursor placement,
//! Undo/Redo, clipboard paste, and debounced background Graph syncing.
//!
//! Defaults to **Full WYSIWYG Rendered** editing (`EditorMode::Rendered`): all lines —
//! including the active cursor line — render rich Markdown (headings, checkboxes, bullets,
//! blockquotes, horizontal rules, fenced code blocks, bold/italic/code/strike/links) with
//! exact hardware cursor projection `(cx, cy)` and ergonomic WYSIWYG navigation.
//! Press `Ctrl+M` or click `[Render]`/`[Live]`/`[Src]` to cycle through `Rendered`,
//! Obsidian-style `LivePreview`, and raw `Source` modes.

mod inline_parse;
mod input;
mod markdown;
mod render;

#[cfg(test)]
mod tests;

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use ratatui::layout::Rect;

use crate::{models::OnenotePageDetail, parser, ui::composer::ComposerState};

/// Debounce window before automatically flushing dirty inline edits to Microsoft Graph.
pub const INLINE_AUTOSAVE_DEBOUNCE_MS: u64 = 1_500;

/// Rendering mode for the in-place OneNote canvas editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMode {
    /// Full WYSIWYG rendered Markdown editing across all lines, including the active line.
    #[default]
    Rendered,
    /// Obsidian-style Line Live Preview: inactive lines render rich Markdown; active line exposes raw Markdown.
    LivePreview,
    /// Full raw Markdown source mode with syntax highlighting across all lines.
    Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineEditTarget {
    /// Edit the full page Markdown body directly in place.
    PageBody { base_markdown: String },
    /// Surgically edit a single Graph block when the page has embedded resources or multi-div regions.
    Block {
        element_id: String,
        block_index: usize,
        base_content: String,
    },
    /// Append new Markdown directly at the end of a page with resources/multi-div regions.
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSaveStatus {
    Saved,
    Editing,
    Syncing,
    Conflict(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineEditEvent {
    TextChanged,
    CursorChanged,
    ModeChanged,
    Ignored,
}

/// Layout cache key: `(text_gen, width, mode, cursor line, selection, theme)`. The cursor line
/// is `0` outside `LivePreview`, the only mode whose rows depend on which line is active.
type LayoutKey = (
    u64,
    usize,
    EditorMode,
    usize,
    Option<(usize, usize)>,
    bitefoundry_theme::ThemeTokens,
);

#[derive(Debug, Clone)]
pub struct OnenoteInlineEditor {
    pub page_key: String,
    pub page_title: String,
    pub target: InlineEditTarget,
    pub mode: EditorMode,
    pub composer: ComposerState,
    pub dirty: bool,
    pub dirty_since: Option<Instant>,
    pub saving: bool,
    /// Task id of the in-flight Graph save while `saving`.
    pub save_task: Option<u64>,
    pub save_status: InlineSaveStatus,
    pub last_editor_area: Rect,
    pub scroll_offset: usize,
    pub follow_cursor: bool,
    pub last_total_rows: usize,
    /// Last layout `draw()` built, shared with `handle_click()`.
    layout_cache: Option<(LayoutKey, Rc<render::EditorLayout>)>,
}

impl OnenoteInlineEditor {
    pub fn draft_key(&self) -> String {
        let page = urlencoding::encode(&self.page_key);
        match &self.target {
            InlineEditTarget::PageBody { .. } => format!("inline:{page}:body"),
            InlineEditTarget::Block { element_id, .. } => {
                format!("inline:{page}:block:{element_id}")
            }
            InlineEditTarget::Append => format!("inline:{page}:append"),
        }
    }

    /// Opens an in-place editor for `detail`.
    /// Prefers full-page Markdown editing when the page has no embedded media and supports
    /// safe body replacement; falls back to surgical block edit (or inline append) otherwise.
    pub fn open_for_page(detail: &OnenotePageDetail, preferred_block: Option<usize>) -> Self {
        let can_edit_full_body = detail.resources.is_empty()
            && (detail.body_markdown.trim().is_empty()
                || parser::build_replace_page_body_commands(detail, None, "__probe__").is_ok());

        let mut composer = ComposerState::new();
        let target = if can_edit_full_body {
            composer.load_text(&detail.body_markdown);
            if let Some(blk_idx) = preferred_block {
                if let Some(blk) = detail.blocks.get(blk_idx) {
                    let needle = parser::block_baseline_content(blk);
                    if !needle.trim().is_empty() {
                        if let Some(pos) = composer.text().find(needle.trim()) {
                            let target_end = pos + needle.trim().len();
                            // Position cursor at the end of the clicked block's line.
                            composer.set_cursor_byte(target_end);
                        }
                    }
                }
            }
            InlineEditTarget::PageBody {
                base_markdown: detail.body_markdown.clone(),
            }
        } else if let Some(blk_idx) = preferred_block {
            if let Some(blk) = detail.blocks.get(blk_idx) {
                if let Some(eid) = blk.element_id.clone() {
                    let base = parser::block_baseline_content(blk);
                    composer.load_text(&base);
                    InlineEditTarget::Block {
                        element_id: eid,
                        block_index: blk_idx,
                        base_content: base,
                    }
                } else {
                    InlineEditTarget::Append
                }
            } else {
                InlineEditTarget::Append
            }
        } else {
            InlineEditTarget::Append
        };

        Self {
            page_key: detail.summary.page_key.clone(),
            page_title: detail.summary.title.clone(),
            target,
            mode: EditorMode::Rendered,
            composer,
            dirty: false,
            dirty_since: None,
            saving: false,
            save_task: None,
            save_status: InlineSaveStatus::Saved,
            last_editor_area: Rect::default(),
            scroll_offset: 0,
            follow_cursor: true,
            last_total_rows: 0,
            layout_cache: None,
        }
    }

    /// Scrolls the inline editor viewport vertically without disturbing background reader scroll.
    pub fn handle_scroll(&mut self, delta: i32) {
        if delta < 0 {
            self.scroll_offset = self
                .scroll_offset
                .saturating_sub(delta.unsigned_abs() as usize);
        } else {
            self.scroll_offset = self.scroll_offset.saturating_add(delta as usize);
        }
        let height = self.last_editor_area.height as usize;
        if height > 0 && self.last_total_rows > 0 {
            let max_off = self.last_total_rows.saturating_sub(height);
            self.scroll_offset = self.scroll_offset.min(max_off);
        }
        self.follow_cursor = false;
    }

    /// Cycles editor mode: `Rendered` -> `LivePreview` -> `Source` -> `Rendered`.
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            EditorMode::Rendered => EditorMode::LivePreview,
            EditorMode::LivePreview => EditorMode::Source,
            EditorMode::Source => EditorMode::Rendered,
        };
    }

    pub fn should_autosave(&self, now: Instant) -> bool {
        self.next_autosave_deadline()
            .is_some_and(|deadline| deadline <= now)
    }

    pub fn has_unsaved_edits(&self) -> bool {
        self.dirty || self.saving
    }

    pub fn next_autosave_deadline(&self) -> Option<Instant> {
        if self.dirty && !self.saving && !matches!(self.save_status, InlineSaveStatus::Conflict(_))
        {
            self.dirty_since
                .map(|t| t + Duration::from_millis(INLINE_AUTOSAVE_DEBOUNCE_MS))
        } else {
            None
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        if !matches!(self.save_status, InlineSaveStatus::Conflict(_)) {
            self.dirty_since = Some(Instant::now());
            self.save_status = InlineSaveStatus::Editing;
        }
    }

    pub fn mark_syncing(&mut self) {
        self.saving = true;
        self.dirty = false;
        self.dirty_since = None;
        self.save_status = InlineSaveStatus::Syncing;
    }

    pub fn mark_saved(&mut self, new_baseline: Option<String>) {
        self.saving = false;
        if let Some(base) = new_baseline {
            match &mut self.target {
                InlineEditTarget::PageBody { base_markdown } => *base_markdown = base,
                InlineEditTarget::Block { base_content, .. } => *base_content = base,
                InlineEditTarget::Append => {}
            }
        }
        if !self.dirty {
            self.save_status = InlineSaveStatus::Saved;
        }
    }

    /// Rebases on a successful save of `submitted`. Returns `false` when an append's submitted
    /// prefix was edited during the save: that text stays here instead of being re-sent.
    pub fn finish_save(&mut self, detail: &OnenotePageDetail, submitted: &str) -> bool {
        let mut extends_submitted = true;
        let new_base = match &self.target {
            InlineEditTarget::PageBody { .. } => Some(detail.body_markdown.clone()),
            InlineEditTarget::Block { element_id, .. } => {
                parser::find_block_by_element_id(detail, element_id)
                    .map(parser::block_baseline_content)
            }
            InlineEditTarget::Append => {
                if !self.dirty {
                    self.composer.clear();
                } else if let Some(remaining) = self
                    .composer
                    .text()
                    .strip_prefix(submitted)
                    .map(str::to_owned)
                {
                    self.composer.load_text(&remaining);
                } else {
                    extends_submitted = false;
                }
                None
            }
        };
        self.mark_saved(new_base);
        extends_submitted
    }

    pub fn mark_conflict(&mut self, msg: String) {
        self.saving = false;
        self.dirty = true;
        self.dirty_since = None;
        self.save_status = InlineSaveStatus::Conflict(msg);
    }

    pub fn mark_error(&mut self, msg: String) {
        self.saving = false;
        self.dirty = true;
        self.dirty_since = None;
        self.save_status = InlineSaveStatus::Error(msg);
    }
}
