use std::rc::Rc;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ui::{
    composer,
    hitmap::{ButtonId, HitMap, HitTarget},
    nav_pane::ONENOTE_PURPLE,
    theme::Theme,
};

use super::{
    inline_parse::rendered_block_prefix,
    markdown::{build_logical_line_glyphs, is_closing_fence, parse_opening_fence, FenceLineKind},
    EditorMode, InlineEditTarget, InlineSaveStatus, LayoutKey, OnenoteInlineEditor,
};

impl OnenoteInlineEditor {
    /// Renders the in-place canvas editor into `area` and returns the hardware cursor `(x, y)`.
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        hitmap: &mut HitMap,
    ) -> Option<(u16, u16)> {
        if area.width == 0 || area.height < 2 {
            return None;
        }
        let mode_label = match &self.target {
            InlineEditTarget::PageBody { .. } => "Direct Edit".to_string(),
            InlineEditTarget::Block { block_index, .. } => {
                format!("Block #{}", block_index + 1)
            }
            InlineEditTarget::Append => "Quick Append".to_string(),
        };
        let (status_text, status_color) = match &self.save_status {
            InlineSaveStatus::Saved => ("✓ Saved", theme.success),
            InlineSaveStatus::Editing => ("● Editing", theme.warning),
            InlineSaveStatus::Syncing => ("⟳ Syncing...", theme.accent_soft),
            InlineSaveStatus::Conflict(_) => ("⚠ Conflict", theme.error),
            InlineSaveStatus::Error(_) => ("⚠ Save error", theme.error),
        };
        let (ln, col) = self.composer.cursor_line_col_1based();
        let bg = theme.bg_header;

        let (mode_pill, mode_pill_color) = match self.mode {
            EditorMode::Rendered => (" [Render] ", theme.accent),
            EditorMode::LivePreview => (" [Live] ", theme.accent_soft),
            EditorMode::Source => (" [Src] ", theme.warning),
        };
        let mode_pill = if area.width >= 70 { mode_pill } else { "" };
        let save_btn = if area.width >= 90 {
            " [Ctrl+S Save] "
        } else {
            ""
        };
        let done_btn = " [✓ Esc Done] ";
        let key_hints = if area.width >= 90 {
            " · Ctrl+M Mode · Ctrl+E $EDITOR"
        } else {
            ""
        };
        let right_w = (UnicodeWidthStr::width(mode_pill)
            + UnicodeWidthStr::width(save_btn)
            + UnicodeWidthStr::width(done_btn)) as u16;
        let left_w = area.width.saturating_sub(right_w);

        let left_line = Line::from(vec![
            Span::styled(
                format!(" ✎ {mode_label} "),
                Style::default()
                    .bg(ONENOTE_PURPLE)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                status_text,
                Style::default()
                    .bg(bg)
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · Ln {ln}, Col {col}{key_hints} "),
                Style::default().bg(bg).fg(theme.fg_muted),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(left_line).style(Style::default().bg(bg)),
            Rect::new(area.x, area.y, left_w, 1),
        );

        let mut rx = area.x.saturating_add(left_w);
        let mode_w =
            (UnicodeWidthStr::width(mode_pill) as u16).min(area.right().saturating_sub(rx));
        if mode_w > 0 {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    mode_pill,
                    Style::default()
                        .bg(bg)
                        .fg(mode_pill_color)
                        .add_modifier(Modifier::BOLD),
                )),
                Rect::new(rx, area.y, mode_w, 1),
            );
            hitmap.add_line(
                rx,
                area.y,
                mode_w,
                HitTarget::Button(ButtonId::InlineToggleMode),
            );
            rx = rx.saturating_add(mode_w);
        }
        let save_w = (UnicodeWidthStr::width(save_btn) as u16).min(area.right().saturating_sub(rx));
        if save_w > 0 {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    save_btn,
                    Style::default()
                        .bg(bg)
                        .fg(ONENOTE_PURPLE)
                        .add_modifier(Modifier::BOLD),
                )),
                Rect::new(rx, area.y, save_w, 1),
            );
            hitmap.add_line(rx, area.y, save_w, HitTarget::Button(ButtonId::InlineSave));
            rx = rx.saturating_add(save_w);
        }
        let done_w = (UnicodeWidthStr::width(done_btn) as u16).min(area.right().saturating_sub(rx));
        if done_w > 0 {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    done_btn,
                    Style::default()
                        .bg(bg)
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                )),
                Rect::new(rx, area.y, done_w, 1),
            );
            hitmap.add_line(rx, area.y, done_w, HitTarget::Button(ButtonId::InlineDone));
        }

        // Row 1: Page title header line
        let mut content_y = area.y.saturating_add(1);
        if area.height >= 4 {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    crate::ui::chrome::truncate_width(&self.page_title, area.width as usize),
                    Style::default()
                        .fg(ONENOTE_PURPLE)
                        .add_modifier(Modifier::BOLD),
                ))),
                Rect::new(area.x, content_y, area.width, 1),
            );
            content_y = content_y.saturating_add(1);
        }

        let editor_h = area.bottom().saturating_sub(content_y);
        if editor_h == 0 {
            return None;
        }
        let editor_area = Rect::new(area.x, content_y, area.width, editor_h);
        self.last_editor_area = editor_area;
        hitmap.add(editor_area, HitTarget::InlineEditorBody);

        let body_width = (editor_area.width as usize).max(1);
        self.composer.last_inner_width = body_width.min(u16::MAX as usize) as u16;
        let surface_style = Style::default().bg(theme.bg_canvas).fg(theme.fg_primary);

        if self.composer.text().is_empty() {
            let placeholder = match self.target {
                InlineEditTarget::Append => {
                    "Type Markdown to append (- [ ] todo, ## heading, **bold**)... (Ctrl+S save, Esc done)"
                }
                _ => "Start typing your note... (Markdown supported · Ctrl+M mode · Ctrl+S save · Esc done)",
            };
            let placeholder_line = Line::from(Span::styled(
                composer::truncate_display(placeholder, body_width),
                theme.muted_style().add_modifier(Modifier::ITALIC),
            ));
            frame.render_widget(
                Paragraph::new(vec![placeholder_line]).style(surface_style),
                editor_area,
            );
            return Some((editor_area.x, editor_area.y));
        }

        let key: LayoutKey = (
            self.composer.text_gen(),
            body_width,
            self.mode,
            if self.mode == EditorMode::LivePreview {
                ln
            } else {
                0
            },
            self.composer.selection_range(),
            theme.to_tokens(),
        );
        let layout = match &self.layout_cache {
            Some((cached_key, cached)) if *cached_key == key => Rc::clone(cached),
            _ => {
                let built = Rc::new(build_editor_layout(
                    self.composer.text(),
                    body_width,
                    self.composer.cursor(),
                    self.mode,
                    key.4,
                    theme,
                ));
                self.layout_cache = Some((key, Rc::clone(&built)));
                built
            }
        };
        let (cursor_row, cursor_col) = layout.cursor_at(self.composer.cursor());
        let height = editor_area.height as usize;
        let total_rows = layout.rows.len();
        self.last_total_rows = total_rows;
        let max_off = total_rows.saturating_sub(height);
        let offset = if self.follow_cursor {
            adjust_scroll_for_cursor(self.scroll_offset, cursor_row, height, total_rows)
        } else {
            self.scroll_offset.min(max_off)
        };
        self.scroll_offset = offset;

        let visible_lines: Vec<Line<'static>> = layout
            .rows
            .iter()
            .skip(offset)
            .take(height)
            .map(|r| r.line.clone())
            .collect();
        frame.render_widget(
            Paragraph::new(visible_lines).style(surface_style),
            editor_area,
        );

        if total_rows > height && editor_area.width >= 3 {
            let track = Rect::new(
                editor_area.right().saturating_sub(1),
                editor_area.y,
                1,
                editor_area.height,
            );
            let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(track, total_rows, height, offset);
            hitmap.add(
                track,
                HitTarget::Scrollbar {
                    id: crate::ui::hitmap::ScrollbarId::Canvas,
                    geom,
                },
            );
        }

        if cursor_row < offset || cursor_row >= offset.saturating_add(height) {
            return None;
        }
        let cursor_y = editor_area
            .y
            .saturating_add(cursor_row.saturating_sub(offset) as u16)
            .min(editor_area.bottom().saturating_sub(1));
        let cursor_x = editor_area
            .x
            .saturating_add(cursor_col as u16)
            .min(editor_area.right().saturating_sub(1));
        Some((cursor_x, cursor_y))
    }
}

// ---------------------------------------------------------------------------
// Line Live Preview & Source Syntax-Highlighted Layout Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct CellMap {
    col_start: usize,
    col_width: usize,
    pub(super) src_byte: usize,
    /// Source glyph the cursor may land on (not a rendered prefix or wrap continuation).
    cursor_stop: bool,
}

#[derive(Debug, Clone)]
pub(super) struct VisualRow {
    line: Line<'static>,
    cells: Vec<CellMap>,
    src_start: usize,
    src_end: usize,
}

impl VisualRow {
    pub(super) fn byte_offset_for_col(&self, target_col: usize) -> usize {
        if self.cells.is_empty() {
            return self.src_start;
        }
        for cell in &self.cells {
            if target_col < cell.col_start + cell.col_width {
                return cell.src_byte;
            }
        }
        self.src_end
    }
}

#[derive(Debug)]
pub(super) struct EditorLayout {
    pub(super) rows: Vec<VisualRow>,
    /// Per logical line: `(first row, line end byte, cursor floor)`. The floor is set when the
    /// line keeps its delimiters hidden while active and holds its first content byte.
    lines: Vec<(usize, usize, Option<usize>)>,
}

impl EditorLayout {
    /// Projects byte offset `cursor` onto its visual `(row, col)` without rebuilding the
    /// layout, so cached rows never freeze the hardware cursor.
    pub(super) fn cursor_at(&self, cursor: usize) -> (usize, usize) {
        let line = self.lines.partition_point(|&(_, end, _)| end < cursor);
        let (first, _, floor) = self.lines[line];
        let last = self
            .lines
            .get(line + 1)
            .map_or(self.rows.len(), |&(next, _, _)| next);
        let target = floor.map_or(cursor, |f| cursor.max(f));
        for (idx, row) in self.rows[first..last].iter().enumerate() {
            let hit = row.cells.iter().find(|c| {
                c.cursor_stop
                    && if floor.is_some() {
                        c.src_byte >= target
                    } else {
                        c.src_byte == target
                    }
            });
            if let Some(cell) = hit {
                return (first + idx, cell.col_start);
            }
        }
        let end_col = self.rows[last - 1]
            .cells
            .last()
            .map_or(0, |c| c.col_start + c.col_width);
        (last - 1, end_col)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum GlyphText {
    Char(char),
    Tab,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Glyph {
    text: GlyphText,
    pub(super) width: usize,
    style: Style,
    pub(super) src_byte: usize,
    pub(super) synthetic: bool,
}

impl Glyph {
    pub(super) fn from_source_char(ch: char, style: Style, src_byte: usize) -> Self {
        if ch == '\t' {
            Self {
                text: GlyphText::Tab,
                width: 4,
                style,
                src_byte,
                synthetic: false,
            }
        } else {
            Self {
                text: GlyphText::Char(ch),
                width: UnicodeWidthChar::width(ch).unwrap_or(0),
                style,
                src_byte,
                synthetic: false,
            }
        }
    }

    pub(super) fn synthetic(ch: char, style: Style, src_byte: usize) -> Self {
        Self {
            text: GlyphText::Char(ch),
            width: UnicodeWidthChar::width(ch).unwrap_or(0),
            style,
            src_byte,
            synthetic: true,
        }
    }

    pub(super) fn push_to(&self, out: &mut String) {
        match self.text {
            GlyphText::Char(ch) => out.push(ch),
            GlyphText::Tab => out.push_str("    "),
        }
    }
}

pub(super) fn adjust_scroll_for_cursor(
    current: usize,
    cursor_row: usize,
    viewport_h: usize,
    total_rows: usize,
) -> usize {
    if viewport_h == 0 || total_rows <= viewport_h {
        return 0;
    }
    let max_off = total_rows.saturating_sub(viewport_h);
    let mut offset = current.min(max_off);
    if cursor_row < offset {
        offset = cursor_row;
    } else if cursor_row >= offset + viewport_h {
        offset = cursor_row + 1 - viewport_h;
    }
    offset.min(max_off)
}

pub(super) fn logical_line_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            ranges.push((start, idx));
            start = idx + 1;
        }
    }
    ranges.push((start, text.len()));
    ranges
}

pub(super) fn build_editor_layout(
    text: &str,
    body_width: usize,
    cursor: usize,
    mode: EditorMode,
    selection: Option<(usize, usize)>,
    theme: &Theme,
) -> EditorLayout {
    let width = body_width.max(1);
    let cursor = cursor.min(text.len());
    let ranges = logical_line_ranges(text);

    let mut rows: Vec<VisualRow> = Vec::with_capacity(ranges.len());
    let mut lines = Vec::with_capacity(ranges.len());
    let mut fence_state: Option<(char, usize)> = None;

    for (line_start, line_end) in ranges {
        let raw = &text[line_start..line_end];
        let is_active = cursor >= line_start && cursor <= line_end;
        let has_overlapping_selection =
            selection.is_some_and(|(s, e)| s < e && s < line_end && e > line_start);
        let hide_delimiters = match mode {
            EditorMode::Rendered => !has_overlapping_selection,
            EditorMode::LivePreview => !is_active,
            EditorMode::Source => false,
        };

        // Track fenced code block state across logical lines regardless of active status.
        let fence_kind = if let Some((fch, flen)) = fence_state {
            if is_closing_fence(raw, fch, flen) {
                fence_state = None;
                FenceLineKind::Close
            } else {
                FenceLineKind::Body
            }
        } else if let Some((fch, flen, lang)) = parse_opening_fence(raw) {
            fence_state = Some((fch, flen));
            FenceLineKind::Open(lang)
        } else {
            FenceLineKind::None
        };

        let mut glyphs: Vec<Glyph> = Vec::with_capacity(raw.len());
        let mut cont_prefix: Vec<Glyph> = Vec::new();

        build_logical_line_glyphs(
            raw,
            line_start,
            width,
            fence_kind,
            hide_delimiters,
            theme,
            &mut glyphs,
            &mut cont_prefix,
        );

        // Apply active text selection highlight (preserves foreground syntax colors).
        if let Some((sel_start, sel_end)) = selection {
            let sel_style = theme.selection();
            for g in &mut glyphs {
                if g.src_byte >= sel_start && g.src_byte < sel_end {
                    g.style = g.style.patch(sel_style);
                }
            }
        }

        // In Rendered mode (delimiters stay hidden on the active line), a cursor before/inside a
        // leading block prefix (`# `, `- [ ] `, `- `, `> `) projects right after the rendered
        // prefix (`☐ `, `• `, `┃ `, or col 0 for headings).
        let cursor_floor =
            (mode == EditorMode::Rendered && !has_overlapping_selection).then(|| {
                rendered_block_prefix(raw, fence_kind)
                    .map_or(line_start, |(_, rel)| line_start + rel)
            });
        lines.push((rows.len(), line_end, cursor_floor));

        // Soft-wrap glyphs into VisualRows while computing exact cursor (row, col) on the active line.
        let cont_w: usize = cont_prefix.iter().map(|g| g.width).sum();
        let use_cont = hide_delimiters && !cont_prefix.is_empty() && cont_w < width;

        let mut col = 0usize;
        let mut row_glyphs: Vec<Glyph> = Vec::new();
        let mut row_cells: Vec<CellMap> = Vec::new();
        let mut row_src_start = line_start;

        for g in glyphs {
            if col > 0 && col + g.width > width {
                rows.push(VisualRow {
                    line: glyphs_to_line(&row_glyphs),
                    cells: std::mem::take(&mut row_cells),
                    src_start: row_src_start,
                    src_end: g.src_byte,
                });
                row_glyphs.clear();
                col = 0;
                row_src_start = g.src_byte;

                if use_cont {
                    for cg in &cont_prefix {
                        let mapped = Glyph {
                            src_byte: row_src_start,
                            ..*cg
                        };
                        row_cells.push(CellMap {
                            col_start: col,
                            col_width: mapped.width,
                            src_byte: mapped.src_byte,
                            cursor_stop: false,
                        });
                        col += mapped.width;
                        row_glyphs.push(mapped);
                    }
                }
            }

            row_cells.push(CellMap {
                col_start: col,
                col_width: g.width,
                src_byte: g.src_byte,
                cursor_stop: !g.synthetic,
            });
            col += g.width;
            row_glyphs.push(g);
        }

        rows.push(VisualRow {
            line: glyphs_to_line(&row_glyphs),
            cells: row_cells,
            src_start: row_src_start,
            src_end: line_end,
        });
    }

    EditorLayout { rows, lines }
}

fn glyphs_to_line(glyphs: &[Glyph]) -> Line<'static> {
    if glyphs.is_empty() {
        return Line::from("");
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_style = glyphs[0].style;
    let mut buf = String::new();
    for g in glyphs {
        if g.style != cur_style && !buf.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut buf), cur_style));
            cur_style = g.style;
        }
        g.push_to(&mut buf);
    }
    if !buf.is_empty() {
        spans.push(Span::styled(buf, cur_style));
    }
    Line::from(spans)
}
