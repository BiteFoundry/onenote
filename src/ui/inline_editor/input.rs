use std::rc::Rc;

use crate::ui::{action::Action, composer, theme::Theme};

use super::{
    inline_parse::{
        all_line_contexts, expand_orphan_inline_delimiters, is_escapable_punctuation,
        line_context_for_cursor, rendered_block_prefix, rendered_line_content_glyphs,
        rendered_line_stops,
    },
    markdown::{is_horizontal_rule, FenceLineKind},
    render::{adjust_scroll_for_cursor, build_editor_layout},
    EditorMode, InlineEditEvent, OnenoteInlineEditor,
};

impl OnenoteInlineEditor {
    pub fn handle_action(&mut self, action: &Action) -> InlineEditEvent {
        let ev = self.handle_action_inner(action);
        if matches!(
            ev,
            InlineEditEvent::TextChanged | InlineEditEvent::CursorChanged
        ) {
            self.follow_cursor = true;
        }
        ev
    }

    fn handle_action_inner(&mut self, action: &Action) -> InlineEditEvent {
        match action {
            Action::InlineToggleMode => {
                self.toggle_mode();
                InlineEditEvent::ModeChanged
            }
            Action::Input(ch) => {
                if self.mode == EditorMode::Rendered && !self.composer.has_selection() {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                self.composer.insert_char(*ch);
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::Paste(text) => {
                if self.mode == EditorMode::Rendered && !self.composer.has_selection() {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                self.composer.insert_str(text);
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::PasteClipboard => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Ok(text) = cb.get_text() {
                        if !text.is_empty() {
                            if self.mode == EditorMode::Rendered && !self.composer.has_selection() {
                                self.snap_cursor_out_of_rendered_prefix();
                            }
                            self.composer.insert_str(&composer::normalize(&text));
                            self.mark_dirty();
                            return InlineEditEvent::TextChanged;
                        }
                    }
                }
                InlineEditEvent::Ignored
            }
            Action::InsertNewline | Action::Newline | Action::Activate => {
                if self.mode == EditorMode::Rendered && !self.composer.has_selection() {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                self.composer.newline();
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::Tab => {
                if self.mode == EditorMode::Rendered && !self.composer.has_selection() {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                self.composer.insert_str("  ");
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::Backspace => {
                if self.mode == EditorMode::Rendered {
                    self.rendered_backspace();
                } else {
                    self.composer.backspace();
                }
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::Delete => {
                if self.mode == EditorMode::Rendered {
                    self.rendered_delete_forward();
                } else {
                    self.composer.delete_forward();
                }
                self.mark_dirty();
                InlineEditEvent::TextChanged
            }
            Action::Undo => {
                if self.composer.undo() {
                    self.mark_dirty();
                    InlineEditEvent::TextChanged
                } else {
                    InlineEditEvent::Ignored
                }
            }
            Action::Redo => {
                if self.composer.redo() {
                    self.mark_dirty();
                    InlineEditEvent::TextChanged
                } else {
                    InlineEditEvent::Ignored
                }
            }
            Action::CursorLeft => {
                if self.mode == EditorMode::Rendered {
                    self.rendered_move_left();
                } else {
                    self.composer.move_left(false);
                }
                InlineEditEvent::CursorChanged
            }
            Action::CursorRight => {
                if self.mode == EditorMode::Rendered {
                    self.rendered_move_right();
                } else {
                    self.composer.move_right(false);
                }
                InlineEditEvent::CursorChanged
            }
            Action::CursorUp | Action::MoveUp => {
                self.composer.move_up(false);
                if self.mode == EditorMode::Rendered {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                InlineEditEvent::CursorChanged
            }
            Action::CursorDown | Action::MoveDown => {
                self.composer.move_down(false);
                if self.mode == EditorMode::Rendered {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                InlineEditEvent::CursorChanged
            }
            Action::CursorHome => {
                if self.mode == EditorMode::Rendered {
                    self.rendered_move_home();
                } else {
                    self.composer.move_home(false);
                }
                InlineEditEvent::CursorChanged
            }
            Action::CursorEnd => {
                self.composer.move_end(false);
                InlineEditEvent::CursorChanged
            }
            Action::PageUp => {
                for _ in 0..8 {
                    self.composer.move_up(false);
                }
                if self.mode == EditorMode::Rendered {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                InlineEditEvent::CursorChanged
            }
            Action::PageDown => {
                for _ in 0..8 {
                    self.composer.move_down(false);
                }
                if self.mode == EditorMode::Rendered {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                InlineEditEvent::CursorChanged
            }
            Action::ScrollTop => {
                self.composer.move_doc_start(false);
                if self.mode == EditorMode::Rendered {
                    self.snap_cursor_out_of_rendered_prefix();
                }
                InlineEditEvent::CursorChanged
            }
            Action::ScrollBottom => {
                self.composer.move_doc_end(false);
                InlineEditEvent::CursorChanged
            }
            _ => InlineEditEvent::Ignored,
        }
    }

    fn snap_cursor_out_of_rendered_prefix(&mut self) {
        let cursor = self.composer.cursor();
        let contexts = all_line_contexts(self.composer.text());
        let ctx = line_context_for_cursor(&contexts, cursor);
        if let Some((_, content_rel)) = rendered_block_prefix(ctx.raw, ctx.fence_kind) {
            let content_start = ctx.line_start + content_rel;
            if cursor < content_start {
                self.composer.set_cursor_byte(content_start);
            }
        }
    }

    fn rendered_move_home(&mut self) {
        let cursor = self.composer.cursor();
        let contexts = all_line_contexts(self.composer.text());
        let ctx = line_context_for_cursor(&contexts, cursor);
        if let Some((_, content_rel)) = rendered_block_prefix(ctx.raw, ctx.fence_kind) {
            self.composer.set_cursor_byte(ctx.line_start + content_rel);
        } else {
            self.composer.move_home(false);
        }
    }

    fn rendered_move_left(&mut self) {
        if self.composer.has_selection() {
            self.composer.move_left(false);
            self.snap_cursor_out_of_rendered_prefix();
            return;
        }
        let cursor = self.composer.cursor();
        let contexts = all_line_contexts(self.composer.text());
        let ctx = line_context_for_cursor(&contexts, cursor);
        let stops = rendered_line_stops(ctx);
        let idx = stops.partition_point(|&b| b < cursor);
        if idx > 0 {
            self.composer.set_cursor_byte(stops[idx - 1]);
        } else if ctx.line_idx > 0 {
            let prev_end = contexts[ctx.line_idx - 1].line_end;
            self.composer.set_cursor_byte(prev_end);
        } else if let Some(&first_stop) = stops.first() {
            self.composer.set_cursor_byte(first_stop);
        }
    }

    fn rendered_move_right(&mut self) {
        if self.composer.has_selection() {
            self.composer.move_right(false);
            self.snap_cursor_out_of_rendered_prefix();
            return;
        }
        let cursor = self.composer.cursor();
        let contexts = all_line_contexts(self.composer.text());
        let ctx = line_context_for_cursor(&contexts, cursor);
        let stops = rendered_line_stops(ctx);
        let idx = stops.partition_point(|&b| b < cursor);
        if idx + 1 < stops.len() {
            self.composer.set_cursor_byte(stops[idx + 1]);
        } else if ctx.line_idx + 1 < contexts.len() {
            let next_stops = rendered_line_stops(&contexts[ctx.line_idx + 1]);
            let target = next_stops
                .first()
                .copied()
                .unwrap_or(contexts[ctx.line_idx + 1].line_start);
            self.composer.set_cursor_byte(target);
        } else {
            self.composer.set_cursor_byte(ctx.line_end);
        }
    }

    fn rendered_backspace(&mut self) {
        if self.composer.delete_selection() {
            self.cleanup_orphan_inline_delimiters();
            return;
        }
        let cursor = self.composer.cursor();
        if cursor == 0 {
            return;
        }
        let (action_range, fallback_raw) = {
            let text = self.composer.text();
            let contexts = all_line_contexts(text);
            let ctx = line_context_for_cursor(&contexts, cursor);
            if !matches!(ctx.fence_kind, FenceLineKind::None) || is_horizontal_rule(ctx.raw) {
                (None, true)
            } else {
                let prefix = rendered_block_prefix(ctx.raw, ctx.fence_kind);
                let content_glyphs = rendered_line_content_glyphs(ctx);
                let prev_glyph = content_glyphs.iter().rev().find(|g| g.src_byte < cursor);

                if let Some(prev_glyph) = prev_glyph {
                    let prev_byte = prev_glyph.src_byte;
                    let ch_len = text[prev_byte..].chars().next().map_or(1, char::len_utf8);
                    let mut del_start = prev_byte;
                    let mut del_end = prev_byte + ch_len;
                    // If deleting an escaped punctuation char whose leading `\` is hidden, remove `\` too.
                    if del_start > ctx.line_start
                        && text.as_bytes()[del_start - 1] == b'\\'
                        && is_escapable_punctuation(text.as_bytes()[del_start])
                        && !content_glyphs.iter().any(|g| g.src_byte == del_start - 1)
                    {
                        del_start -= 1;
                    }
                    let (exp_start, exp_end) = expand_orphan_inline_delimiters(
                        text,
                        ctx.line_start,
                        ctx.line_end,
                        del_start,
                        del_end,
                    );
                    del_start = exp_start;
                    del_end = exp_end;
                    (Some(del_start..del_end), false)
                } else if let Some((del_start_rel, content_rel)) = prefix {
                    (
                        Some((ctx.line_start + del_start_rel)..(ctx.line_start + content_rel)),
                        false,
                    )
                } else if ctx.line_start > 0 {
                    (Some((ctx.line_start - 1)..ctx.line_start), false)
                } else {
                    (None, false)
                }
            }
        };

        if fallback_raw {
            self.composer.backspace();
        } else if let Some(range) = action_range {
            self.composer.delete_byte_range(range);
        }
    }

    fn rendered_delete_forward(&mut self) {
        if self.composer.delete_selection() {
            self.cleanup_orphan_inline_delimiters();
            return;
        }
        let cursor = self.composer.cursor();
        if cursor >= self.composer.text().len() {
            return;
        }
        let (action_range, fallback_raw) = {
            let text = self.composer.text();
            let contexts = all_line_contexts(text);
            let ctx = line_context_for_cursor(&contexts, cursor);
            if !matches!(ctx.fence_kind, FenceLineKind::None) || is_horizontal_rule(ctx.raw) {
                (None, true)
            } else {
                let content_glyphs = rendered_line_content_glyphs(ctx);
                let next_glyph = content_glyphs.iter().find(|g| g.src_byte >= cursor);
                if let Some(ng) = next_glyph {
                    let del_start = ng.src_byte;
                    let ch_len = text[del_start..].chars().next().map_or(1, char::len_utf8);
                    let del_end = del_start + ch_len;
                    let mut adj_start = del_start;
                    if adj_start > ctx.line_start
                        && text.as_bytes()[adj_start - 1] == b'\\'
                        && is_escapable_punctuation(text.as_bytes()[adj_start])
                        && !content_glyphs.iter().any(|g| g.src_byte == adj_start - 1)
                    {
                        adj_start -= 1;
                    }
                    let (exp_start, exp_end) = expand_orphan_inline_delimiters(
                        text,
                        ctx.line_start,
                        ctx.line_end,
                        adj_start,
                        del_end,
                    );
                    (Some(exp_start..exp_end), false)
                } else if ctx.line_end < text.len() {
                    (Some(ctx.line_end..(ctx.line_end + 1)), false)
                } else {
                    (None, false)
                }
            }
        };

        if fallback_raw {
            self.composer.delete_forward();
        } else if let Some(range) = action_range {
            self.composer.delete_byte_range(range);
        }
    }

    fn cleanup_orphan_inline_delimiters(&mut self) {
        let cursor = self.composer.cursor();
        let range = {
            let text = self.composer.text();
            let contexts = all_line_contexts(text);
            let ctx = line_context_for_cursor(&contexts, cursor);
            if !matches!(ctx.fence_kind, FenceLineKind::None) {
                None
            } else {
                let (s, e) = expand_orphan_inline_delimiters(
                    text,
                    ctx.line_start,
                    ctx.line_end,
                    cursor,
                    cursor,
                );
                (s < e).then_some(s..e)
            }
        };
        if let Some(r) = range {
            self.composer.delete_byte_range(r);
        }
    }

    /// Places the composer cursor accurately at the logical line & byte offset matching a
    /// mouse click inside `last_editor_area` (works across `Rendered`, `LivePreview`, and `Source`).
    pub fn handle_click(&mut self, col: u16, row: u16) -> bool {
        let area = self.last_editor_area;
        if area.width == 0
            || area.height == 0
            || col < area.x
            || col >= area.right()
            || row < area.y
            || row >= area.bottom()
        {
            return false;
        }
        if self.composer.text().is_empty() {
            self.composer.set_cursor_byte(0);
            return true;
        }

        let body_w = (area.width as usize).max(1);
        // Map the click onto the rows `draw()` rendered; rebuild only if the text changed since.
        let layout = match &self.layout_cache {
            Some((key, cached)) if key.0 == self.composer.text_gen() => Rc::clone(cached),
            _ => Rc::new(build_editor_layout(
                self.composer.text(),
                body_w,
                self.composer.cursor(),
                self.mode,
                None,
                &Theme::default(),
            )),
        };
        let height = area.height as usize;
        let max_off = layout.rows.len().saturating_sub(height);
        let offset = if self.follow_cursor {
            adjust_scroll_for_cursor(
                self.scroll_offset,
                layout.cursor_at(self.composer.cursor()).0,
                height,
                layout.rows.len(),
            )
        } else {
            self.scroll_offset.min(max_off)
        };
        let target_vis_row = offset + (row - area.y) as usize;
        let target_col = (col - area.x) as usize;

        if let Some(vrow) = layout.rows.get(target_vis_row) {
            let pos = vrow.byte_offset_for_col(target_col);
            self.composer.set_cursor_byte(pos);
            if self.mode == EditorMode::Rendered {
                self.snap_cursor_out_of_rendered_prefix();
            }
            self.follow_cursor = true;
            return true;
        }
        self.composer.move_doc_end(false);
        self.follow_cursor = true;
        true
    }
}
