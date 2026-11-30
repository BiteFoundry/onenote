//! Native Microsoft OneNote TUI Renderer (`src/ui/onenote_view/`):
//! - Row 0: Colored Horizontal Section Ribbon Bar (`[ ▌Section1 ] [ ▌Section2 ] ... [+Section S]`)
//! - Row 1: Clickable OneNote Action Toolbar (`HitMap`)
//! - Split Body:
//!   - Wide (`inner.width >= 76`): Left Page List sub-column (`26..=32` cols) with subpage indentation
//!     (`level 0` / `level 1` / `level >= 2`) + Right Rich Interactive Note Canvas
//!   - Narrow (`inner.width < 76`): Compact active-page selector bar + Rich Interactive Note Canvas
//! - Rich Block Rendering:
//!   - Interactive `☐`/`☑` Todo checkboxes (`HitTarget::OnenoteTodoToggle`) & colored tags (`★`, `❓`, `❗`, Highlight)
//!   - Headings (`h1`..`h6`) with subtle underline on `h1`/`h2`
//!   - Nested ordered/unordered lists & quotes
//!   - Crisp Unicode box-drawn tables (`┌──┬──┐` / `│  │  │` / `├──┼──┤` / `└──┴──┘`)
//!   - Bordered code blocks with language badge
//!   - Inline image chips + half-block terminal thumbnails (`img_preview`) & `<object>` attachment chips

mod blocks;
mod cache;
mod canvas;
mod chrome_bars;
mod rich;

#[cfg(test)]
mod tests;

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use smallvec::SmallVec;

use crate::ui::{
    app::{AppState, Focus, UiState},
    hitmap::{DividerId, HitMap, HitTarget},
    nav_pane::ONENOTE_PURPLE,
};

pub use cache::{CanvasCacheKey, CanvasRenderCache};
pub use canvas::{
    build_page_canvas_lines, build_page_canvas_lines_with_opts, build_page_print_lines,
};
pub use chrome_bars::{draw_section_ribbon, format_page_row_label};
pub use rich::{block_to_markdown, render_unicode_table};

use cache::remap_block_hit;
use canvas::draw_note_canvas;
use chrome_bars::{draw_action_toolbar, draw_compact_page_bar, draw_page_list_column};

const SPLIT_MIN_WIDTH: u16 = 76;

/// A rendered canvas line with optional whole-line and inline clickable `HitTarget`s.
#[derive(Debug, Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub struct RenderedLine {
    pub line: Line<'static>,
    pub hit: Option<HitTarget>,
    pub inline_hits: SmallVec<[(u16, u16, HitTarget); 2]>,
}

impl RenderedLine {
    pub fn plain(line: Line<'static>) -> Self {
        Self {
            line,
            hit: None,
            inline_hits: SmallVec::new(),
        }
    }

    pub fn clickable(line: Line<'static>, hit: HitTarget) -> Self {
        Self {
            line,
            hit: Some(hit),
            inline_hits: SmallVec::new(),
        }
    }

    pub fn with_inline(
        line: Line<'static>,
        hit: Option<HitTarget>,
        inline_hits: impl Into<SmallVec<[(u16, u16, HitTarget); 2]>>,
    ) -> Self {
        Self {
            line,
            hit,
            inline_hits: inline_hits.into(),
        }
    }
}

pub fn render_scrolled_lines(
    frame: &mut Frame,
    area: Rect,
    lines: &[RenderedLine],
    offset: usize,
    height: usize,
    hitmap: &mut HitMap,
) {
    for (row_idx, rendered) in lines.iter().skip(offset).take(height).enumerate() {
        let y = area.y + row_idx as u16;
        let row_rect = Rect::new(area.x, y, area.width, 1);
        frame.render_widget(Paragraph::new(rendered.line.clone()), row_rect);
        if let Some(hit) = rendered.hit {
            hitmap.add_line(area.x, y, area.width, hit);
        }
        for &(col_off, width, target) in &rendered.inline_hits {
            let x = area.x.saturating_add(col_off);
            if x < area.x + area.width {
                let w = width.min((area.x + area.width).saturating_sub(x));
                hitmap.add_line(x, y, w, target);
            }
        }
    }
}

pub(super) fn render_scrolled_canvas(
    frame: &mut Frame,
    area: Rect,
    cache: &CanvasRenderCache,
    offset: usize,
    height: usize,
    selected_overlay: Option<(usize, &[RenderedLine])>,
    hitmap: &mut HitMap,
) {
    cache.stream.for_each_visible_line(
        offset,
        height,
        |global_idx, local_idx, &block_meta, base_line| {
            let row_idx = global_idx.saturating_sub(offset);
            let y = area.y + row_idx as u16;
            let row_rect = Rect::new(area.x, y, area.width, 1);

            let (rendered, remap_idx) = match (block_meta, selected_overlay) {
                (Some(b_idx), Some((sel_idx, sel_lines))) if b_idx == sel_idx => {
                    (sel_lines.get(local_idx).unwrap_or(base_line), Some(b_idx))
                }
                (Some(b_idx), _) => (base_line, Some(b_idx)),
                (None, _) => (base_line, None),
            };

            frame.render_widget(Paragraph::new(rendered.line.clone()), row_rect);
            if let Some(hit) = rendered.hit {
                let mapped = remap_idx.map_or(hit, |idx| remap_block_hit(hit, idx));
                hitmap.add_line(area.x, y, area.width, mapped);
            }
            for &(col_off, width, target) in &rendered.inline_hits {
                let x = area.x.saturating_add(col_off);
                if x < area.x + area.width {
                    let w = width.min((area.x + area.width).saturating_sub(x));
                    let mapped = remap_idx.map_or(target, |idx| remap_block_hit(target, idx));
                    hitmap.add_line(x, y, w, mapped);
                }
            }
        },
    );
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    ui: &mut UiState,
    hitmap: &mut HitMap,
) -> Option<(u16, u16)> {
    let theme = ui.theme.clone();
    let focused = matches!(ui.focus, Focus::Canvas | Focus::Pages);

    let nb_name = app
        .active_onenote_notebook()
        .map(|nb| nb.display_name.as_str())
        .unwrap_or("Microsoft OneNote");
    let sec_name = app
        .active_onenote_section()
        .map(|s| s.display_name.as_str())
        .unwrap_or("No section");
    let zoom_suffix = if ui.zoomed_pane.is_some() {
        format!("[{} ZOOM] ", ui.icons.zoom)
    } else {
        String::new()
    };
    let pane_title = if ui.icons.is_ascii() {
        format!(" {} {nb_name} > {sec_name} {zoom_suffix}", ui.icons.doc)
    } else {
        format!(" 📓 {nb_name} › {sec_name} {zoom_suffix}")
    };

    let title_style = if focused {
        Style::default()
            .fg(ONENOTE_PURPLE)
            .add_modifier(Modifier::BOLD)
    } else {
        theme.title(false)
    };
    let border_style = if focused {
        Style::default().fg(ONENOTE_PURPLE)
    } else {
        theme.border_style(false)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(Span::styled(
            crate::ui::chrome::truncate_width(&pane_title, area.width.saturating_sub(2) as usize),
            title_style,
        )))
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    // Row 0: Colored Horizontal Section Ribbon Bar
    let ribbon_area = Rect::new(inner.x, inner.y, inner.width, 1);
    let sections = app.sections_for_active_notebook();
    draw_section_ribbon(
        frame,
        ribbon_area,
        &sections,
        app.active_section_key.as_deref(),
        &theme,
        hitmap,
    );
    if inner.height == 1 {
        return None;
    }

    // Row 1: Clickable Action Toolbar
    let toolbar_area = Rect::new(inner.x, inner.y + 1, inner.width, 1);
    draw_action_toolbar(frame, toolbar_area, &theme, hitmap);
    if inner.height <= 2 {
        return None;
    }

    // Split Body (Row 2..)
    let body_area = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    ui.last_body_width = body_area.width;

    if ui.zoomed_pane.is_some() {
        draw_note_canvas(frame, body_area, app, ui, &theme, hitmap)
    } else if body_area.width >= SPLIT_MIN_WIDTH {
        let default_page_w = ((body_area.width as usize * 30) / 100).clamp(26, 32) as u16;
        let max_page_w = body_area.width.saturating_sub(30).max(16);
        let page_col_w = ui
            .page_list_width
            .unwrap_or(default_page_w)
            .clamp(16, max_page_w);
        ui.last_page_col_width = page_col_w;
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(page_col_w), Constraint::Min(30)])
            .split(body_area);

        draw_page_list_column(frame, cols[0], app, ui, &theme, hitmap);
        let cursor = draw_note_canvas(frame, cols[1], app, ui, &theme, hitmap);
        if cols[0].width > 0 && cols[0].height > 1 {
            let divider_x = cols[0].right().saturating_sub(1);
            let div_y = cols[0].y.saturating_add(1);
            let div_h = cols[0].height.saturating_sub(1);
            let div_hit = bitefoundry_tui_mouse::divider_hit_rect(divider_x, div_y, div_h, 1);
            if ui.divider_drag.active_id() == Some(DividerId::PageList)
                || ui.hover.is_hovered(div_hit)
            {
                let div_glyph = if ui.icons.is_ascii() { "|" } else { "│" };
                let lines: Vec<Line<'static>> = (0..div_h)
                    .map(|_| Line::from(Span::styled(div_glyph, Style::default().fg(theme.accent))))
                    .collect();
                frame.render_widget(Paragraph::new(lines), Rect::new(divider_x, div_y, 1, div_h));
            }
            hitmap.add(div_hit, HitTarget::PaneDivider(DividerId::PageList));
        }
        cursor
    } else {
        // Narrow mode (< 76 cols): compact active-page selector bar + full-width Note Canvas
        if body_area.height >= 3 {
            let selector_rect = Rect::new(body_area.x, body_area.y, body_area.width, 1);
            let canvas_rect = Rect::new(
                body_area.x,
                body_area.y + 1,
                body_area.width,
                body_area.height - 1,
            );
            draw_compact_page_bar(
                frame,
                selector_rect,
                app,
                &theme,
                ui.icons.is_ascii(),
                hitmap,
            );
            draw_note_canvas(frame, canvas_rect, app, ui, &theme, hitmap)
        } else {
            draw_note_canvas(frame, body_area, app, ui, &theme, hitmap)
        }
    }
}
