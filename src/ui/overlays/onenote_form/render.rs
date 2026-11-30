use bitefoundry_html::layout::{windowed_single_line_input, wrap_styled_spans, WrapPrefix};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

use crate::ui::{
    app::UiState,
    hitmap::{ButtonId, HitMap, HitTarget},
    nav_pane::ONENOTE_PURPLE,
    overlays::centered_rect,
};

use super::{OnenoteFormMode, OnenoteFormOverlay};

impl OnenoteFormOverlay {
    fn header_title(&self) -> String {
        match &self.mode {
            OnenoteFormMode::CreateNotebook => {
                " New Notebook · Enter Create · Esc Close ".to_string()
            }
            OnenoteFormMode::CreateSection { notebook_name, .. } => {
                format!(" New Section ({notebook_name}) · Enter Create · Esc Close ")
            }
            OnenoteFormMode::CreatePage {
                section_name,
                level,
                ..
            } => {
                let kind = if *level > 0 {
                    "New Subpage"
                } else {
                    "New Page"
                };
                format!(
                    " {kind} ({section_name}) · Tab Next · Ctrl+S Save · Ctrl+V Image · Ctrl+F File · Esc Close "
                )
            }
            OnenoteFormMode::AppendMarkdown { page_title, .. } => {
                format!(
                    " Append Block ({page_title}) · Ctrl+S Save · Ctrl+V Image · Ctrl+F File · Esc Close "
                )
            }
            OnenoteFormMode::EditBlock {
                page_title,
                block_index,
                ..
            } => {
                format!(
                    " Edit Block #{} ({page_title}) · Ctrl+S Save · Ctrl+E Editor · Esc Close ",
                    block_index + 1
                )
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, ui: &UiState, hitmap: &mut HitMap) {
        let theme = &ui.theme;
        hitmap.add(area, HitTarget::OverlayBackdrop);
        let is_compact = matches!(
            self.mode,
            OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. }
        );
        let modal_w = if is_compact {
            area.width.saturating_sub(8).min(64)
        } else {
            area.width.saturating_sub(6).min(86)
        };
        let modal_h = if is_compact {
            8
        } else {
            area.height.saturating_sub(4).min(24)
        };

        let rect = centered_rect(area, modal_w, modal_h);
        bitefoundry_tui_chrome::clear_box_area(frame.buffer_mut(), rect);
        hitmap.add(rect, HitTarget::OverlayBody);

        let title = self.header_title();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Line::from(Span::styled(
                crate::ui::chrome::truncate_width(&title, rect.width.saturating_sub(2) as usize),
                Style::default()
                    .fg(ONENOTE_PURPLE)
                    .add_modifier(Modifier::BOLD),
            )))
            .border_style(Style::default().fg(ONENOTE_PURPLE));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        if inner.width == 0 || inner.height < 4 {
            return;
        }

        let active_label_style = Style::default()
            .fg(ONENOTE_PURPLE)
            .add_modifier(Modifier::BOLD);
        let btn_field = self.button_field_index();
        let mut y = inner.y;

        match &self.mode {
            OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. } => {
                let prompt = if matches!(self.mode, OnenoteFormMode::CreateNotebook) {
                    "Notebook name: "
                } else {
                    "Section name:  "
                };
                let line = build_single_line_input(
                    prompt,
                    &self.title,
                    self.field == 0,
                    inner.width as usize,
                    active_label_style,
                    theme.muted_style(),
                );
                frame.render_widget(Paragraph::new(line), Rect::new(inner.x, y, inner.width, 1));
                hitmap.add_line(inner.x, y, inner.width, HitTarget::OverlayItem { index: 0 });
                y = y.saturating_add(2);
            }
            OnenoteFormMode::CreatePage { level, .. } => {
                let badge = if *level > 0 {
                    "Subpage title: "
                } else {
                    "Page title: "
                };
                let line = build_single_line_input(
                    badge,
                    &self.title,
                    self.field == 0,
                    inner.width as usize,
                    active_label_style,
                    theme.muted_style(),
                );
                frame.render_widget(Paragraph::new(line), Rect::new(inner.x, y, inner.width, 1));
                hitmap.add_line(inner.x, y, inner.width, HitTarget::OverlayItem { index: 0 });
                y = y.saturating_add(1);

                self.draw_markdown_editor_box(frame, inner, &mut y, 1, ui, hitmap);
            }
            OnenoteFormMode::AppendMarkdown { .. } | OnenoteFormMode::EditBlock { .. } => {
                self.draw_markdown_editor_box(frame, inner, &mut y, 0, ui, hitmap);
            }
        }

        // Error or helper hint line above buttons
        let footer_y = inner.y + inner.height.saturating_sub(1);
        if footer_y > y {
            let status_y = footer_y.saturating_sub(1);
            if let Some(err) = &self.error {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        crate::ui::chrome::truncate_width(err, inner.width as usize),
                        Style::default().fg(theme.error),
                    )),
                    Rect::new(inner.x, status_y, inner.width, 1),
                );
            } else if !self.pending_images.is_empty() {
                let img_note = format!(
                    "[IMG] {} image(s) staged for inline upload (Ctrl+V paste · Ctrl+F attach)",
                    self.pending_images.len()
                );
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        crate::ui::chrome::truncate_width(&img_note, inner.width as usize),
                        Style::default().fg(ONENOTE_PURPLE),
                    )),
                    Rect::new(inner.x, status_y, inner.width, 1),
                );
            }
        }

        // Submit / Cancel buttons
        let submit_label = match self.mode {
            OnenoteFormMode::CreateNotebook | OnenoteFormMode::CreateSection { .. } => {
                " [ Create ] "
            }
            OnenoteFormMode::CreatePage { .. } => " [ Create Page (Ctrl+S) ] ",
            OnenoteFormMode::AppendMarkdown { .. } => " [ Append Block (Ctrl+S) ] ",
            OnenoteFormMode::EditBlock { .. } => " [ Save Edit (Ctrl+S) ] ",
        };
        let cancel_label = " [ Cancel (Esc) ] ";
        let submit_selected = self.field == btn_field && self.button_idx == 0;
        let cancel_selected = self.field == btn_field && self.button_idx == 1;

        let submit_style = if submit_selected {
            Style::default()
                .fg(Color::White)
                .bg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD)
        };
        let cancel_style = if cancel_selected {
            theme.selection()
        } else {
            theme.muted_style()
        };

        let btn_line = Line::from(vec![
            Span::styled(submit_label, submit_style),
            Span::raw("  "),
            Span::styled(cancel_label, cancel_style),
        ]);
        frame.render_widget(
            Paragraph::new(btn_line),
            Rect::new(inner.x, footer_y, inner.width, 1),
        );
        let submit_w = (UnicodeWidthStr::width(submit_label) as u16).min(inner.width);
        if submit_w > 0 {
            hitmap.add_line(
                inner.x,
                footer_y,
                submit_w,
                HitTarget::Button(ButtonId::FormSubmit),
            );
        }
        let cancel_x = inner.x.saturating_add(submit_w + 2);
        if cancel_x < inner.right() {
            let cancel_w = (UnicodeWidthStr::width(cancel_label) as u16)
                .min(inner.right().saturating_sub(cancel_x));
            if cancel_w > 0 {
                hitmap.add_line(
                    cancel_x,
                    footer_y,
                    cancel_w,
                    HitTarget::Button(ButtonId::FormCancel),
                );
            }
        }
    }

    fn draw_markdown_editor_box(
        &mut self,
        frame: &mut Frame,
        inner: Rect,
        y: &mut u16,
        body_field_idx: usize,
        ui: &UiState,
        hitmap: &mut HitMap,
    ) {
        let theme = &ui.theme;
        let focused = self.field == body_field_idx;
        let hint = if self.supports_images() {
            "Markdown body (- [ ] todo, ## heading, | table |, Ctrl+V image, Ctrl+F file, Ctrl+E $EDITOR):"
        } else {
            "Edit block Markdown (- [ ] todo, ## heading, **bold**, `code`, Ctrl+E $EDITOR):"
        };
        let label_style = if focused {
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.muted_style()
        };
        if *y < inner.y + inner.height.saturating_sub(2) {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    crate::ui::chrome::truncate_width(hint, inner.width as usize),
                    label_style,
                )),
                Rect::new(inner.x, *y, inner.width, 1),
            );
            *y = y.saturating_add(1);
        }

        let preview_h = self
            .pending_preview
            .as_ref()
            .map(|p| p.rows.min(4))
            .unwrap_or(0);
        let avail_h = (inner.y + inner.height)
            .saturating_sub(*y)
            .saturating_sub(2 + preview_h);
        if avail_h == 0 {
            return;
        }

        let box_rect = Rect::new(inner.x, *y, inner.width, avail_h);
        let box_w = box_rect.width as usize;
        let raw_lines: Vec<&str> = if self.body.is_empty() {
            vec![""]
        } else {
            self.body.split('\n').collect()
        };
        let cursor_style = Style::default().fg(ONENOTE_PURPLE);
        let mut visual_lines: Vec<Line<'static>> = Vec::with_capacity(raw_lines.len());
        for (i, line_str) in raw_lines.iter().enumerate() {
            let is_last = i + 1 == raw_lines.len();
            let clean = line_str.trim_end_matches('\r');
            let mut line_spans = Vec::new();
            if !clean.is_empty() {
                line_spans.push(Span::raw(clean.to_string()));
            }
            if focused && is_last {
                line_spans.push(Span::styled("▏", cursor_style));
            }
            visual_lines.extend(wrap_styled_spans(&line_spans, box_w, WrapPrefix::empty()));
        }

        let visible = avail_h as usize;
        let max_scroll = visual_lines.len().saturating_sub(visible);
        if self.follow_body_bottom {
            self.body_scroll = max_scroll;
        } else {
            self.body_scroll = self.body_scroll.min(max_scroll);
            if self.body_scroll == max_scroll {
                self.follow_body_bottom = true;
            }
        }
        let start = self.body_scroll;
        let rendered_lines: Vec<Line<'static>> =
            visual_lines.into_iter().skip(start).take(visible).collect();
        frame.render_widget(Paragraph::new(rendered_lines), box_rect);
        for row_off in 0..avail_h {
            hitmap.add_line(
                box_rect.x,
                box_rect.y + row_off,
                box_rect.width,
                HitTarget::OverlayItem {
                    index: body_field_idx,
                },
            );
        }
        *y = y.saturating_add(avail_h);

        if let Some(preview) = &self.pending_preview {
            let ph = preview.rows.min(preview_h);
            if ph > 0 {
                let img_rect = Rect::new(inner.x, *y, preview.cols.min(inner.width), ph);
                frame.render_widget(Paragraph::new(preview.lines.clone()), img_rect);
                *y = y.saturating_add(ph);
            }
        }
    }
}

fn build_single_line_input(
    label: &str,
    text: &str,
    focused: bool,
    total_width: usize,
    active_label_style: Style,
    muted_style: Style,
) -> Line<'static> {
    let label_style = if focused {
        active_label_style
    } else {
        muted_style
    };
    let label_w = UnicodeWidthStr::width(label);
    let vp_w = total_width.saturating_sub(label_w);
    let mut spans = vec![Span::styled(label.to_string(), label_style)];
    if vp_w == 0 {
        return Line::from(spans);
    }

    let window_vp = if focused {
        vp_w
    } else {
        vp_w.saturating_add(1)
    };
    let win = windowed_single_line_input(text, text.len(), window_vp);
    if win.clipped_left {
        spans.push(Span::styled("‹", muted_style));
    }
    if !win.before_cursor.is_empty() {
        spans.push(Span::raw(win.before_cursor));
    }
    if focused {
        spans.push(Span::styled("▏", active_label_style));
    }
    if !win.after_cursor.is_empty() {
        spans.push(Span::raw(win.after_cursor));
    }
    if win.clipped_right {
        spans.push(Span::styled("›", muted_style));
    }
    Line::from(spans)
}
