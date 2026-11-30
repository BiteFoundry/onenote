//! Native Microsoft OneNote TUI Renderer (`src/ui/onenote_view.rs`):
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

use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

use bitefoundry_html::layout::{
    render_wrapped_table, wrap_styled_spans, TableBorder, TableSpec, WrapPrefix,
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::{smallvec, SmallVec};
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::RenderedTerminalImage,
    models::{
        OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenotePageSummary, OnenoteSection,
        OnenoteTagKind, RichSpan,
    },
    ui::{
        app::{AppState, Focus, UiState},
        chrome::selection_offset,
        hitmap::{ButtonId, DividerId, HitMap, HitTarget, ScrollbarId},
        nav_pane::{onenote_badge_color, ONENOTE_BRAND_BG, ONENOTE_PURPLE},
        theme::Theme,
    },
};

const SPLIT_MIN_WIDTH: u16 = 76;
const BLOCK_RENDER_CACHE_MAX: usize = 1024;

/// A rendered canvas line with optional whole-line and inline clickable `HitTarget`s.
#[derive(Debug, Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub struct RenderedLine {
    pub line: Line<'static>,
    pub hit: Option<HitTarget>,
    pub inline_hits: SmallVec<[(u16, u16, HitTarget); 2]>,
}

/// Cache key for pre-wrapped OneNote page canvas segments (selection-independent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasCacheKey {
    pub page_key: String,
    pub content_gen: u64,
    pub width: usize,
    pub show_inline_hrefs: bool,
    pub inline_images: bool,
    pub thumbs_sig: u64,
    pub env_sig: u64,
    pub blocks_len: usize,
    pub raw_xhtml_len: usize,
    pub title: String,
    pub last_modified_at: Option<String>,
    pub synced_at: Option<String>,
}

/// Segment in a cached OneNote page stream.
#[derive(Debug, Clone)]
pub enum CanvasSegment {
    Static(Arc<[RenderedLine]>),
    Block {
        block_idx: usize,
        lines: Arc<[RenderedLine]>,
    },
}

/// Cached rendered canvas segments and block-to-line index ranges for the active OneNote page.
#[derive(Debug, Clone)]
pub struct CanvasRenderCache {
    pub key: CanvasCacheKey,
    pub segments: Arc<[CanvasSegment]>,
    pub prefix_sums: Arc<[usize]>,
    pub block_line_ranges: HashMap<usize, (usize, usize)>,
    pub total_lines: usize,
}

impl CanvasRenderCache {
    /// Iterates only the visible viewport `offset..(offset + height)` in O(log S) via
    /// binary search over `prefix_sums` without flattening or cloning non-visible segments.
    fn for_each_visible_line(
        &self,
        offset: usize,
        height: usize,
        mut f: impl FnMut(usize, &RenderedLine, Option<(usize, usize)>),
    ) {
        let end = offset.saturating_add(height).min(self.total_lines);
        if offset >= end {
            return;
        }
        let mut seg_idx = self.prefix_sums.partition_point(|&cum| cum <= offset);
        let mut global_idx = offset;
        while global_idx < end && seg_idx < self.segments.len() {
            let seg_start = if seg_idx == 0 {
                0
            } else {
                self.prefix_sums[seg_idx - 1]
            };
            let local_start = global_idx.saturating_sub(seg_start);
            match &self.segments[seg_idx] {
                CanvasSegment::Static(lines) => {
                    let take = (end - global_idx).min(lines.len().saturating_sub(local_start));
                    for line in &lines[local_start..local_start + take] {
                        f(global_idx, line, None);
                        global_idx += 1;
                    }
                }
                CanvasSegment::Block { block_idx, lines } => {
                    let take = (end - global_idx).min(lines.len().saturating_sub(local_start));
                    for (rel_idx, line) in lines[local_start..local_start + take].iter().enumerate()
                    {
                        f(global_idx, line, Some((*block_idx, local_start + rel_idx)));
                        global_idx += 1;
                    }
                }
            }
            seg_idx += 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct BlockRenderKey {
    block_hash: u64,
    env_sig: u64,
    width: u16,
    selected: bool,
}

struct BlockRenderCache {
    entries: FxHashMap<BlockRenderKey, (u64, u64, Arc<[RenderedLine]>)>,
    frame_clock: u64,
    access_seq: u64,
}

impl BlockRenderCache {
    fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            frame_clock: 0,
            access_seq: 0,
        }
    }

    fn bump_frame(&mut self) -> u64 {
        self.frame_clock = self.frame_clock.wrapping_add(1);
        self.frame_clock
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn get(&mut self, key: &BlockRenderKey, frame: u64) -> Option<Arc<[RenderedLine]>> {
        let seq = self.next_seq();
        let entry = self.entries.get_mut(key)?;
        entry.0 = frame;
        entry.1 = seq;
        Some(Arc::clone(&entry.2))
    }

    fn insert(&mut self, key: BlockRenderKey, frame: u64, lines: Arc<[RenderedLine]>) {
        let seq = self.next_seq();
        self.entries.insert(key, (frame, seq, lines));
        if self.entries.len() > BLOCK_RENDER_CACHE_MAX {
            self.evict_half(frame);
        }
    }

    fn evict_half(&mut self, current_frame: u64) {
        let target_keep = BLOCK_RENDER_CACHE_MAX / 2;
        if self.entries.len() <= target_keep {
            return;
        }
        let current_frame_count = self
            .entries
            .values()
            .filter(|(f, _, _)| *f == current_frame)
            .count();
        let old_count = self.entries.len() - current_frame_count;
        if old_count > 0
            && current_frame_count > target_keep
            && current_frame_count <= BLOCK_RENDER_CACHE_MAX
        {
            self.entries.retain(|_, (f, _, _)| *f == current_frame);
            return;
        }

        let mut seqs: Vec<u64> = self.entries.values().map(|(_, seq, _)| *seq).collect();
        let pivot_idx = seqs.len().saturating_sub(target_keep);
        let (_, pivot, _) = seqs.select_nth_unstable(pivot_idx);
        let cutoff = *pivot;
        self.entries.retain(|_, (_, seq, _)| *seq >= cutoff);
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }
}

thread_local! {
    static BLOCK_RENDER_CACHE: RefCell<BlockRenderCache> = RefCell::new(BlockRenderCache::new());
    #[cfg(test)]
    static RENDERED_CANVAS_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn compute_env_sig(theme: &Theme, show_inline_hrefs: bool) -> u64 {
    let mut h = FxHasher::default();
    theme.no_color.hash(&mut h);
    theme.ansi16_only.hash(&mut h);
    theme.is_light.hash(&mut h);
    theme.fg.hash(&mut h);
    theme.muted.hash(&mut h);
    theme.accent.hash(&mut h);
    theme.accent_soft.hash(&mut h);
    theme.success.hash(&mut h);
    theme.warning.hash(&mut h);
    theme.error.hash(&mut h);
    theme.selection_bg.hash(&mut h);
    theme.bg_canvas.hash(&mut h);
    theme.bg_code.hash(&mut h);
    theme.border.hash(&mut h);
    show_inline_hrefs.hash(&mut h);
    h.finish()
}

fn hash_rich_spans(h: &mut FxHasher, spans: &[RichSpan]) {
    spans.len().hash(h);
    for sp in spans {
        sp.text.hash(h);
        sp.style.bold.hash(h);
        sp.style.italic.hash(h);
        sp.style.underline.hash(h);
        sp.style.strike.hash(h);
        sp.style.code.hash(h);
        sp.style.link_url.hash(h);
    }
}

fn compute_block_hash(block: &OnenoteBlock, thumb: Option<(&str, &RenderedTerminalImage)>) -> u64 {
    let mut h = FxHasher::default();
    match &block.tag {
        None => 0u8.hash(&mut h),
        Some(OnenoteTagKind::Todo { completed }) => {
            1u8.hash(&mut h);
            completed.hash(&mut h);
        }
        Some(OnenoteTagKind::Important) => 2u8.hash(&mut h),
        Some(OnenoteTagKind::Question) => 3u8.hash(&mut h),
        Some(OnenoteTagKind::Critical) => 4u8.hash(&mut h),
        Some(OnenoteTagKind::Highlight) => 5u8.hash(&mut h),
        Some(OnenoteTagKind::Idea) => 6u8.hash(&mut h),
        Some(OnenoteTagKind::Custom(s)) => {
            7u8.hash(&mut h);
            s.hash(&mut h);
        }
    }
    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            1u8.hash(&mut h);
            level.hash(&mut h);
            hash_rich_spans(&mut h, spans);
        }
        OnenoteBlockKind::Paragraph { spans } => {
            2u8.hash(&mut h);
            hash_rich_spans(&mut h, spans);
        }
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            3u8.hash(&mut h);
            ordered.hash(&mut h);
            index.hash(&mut h);
            depth.hash(&mut h);
            hash_rich_spans(&mut h, spans);
        }
        OnenoteBlockKind::Quote { spans } => {
            4u8.hash(&mut h);
            hash_rich_spans(&mut h, spans);
        }
        OnenoteBlockKind::Table { headers, rows } => {
            5u8.hash(&mut h);
            headers.len().hash(&mut h);
            for cell in headers {
                hash_rich_spans(&mut h, cell);
            }
            rows.len().hash(&mut h);
            for row in rows {
                row.len().hash(&mut h);
                for cell in row {
                    hash_rich_spans(&mut h, cell);
                }
            }
        }
        OnenoteBlockKind::CodeBlock { lang, code } => {
            6u8.hash(&mut h);
            lang.hash(&mut h);
            code.hash(&mut h);
        }
        OnenoteBlockKind::Image {
            resource_index,
            alt,
            width,
            height,
            ..
        } => {
            7u8.hash(&mut h);
            resource_index.hash(&mut h);
            alt.hash(&mut h);
            width.hash(&mut h);
            height.hash(&mut h);
            if let Some((thumb_key, img)) = thumb {
                1u8.hash(&mut h);
                thumb_key.hash(&mut h);
                img.width_px.hash(&mut h);
                img.height_px.hash(&mut h);
                img.cols.hash(&mut h);
                img.rows.hash(&mut h);
                img.format_label.hash(&mut h);
                img.lines.len().hash(&mut h);
            } else {
                0u8.hash(&mut h);
            }
        }
        OnenoteBlockKind::Attachment {
            resource_index,
            name,
            mime_type,
            ..
        } => {
            8u8.hash(&mut h);
            resource_index.hash(&mut h);
            name.hash(&mut h);
            mime_type.hash(&mut h);
        }
        OnenoteBlockKind::Divider => {
            9u8.hash(&mut h);
        }
    }
    h.finish()
}

fn remap_block_hit(target: HitTarget, block_idx: usize) -> HitTarget {
    match target {
        HitTarget::OnenoteBlock(_) => HitTarget::OnenoteBlock(block_idx),
        HitTarget::OnenoteTodoToggle(_) => HitTarget::OnenoteTodoToggle(block_idx),
        other => other,
    }
}

#[derive(Clone, Copy)]
struct BlockRenderEnv<'a> {
    theme: &'a Theme,
    width: usize,
    show_inline_hrefs: bool,
    env_sig: u64,
}

fn render_block_cached_in(
    cache: &mut BlockRenderCache,
    frame: u64,
    block: &OnenoteBlock,
    selected: bool,
    thumb: Option<(&str, &RenderedTerminalImage)>,
    env: BlockRenderEnv<'_>,
) -> Arc<[RenderedLine]> {
    let key = BlockRenderKey {
        block_hash: compute_block_hash(block, thumb),
        env_sig: env.env_sig,
        width: env.width.min(u16::MAX as usize) as u16,
        selected,
    };
    if let Some(hit) = cache.get(&key, frame) {
        return hit;
    }

    #[cfg(test)]
    RENDERED_CANVAS_BLOCKS.with(|c| c.set(c.get().saturating_add(1)));

    let mut lines = Vec::new();
    let expanded_storage;
    let effective_block = if env.show_inline_hrefs {
        expanded_storage = expand_block_hrefs(block);
        &expanded_storage
    } else {
        block
    };
    // Render with canonical block_idx = 0; viewport pass remaps block HitTargets.
    render_block_into(
        &mut lines,
        0,
        effective_block,
        selected,
        thumb.map(|(_, img)| img),
        env.theme,
        env.width,
    );
    lines.push(RenderedLine::plain(Line::from("")));
    let arc: Arc<[RenderedLine]> = Arc::from(lines);
    cache.insert(key, frame, Arc::clone(&arc));
    arc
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

fn render_scrolled_canvas(
    frame: &mut Frame,
    area: Rect,
    cache: &CanvasRenderCache,
    offset: usize,
    height: usize,
    selected_overlay: Option<(usize, &[RenderedLine])>,
    hitmap: &mut HitMap,
) {
    cache.for_each_visible_line(offset, height, |global_idx, base_line, block_loc| {
        let row_idx = global_idx.saturating_sub(offset);
        let y = area.y + row_idx as u16;
        let row_rect = Rect::new(area.x, y, area.width, 1);

        let (rendered, remap_idx) = match (block_loc, selected_overlay) {
            (Some((b_idx, local_idx)), Some((sel_idx, sel_lines))) if b_idx == sel_idx => {
                (sel_lines.get(local_idx).unwrap_or(base_line), Some(b_idx))
            }
            (Some((b_idx, _)), _) => (base_line, Some(b_idx)),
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
    });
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

/// Renders Row 0: `[ ▌Section1 ] [ ▌Section2 ] ... [+Section S]`.
pub fn draw_section_ribbon(
    frame: &mut Frame,
    area: Rect,
    sections: &[&OnenoteSection],
    active_section_key: Option<&str>,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    if area.width == 0 {
        return;
    }

    let add_label = "[+Section S]";
    let add_w = UnicodeWidthStr::width(add_label) as u16;

    if sections.is_empty() {
        let hint = " No sections yet ";
        let hint_w = UnicodeWidthStr::width(hint) as u16;
        let mut spans = vec![Span::styled(hint, theme.muted_style())];
        if area.width > hint_w + add_w {
            spans.push(Span::styled(
                add_label,
                Style::default()
                    .fg(ONENOTE_PURPLE)
                    .add_modifier(Modifier::BOLD),
            ));
            hitmap.add_line(
                area.x + hint_w,
                area.y,
                add_w,
                HitTarget::Button(ButtonId::OnenoteNewSection),
            );
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    let active_idx = active_section_key
        .and_then(|k| sections.iter().position(|s| s.section_key == k))
        .unwrap_or(0);

    let labels: Vec<String> = sections.iter().map(|s| ribbon_tab_label(s)).collect();
    // Rendered tab: "[ " (2) + "▌" (1) + label (W) + " ]" (2) = W + 5; stride with " " = W + 6
    let strides: Vec<usize> = labels
        .iter()
        .map(|l| UnicodeWidthStr::width(l.as_str()) + 6)
        .collect();
    let (start_idx, end_idx) =
        ribbon_window(&strides, active_idx, area.width as usize, add_w as usize);
    let hidden_after = sections.len() - end_idx;

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut x = area.x;

    // Overflow cues: `‹` / `›` act as the nearest hidden tab, so a click or
    // wheel on them moves to it and scrolls the ribbon.
    if start_idx > 0 {
        spans.push(Span::styled(
            format!("{RIBBON_CUE_LEFT} "),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(x, area.y, 1, HitTarget::OnenoteSectionTab(start_idx - 1));
        x = x.saturating_add(RIBBON_CUE_W);
    }

    for (idx, sec) in sections.iter().enumerate().take(end_idx).skip(start_idx) {
        let is_active = active_section_key == Some(sec.section_key.as_str());
        let short_name = labels[idx].clone();
        let tab_w = (strides[idx] - 1) as u16;
        if x.saturating_sub(area.x) + tab_w > area.width {
            break;
        }

        let badge_color = onenote_badge_color(sec.color.as_deref(), idx);
        if is_active {
            let active_bg = ONENOTE_BRAND_BG;
            spans.push(Span::styled(
                "[ ",
                Style::default()
                    .fg(Color::White)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                "▌",
                Style::default()
                    .fg(badge_color)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{short_name} ]"),
                Style::default()
                    .fg(Color::White)
                    .bg(active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled("[ ", theme.muted_style()));
            spans.push(Span::styled("▌", Style::default().fg(badge_color)));
            spans.push(Span::styled(short_name, Style::default().fg(theme.fg)));
            spans.push(Span::styled(" ]", theme.muted_style()));
        }
        spans.push(Span::raw(" "));
        hitmap.add_line(x, area.y, tab_w, HitTarget::OnenoteSectionTab(idx));
        x = x.saturating_add(tab_w + 1);
    }

    if hidden_after > 0 && x.saturating_sub(area.x) + RIBBON_CUE_W <= area.width {
        spans.push(Span::styled(
            format!("{RIBBON_CUE_RIGHT} "),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(x, area.y, 1, HitTarget::OnenoteSectionTab(end_idx));
        x = x.saturating_add(RIBBON_CUE_W);
    }

    if x.saturating_sub(area.x) + add_w <= area.width {
        spans.push(Span::styled(
            add_label,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ));
        hitmap.add_line(
            x,
            area.y,
            add_w,
            HitTarget::Button(ButtonId::OnenoteNewSection),
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

const RIBBON_CUE_LEFT: char = '‹';
const RIBBON_CUE_RIGHT: char = '›';
/// Columns an overflow cue takes: the glyph and a 1-col gap.
const RIBBON_CUE_W: u16 = 2;

/// Ribbon tab text: `Group / Section` for a section inside a section group,
/// each part shortened so one tab stays compact.
fn ribbon_tab_label(sec: &OnenoteSection) -> String {
    let name = truncate_clean(&sec.display_name, 16);
    match sec.section_group_name() {
        Some(group) => format!("{} / {name}", truncate_clean(group, 10)),
        None => name,
    }
}

/// The `[start, end)` range of tabs (given their strides) the ribbon shows in
/// `width` columns next to the `add_w`-wide add button. All tabs when they
/// fit; otherwise room for both overflow cues is reserved and the window ends
/// at the active tab when it lies past the first screenful, then extends right.
fn ribbon_window(
    strides: &[usize],
    active_idx: usize,
    width: usize,
    add_w: usize,
) -> (usize, usize) {
    let total: usize = strides.iter().sum();
    if total + add_w <= width || strides.is_empty() {
        return (0, strides.len());
    }
    let budget = width.saturating_sub(add_w + 2 * RIBBON_CUE_W as usize);
    let active_idx = active_idx.min(strides.len() - 1);
    let mut start = active_idx;
    let mut used = strides[active_idx];
    while start > 0 && used + strides[start - 1] <= budget {
        start -= 1;
        used += strides[start];
    }
    let mut end = active_idx + 1;
    while end < strides.len() && used + strides[end] <= budget {
        used += strides[end];
        end += 1;
    }
    (start, end)
}

/// Renders Row 1: Action Toolbar.
fn draw_action_toolbar(frame: &mut Frame, area: Rect, theme: &Theme, hitmap: &mut HitMap) {
    let buttons: [(&str, ButtonId); 11] = [
        ("[+Pg n]", ButtonId::OnenoteNewPage),
        ("[Add a]", ButtonId::OnenoteAppend),
        ("[Edit e]", ButtonId::OnenoteEditBlock),
        ("[Todo x]", ButtonId::OnenoteToggleTodo),
        ("[Url u]", ButtonId::OnenoteLinks),
        ("[Href h]", ButtonId::OnenoteToggleHrefs),
        ("[Img v]", ButtonId::ImagePreview),
        ("[H: HTML]", ButtonId::HtmlPreview),
        ("[Att A]", ButtonId::Attachments),
        ("[Web o]", ButtonId::OnenoteOpenWeb),
        ("[Del D]", ButtonId::OnenoteDeletePage),
    ];

    let total_raw_w: u16 = buttons
        .iter()
        .map(|(lbl, _)| UnicodeWidthStr::width(*lbl) as u16)
        .sum();
    let gap: u16 = if total_raw_w + (buttons.len().saturating_sub(1) as u16) <= area.width {
        1
    } else {
        0
    };

    let mut spans = Vec::new();
    let mut x = area.x;
    let btn_style = Style::default()
        .fg(ONENOTE_PURPLE)
        .add_modifier(Modifier::BOLD);

    for (idx, &(label, btn_id)) in buttons.iter().enumerate() {
        let w = UnicodeWidthStr::width(label) as u16;
        if x.saturating_sub(area.x) + w > area.width {
            break;
        }
        let style = if btn_id == ButtonId::OnenoteDeletePage {
            Style::default().fg(theme.error)
        } else if btn_id == ButtonId::HtmlPreview {
            Style::default()
                .fg(theme.accent_soft)
                .add_modifier(Modifier::BOLD)
        } else {
            btn_style
        };
        spans.push(Span::styled(label, style));
        hitmap.add_line(x, area.y, w, HitTarget::Button(btn_id));
        x = x.saturating_add(w);
        if gap > 0 && idx + 1 < buttons.len() && x.saturating_sub(area.x) < area.width {
            spans.push(Span::raw(" "));
            x = x.saturating_add(gap);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Formats a page row label with authentic OneNote subpage indentation (`level 0`, `1`, `2+`).
pub fn format_page_row_label(page: &OnenotePageSummary) -> (&'static str, String) {
    format_page_row_label_with_ascii(page, false)
}

fn format_page_row_label_with_ascii(
    page: &OnenotePageSummary,
    ascii: bool,
) -> (&'static str, String) {
    let title = if page.title.trim().is_empty() {
        "(Untitled page)".to_string()
    } else {
        page.title.trim().to_string()
    };
    if ascii {
        return match page.level {
            lvl if lvl <= 0 => {
                let prefix = if page.has_todo { "[ ] " } else { "* " };
                (prefix, title)
            }
            1 => {
                let prefix = if page.has_todo { "  +- [ ] " } else { "  +- " };
                (prefix, title)
            }
            _ => {
                let prefix = if page.has_todo {
                    "    +- [ ] "
                } else {
                    "    +- "
                };
                (prefix, title)
            }
        };
    }
    match page.level {
        lvl if lvl <= 0 => {
            let prefix = if page.has_todo { "☐ " } else { "• " };
            (prefix, title)
        }
        1 => {
            let prefix = if page.has_todo {
                "  └─ ☐ "
            } else {
                "  └─ "
            };
            (prefix, title)
        }
        _ => {
            let prefix = if page.has_todo {
                "    └─ ☐ "
            } else {
                "    └─ "
            };
            (prefix, title)
        }
    }
}

fn draw_page_list_column(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    ui: &mut UiState,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    let title = format!(" Pages ({}) ", app.pages.len());
    let block = Block::default()
        .borders(Borders::RIGHT | Borders::TOP)
        .title(Line::from(Span::styled(
            crate::ui::chrome::truncate_width(&title, area.width.saturating_sub(1) as usize),
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        )))
        .border_style(theme.border_style(false));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    hitmap.add(area, HitTarget::PanePages);
    ui.pane_pages_rect = inner;

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if app.pages.is_empty() {
        let msg = if app.loading_onenote_pages {
            "Loading pages..."
        } else {
            "No pages (press n)"
        };
        let wrapped = wrap_styled_spans(
            &[Span::styled(msg, theme.muted_style())],
            inner.width as usize,
            WrapPrefix::empty(),
        );
        frame.render_widget(Paragraph::new(wrapped), inner);
        return;
    }

    let active_idx = app
        .active_page_key
        .as_deref()
        .and_then(|k| app.pages.iter().position(|p| p.page_key == k))
        .unwrap_or(0);
    let height = inner.height as usize;
    let max_off = app.pages.len().saturating_sub(height);
    let offset = ui
        .page_list_scroll
        .map(|s| s.min(max_off))
        .unwrap_or_else(|| selection_offset(active_idx, height, app.pages.len()));
    let width = inner.width as usize;

    let ascii = ui.icons.is_ascii();
    let mut lines = Vec::with_capacity(height);
    for (idx, page) in app.pages.iter().enumerate().skip(offset).take(height) {
        let is_active = app.active_page_key.as_deref() == Some(page.page_key.as_str());
        let (prefix, clean_title) = format_page_row_label_with_ascii(page, ascii);
        let avail_w = width.saturating_sub(UnicodeWidthStr::width(prefix)).max(3);
        let body = truncate_clean(&clean_title, avail_w);
        let pad = width
            .saturating_sub(UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(body.as_str()));

        let row_style = if is_active {
            Style::default()
                .fg(Color::White)
                .bg(ONENOTE_BRAND_BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        };
        let prefix_style = if is_active {
            row_style
        } else if page.has_todo {
            Style::default().fg(ONENOTE_PURPLE)
        } else {
            theme.muted_style()
        };

        lines.push(Line::from(vec![
            Span::styled(prefix, prefix_style),
            Span::styled(body, row_style),
            Span::styled(" ".repeat(pad), row_style),
        ]));
        hitmap.add_line(
            inner.x,
            inner.y + (lines.len() as u16 - 1),
            inner.width,
            HitTarget::OnenotePageItem(idx),
        );
    }

    frame.render_widget(Paragraph::new(lines), inner);

    if app.pages.len() > height && inner.width >= 4 {
        let track = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
        let geom =
            bitefoundry_tui_mouse::ScrollbarGeom::new(track, app.pages.len(), height, offset);
        if ui.scrollbar_drag.active_id() == Some(ScrollbarId::PageList)
            || ui.hover.is_hovered(track)
        {
            bitefoundry_tui_mouse::render_scrollbar(
                frame.buffer_mut(),
                geom,
                theme.muted_style(),
                Style::default().fg(theme.accent),
                bitefoundry_tui_mouse::ScrollbarStyle::BareHairline,
            );
        }
        hitmap.add(
            track,
            HitTarget::Scrollbar {
                id: ScrollbarId::PageList,
                geom,
            },
        );
    }
}

fn draw_compact_page_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    theme: &Theme,
    ascii: bool,
    hitmap: &mut HitMap,
) {
    if app.pages.is_empty() {
        frame.render_widget(
            Paragraph::new(" No pages (n: new page)").style(theme.muted_style()),
            area,
        );
        return;
    }

    let total = app.pages.len();
    let idx = app
        .active_page_key
        .as_deref()
        .and_then(|k| app.pages.iter().position(|p| p.page_key == k))
        .unwrap_or(0);
    let prev_idx = (idx + total - 1) % total;
    let next_idx = (idx + 1) % total;

    let prev_btn = if ascii { "[< K]" } else { "[◀ K]" };
    let next_btn = if ascii { "[J >]" } else { "[J ▶]" };
    let prev_w = UnicodeWidthStr::width(prev_btn) as u16;
    let next_w = UnicodeWidthStr::width(next_btn) as u16;
    let mid_budget = area.width.saturating_sub(prev_w + next_w + 2).max(6) as usize;
    let page_title = app
        .pages
        .get(idx)
        .map(|p| p.title.as_str())
        .unwrap_or("(Untitled)");
    let mid_label = if ascii {
        format!(" [D] {}/{}: {} ", idx + 1, total, page_title)
    } else {
        format!(" 📄 {}/{}: {} ", idx + 1, total, page_title)
    };
    let mid_trunc = crate::ui::chrome::truncate_width(&mid_label, mid_budget);

    let spans = vec![
        Span::styled(
            prev_btn,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(mid_trunc.clone(), Style::default().fg(theme.fg)),
        Span::styled(
            next_btn,
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    hitmap.add_line(area.x, area.y, prev_w, HitTarget::OnenotePageItem(prev_idx));
    let next_x = area.x + prev_w + UnicodeWidthStr::width(mid_trunc.as_str()) as u16;
    if next_x < area.x + area.width {
        hitmap.add_line(
            next_x,
            area.y,
            next_w.min(area.x + area.width - next_x),
            HitTarget::OnenotePageItem(next_idx),
        );
    }
}

fn draw_note_canvas(
    frame: &mut Frame,
    area: Rect,
    app: &mut AppState,
    ui: &mut UiState,
    theme: &Theme,
    hitmap: &mut HitMap,
) -> Option<(u16, u16)> {
    hitmap.add(area, HitTarget::PaneCanvas);
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    ui.pane_canvas_rect = inner;
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    if let Some(ref mut editor) = ui.inline_editor {
        if app.active_page_key.as_deref() == Some(editor.page_key.as_str()) {
            return editor.draw(frame, inner, theme, hitmap);
        }
    }

    if app.active_page_detail().is_none() {
        let msg = if app.loading_onenote_detail {
            "Loading OneNote page content..."
        } else if app.notebooks.is_empty() && app.syncing {
            "Syncing OneNote notebooks and sections..."
        } else if app.notebooks.is_empty() {
            "Select a notebook in the left sidebar or press B to create one."
        } else if app.pages.is_empty() && app.loading_onenote_pages {
            "Loading pages..."
        } else if app.pages.is_empty() {
            "No pages in this section yet (press n to create a page)."
        } else {
            "Select a page (j/k or click) or press r to refresh."
        };
        let wrapped = wrap_styled_spans(
            &[Span::styled(msg, theme.muted_style())],
            inner.width as usize,
            WrapPrefix::empty(),
        );
        frame.render_widget(Paragraph::new(wrapped), inner);
        return None;
    }

    // Lazily fetch/decode inline terminal images when inline_images is enabled,
    // without cloning `OnenotePageDetail` or any `RenderedTerminalImage`.
    let width = inner.width as usize;
    let thumb_cols = width.saturating_sub(4).clamp(24, 72) as u16;
    let thumb_rows = 16u16;
    let inline_bg = ui.inline_image_bg_rgb();
    let (cw, ch) = ui.graphics_caps.cell_px;

    let mut missing_thumbs: Vec<(String, String)> = Vec::new();
    let mut thumb_keys: Vec<(usize, String)> = Vec::new();
    if let Some(detail) = app.active_page_detail() {
        if !detail.blocks.is_empty() && ui.onenote_selected_block >= detail.blocks.len() {
            ui.onenote_selected_block = detail.blocks.len() - 1;
        }
        if ui.inline_images {
            for block in &detail.blocks {
                if let OnenoteBlockKind::Image { resource_index, .. } = &block.kind {
                    if let Some(res) = detail.resources.get(*resource_index) {
                        let key = format!(
                            "thumb:{}:{}:{}x{}:{}x{}:{:02x}{:02x}{:02x}",
                            detail.summary.page_key,
                            resource_index,
                            thumb_cols,
                            thumb_rows,
                            cw,
                            ch,
                            inline_bg.0,
                            inline_bg.1,
                            inline_bg.2
                        );
                        if app.image_cache.contains_key(&key) {
                            thumb_keys.push((*resource_index, key));
                        } else if !app.inflight_images.contains(&key) {
                            let url = res
                                .fullres_url
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or(&res.resource_url)
                                .to_string();
                            missing_thumbs.push((key, url));
                        }
                    }
                }
            }
        }
    }

    for (key, url) in missing_thumbs {
        app.request_onenote_image(
            key,
            url,
            crate::img_preview::FitBox::contained(thumb_cols, thumb_rows),
            inline_bg,
            ui.graphics_caps,
            true,
        );
    }

    let detail = app.active_page_detail()?;
    let env_sig = compute_env_sig(theme, ui.show_inline_hrefs);
    let thumbs_sig = {
        let mut h = FxHasher::default();
        thumb_keys.len().hash(&mut h);
        for (resource_index, key) in &thumb_keys {
            resource_index.hash(&mut h);
            key.hash(&mut h);
            if let Some(img) = app.image_cache.get(key) {
                img.width_px.hash(&mut h);
                img.height_px.hash(&mut h);
                img.cols.hash(&mut h);
                img.rows.hash(&mut h);
                img.lines.len().hash(&mut h);
            }
        }
        h.finish()
    };

    let cache_hit = ui.onenote_canvas_cache.as_ref().is_some_and(|c| {
        c.key.page_key == detail.summary.page_key
            && c.key.content_gen == app.canvas_content_gen
            && c.key.width == width
            && c.key.show_inline_hrefs == ui.show_inline_hrefs
            && c.key.inline_images == ui.inline_images
            && c.key.thumbs_sig == thumbs_sig
            && c.key.env_sig == env_sig
            && c.key.blocks_len == detail.blocks.len()
            && c.key.raw_xhtml_len == detail.raw_xhtml.len()
            && c.key.title == detail.summary.title
            && c.key.last_modified_at == detail.summary.last_modified_at
            && c.key.synced_at == detail.synced_at
    });

    if !cache_hit {
        let mut cached_thumbs: FxHashMap<usize, (&str, &RenderedTerminalImage)> =
            FxHashMap::default();
        cached_thumbs.reserve(thumb_keys.len());
        for (resource_index, key) in &thumb_keys {
            if let Some(img) = app.image_cache.get(key) {
                cached_thumbs.insert(*resource_index, (key.as_str(), img));
            }
        }
        let built = build_page_canvas_cache(
            detail,
            &cached_thumbs,
            theme,
            width,
            ui.show_inline_hrefs,
            env_sig,
            CanvasCacheKey {
                page_key: detail.summary.page_key.clone(),
                content_gen: app.canvas_content_gen,
                width,
                show_inline_hrefs: ui.show_inline_hrefs,
                inline_images: ui.inline_images,
                thumbs_sig,
                env_sig,
                blocks_len: detail.blocks.len(),
                raw_xhtml_len: detail.raw_xhtml.len(),
                title: detail.summary.title.clone(),
                last_modified_at: detail.summary.last_modified_at.clone(),
                synced_at: detail.synced_at.clone(),
            },
        );
        ui.onenote_canvas_cache = Some(built);
    }

    let cache = ui
        .onenote_canvas_cache
        .as_ref()
        .expect("canvas cache populated above");
    let height = inner.height as usize;
    let total_lines = cache.total_lines;

    // Auto-scroll to keep the selected block visible when navigated by keyboard
    if ui.onenote_follow_selection {
        if let Some(&(start_line, end_line)) =
            cache.block_line_ranges.get(&ui.onenote_selected_block)
        {
            ensure_range_visible(
                &mut ui.onenote_scroll,
                total_lines,
                start_line,
                end_line,
                height,
            );
        }
        ui.onenote_follow_selection = false;
    }

    let max_off = total_lines.saturating_sub(height);
    let offset = ui.onenote_scroll.min(max_off);
    ui.onenote_scroll = offset;

    // Viewport-only selection overlay: resolve the single selected block ONLY when it intersects
    // the visible viewport, without invalidating the page canvas cache.
    let selected_overlay: Option<(usize, Arc<[RenderedLine]>)> = cache
        .block_line_ranges
        .get(&ui.onenote_selected_block)
        .and_then(|&(start, end)| {
            if end > offset && start < offset.saturating_add(height) {
                let block = detail.blocks.get(ui.onenote_selected_block)?;
                let thumb = match &block.kind {
                    OnenoteBlockKind::Image { resource_index, .. } => thumb_keys
                        .iter()
                        .find(|(ri, _)| ri == resource_index)
                        .and_then(|(_, key)| {
                            app.image_cache.get(key).map(|img| (key.as_str(), img))
                        }),
                    _ => None,
                };
                let block_env = BlockRenderEnv {
                    theme,
                    width: width.max(20),
                    show_inline_hrefs: ui.show_inline_hrefs,
                    env_sig,
                };
                let lines = BLOCK_RENDER_CACHE.with_borrow_mut(|block_cache| {
                    let frame_no = block_cache.frame_clock;
                    render_block_cached_in(block_cache, frame_no, block, true, thumb, block_env)
                });
                Some((ui.onenote_selected_block, lines))
            } else {
                None
            }
        });

    render_scrolled_canvas(
        frame,
        inner,
        cache,
        offset,
        height,
        selected_overlay
            .as_ref()
            .map(|(idx, lines)| (*idx, lines.as_ref())),
        hitmap,
    );

    if total_lines > height && area.width >= 3 {
        let track = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
        let geom = bitefoundry_tui_mouse::ScrollbarGeom::new(track, total_lines, height, offset);
        if ui.scrollbar_drag.active_id() == Some(ScrollbarId::Canvas) || ui.hover.is_hovered(track)
        {
            bitefoundry_tui_mouse::render_scrollbar(
                frame.buffer_mut(),
                geom,
                theme.muted_style(),
                Style::default().fg(theme.accent),
                bitefoundry_tui_mouse::ScrollbarStyle::BareHairline,
            );
        }
        hitmap.add(
            track,
            HitTarget::Scrollbar {
                id: ScrollbarId::Canvas,
                geom,
            },
        );
    }

    None
}

fn ensure_range_visible(
    scroll: &mut usize,
    total_lines: usize,
    start_line: usize,
    end_line: usize,
    viewport_h: usize,
) {
    if viewport_h == 0 || total_lines <= viewport_h {
        *scroll = 0;
        return;
    }
    let max_off = total_lines - viewport_h;
    let mut cur_off = (*scroll).min(max_off);
    if start_line < cur_off {
        cur_off = start_line;
    } else if end_line > cur_off + viewport_h {
        cur_off = end_line.saturating_sub(viewport_h).min(start_line);
    }
    *scroll = cur_off.min(max_off);
}

/// Pure builder returning `(lines, block_index -> (start_line, end_line))` for rendering & unit testing.
pub fn build_page_canvas_lines(
    detail: &OnenotePageDetail,
    selected_block: Option<usize>,
    cached_thumbs: &HashMap<usize, RenderedTerminalImage>,
    theme: &Theme,
    width: usize,
) -> (Vec<RenderedLine>, HashMap<usize, (usize, usize)>) {
    build_page_canvas_lines_with_opts(detail, selected_block, cached_thumbs, theme, width, false)
}

pub fn build_page_canvas_lines_with_opts(
    detail: &OnenotePageDetail,
    selected_block: Option<usize>,
    cached_thumbs: &HashMap<usize, RenderedTerminalImage>,
    theme: &Theme,
    width: usize,
    show_inline_hrefs: bool,
) -> (Vec<RenderedLine>, HashMap<usize, (usize, usize)>) {
    let thumb_refs: HashMap<usize, &RenderedTerminalImage> =
        cached_thumbs.iter().map(|(&k, v)| (k, v)).collect();
    build_page_canvas_lines_with_thumb_refs(
        detail,
        selected_block,
        &thumb_refs,
        theme,
        width,
        show_inline_hrefs,
    )
}

/// Renders a OneNote page into styled Ratatui [`Line`]s for non-interactive `-p` / `--print`
/// and `--pager` CLI output without interactive TUI buttons (`[H: HTML]`).
pub fn build_page_print_lines(
    detail: &OnenotePageDetail,
    theme: &Theme,
    width: usize,
    show_inline_hrefs: bool,
) -> Vec<Line<'static>> {
    let width = width.max(20);
    let page_title = if detail.summary.title.trim().is_empty() {
        "(Untitled page)"
    } else {
        detail.summary.title.trim()
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            "# ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            truncate_clean(page_title, width.saturating_sub(2).max(8)),
            Style::default()
                .fg(theme.fg_primary)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    let nb = detail
        .summary
        .notebook_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("My Notebooks");
    let sec = detail
        .summary
        .section_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Section");
    let modified = detail
        .summary
        .last_modified_at
        .as_deref()
        .map(short_timestamp)
        .unwrap_or_else(|| "-".to_string());
    let meta = format!(
        "{nb} › {sec} · Updated {modified} · {} blocks",
        detail.blocks.len()
    );
    lines.push(Line::from(Span::styled(
        crate::ui::chrome::truncate_width(&meta, width),
        theme.muted_style(),
    )));
    lines.push(Line::from(Span::styled(
        "─".repeat(width.min(72)),
        theme.muted_style(),
    )));

    if detail.blocks.is_empty() {
        let fallback_src = if !detail.body_markdown.trim().is_empty() {
            detail.body_markdown.as_str()
        } else {
            detail.body_plain.as_str()
        };
        if !fallback_src.trim().is_empty() {
            let html_theme = theme.to_html_theme();
            let render_width = width.saturating_sub(2).clamp(12, u16::MAX as usize) as u16;
            lines.extend(bitefoundry_html::markdown::render_markdown(
                fallback_src,
                render_width,
                &html_theme,
                show_inline_hrefs,
            ));
        }
        return lines;
    }

    let mut rendered: Vec<RenderedLine> = Vec::new();
    for (block_idx, block) in detail.blocks.iter().enumerate() {
        let expanded_storage;
        let effective_block = if show_inline_hrefs {
            expanded_storage = expand_block_hrefs(block);
            &expanded_storage
        } else {
            block
        };
        render_block_into(
            &mut rendered,
            block_idx,
            effective_block,
            false,
            None,
            theme,
            width,
        );
        rendered.push(RenderedLine::plain(Line::from("")));
    }
    lines.extend(rendered.into_iter().map(|rl| rl.line));
    lines
}

fn build_page_header_lines(
    detail: &OnenotePageDetail,
    theme: &Theme,
    width: usize,
    show_inline_hrefs: bool,
) -> Vec<RenderedLine> {
    let mut lines: Vec<RenderedLine> = Vec::new();

    // Page Title Header with inline clickable `[H: HTML]` pill
    let page_title = if detail.summary.title.trim().is_empty() {
        "(Untitled page)"
    } else {
        detail.summary.title.trim()
    };
    let html_pill = "[H: HTML]";
    let html_pill_w = UnicodeWidthStr::width(html_pill);
    let title_budget = width.saturating_sub(2 + html_pill_w + 2).max(8);
    let shown_title = truncate_clean(page_title, title_budget);
    let pill_col = (2 + UnicodeWidthStr::width(shown_title.as_str()) + 2) as u16;
    let mut title_spans = vec![
        Span::styled(
            "# ",
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            shown_title,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let mut title_hits: SmallVec<[(u16, u16, HitTarget); 2]> = SmallVec::new();
    if (pill_col as usize) + html_pill_w <= width {
        title_spans.push(Span::raw("  "));
        title_spans.push(Span::styled(
            html_pill,
            Style::default()
                .fg(theme.accent_soft)
                .add_modifier(Modifier::BOLD),
        ));
        title_hits.push((
            pill_col,
            html_pill_w as u16,
            HitTarget::Button(ButtonId::HtmlPreview),
        ));
    }
    lines.push(RenderedLine::with_inline(
        Line::from(title_spans),
        None,
        title_hits,
    ));

    // Metadata line: `{notebook_name} › {section_name} · Modified {last_modified} · {blocks.len()} blocks`
    let nb = detail
        .summary
        .notebook_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("My Notebooks");
    let sec = detail
        .summary
        .section_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Section");
    let modified = detail
        .summary
        .last_modified_at
        .as_deref()
        .map(short_timestamp)
        .unwrap_or_else(|| "-".to_string());
    let meta = format!(
        "{nb} › {sec} · Updated {modified} · {} blocks",
        detail.blocks.len()
    );
    lines.push(RenderedLine::plain(Line::from(Span::styled(
        crate::ui::chrome::truncate_width(&meta, width),
        theme.muted_style(),
    ))));
    lines.push(RenderedLine::plain(Line::from(Span::styled(
        "─".repeat(width.min(72)),
        Style::default().fg(ONENOTE_BRAND_BG),
    ))));

    if detail.blocks.is_empty() {
        let fallback_src = if !detail.body_plain.trim().is_empty() {
            detail.body_plain.as_str()
        } else if !detail.body_markdown.trim().is_empty() {
            detail.body_markdown.as_str()
        } else {
            ""
        };
        if !fallback_src.is_empty() {
            let html_theme = theme.to_html_theme();
            let render_width = width.saturating_sub(2).clamp(12, u16::MAX as usize) as u16;
            for mut line in bitefoundry_html::markdown::render_markdown(
                fallback_src,
                render_width,
                &html_theme,
                show_inline_hrefs,
            ) {
                if !line.spans.is_empty() {
                    line.spans.insert(0, Span::raw("  "));
                }
                lines.push(RenderedLine::plain(line));
            }
        } else {
            let indent = [Span::raw("  ")];
            for line in wrap_styled_spans(
                &[Span::styled(
                    "Empty page. Press `a` to append Markdown or `n` to create a new page.",
                    theme.muted_style(),
                )],
                width,
                WrapPrefix {
                    first: &indent,
                    cont: &indent,
                },
            ) {
                lines.push(RenderedLine::plain(line));
            }
        }
    }

    lines
}

fn build_page_canvas_cache(
    detail: &OnenotePageDetail,
    cached_thumbs: &FxHashMap<usize, (&str, &RenderedTerminalImage)>,
    theme: &Theme,
    width: usize,
    show_inline_hrefs: bool,
    env_sig: u64,
    key: CanvasCacheKey,
) -> CanvasRenderCache {
    let width = width.max(20);
    let header_lines = build_page_header_lines(detail, theme, width, show_inline_hrefs);
    let mut segments: Vec<CanvasSegment> = Vec::with_capacity(detail.blocks.len() + 1);
    let mut prefix_sums: Vec<usize> = Vec::with_capacity(detail.blocks.len() + 1);
    let mut ranges: HashMap<usize, (usize, usize)> = HashMap::with_capacity(detail.blocks.len());
    let mut cum_lines = header_lines.len();
    segments.push(CanvasSegment::Static(Arc::from(header_lines)));
    prefix_sums.push(cum_lines);

    if !detail.blocks.is_empty() {
        let block_env = BlockRenderEnv {
            theme,
            width,
            show_inline_hrefs,
            env_sig,
        };
        BLOCK_RENDER_CACHE.with_borrow_mut(|block_cache| {
            let frame_no = block_cache.bump_frame();
            for (block_idx, block) in detail.blocks.iter().enumerate() {
                let start = cum_lines;
                let thumb = match &block.kind {
                    OnenoteBlockKind::Image { resource_index, .. } => {
                        cached_thumbs.get(resource_index).copied()
                    }
                    _ => None,
                };
                let block_lines =
                    render_block_cached_in(block_cache, frame_no, block, false, thumb, block_env);
                cum_lines += block_lines.len();
                ranges.insert(block_idx, (start, cum_lines));
                segments.push(CanvasSegment::Block {
                    block_idx,
                    lines: block_lines,
                });
                prefix_sums.push(cum_lines);
            }
        });
    }

    CanvasRenderCache {
        key,
        segments: Arc::from(segments),
        prefix_sums: Arc::from(prefix_sums),
        block_line_ranges: ranges,
        total_lines: cum_lines,
    }
}

fn build_page_canvas_lines_with_thumb_refs(
    detail: &OnenotePageDetail,
    selected_block: Option<usize>,
    cached_thumbs: &HashMap<usize, &RenderedTerminalImage>,
    theme: &Theme,
    width: usize,
    show_inline_hrefs: bool,
) -> (Vec<RenderedLine>, HashMap<usize, (usize, usize)>) {
    let width = width.max(20);
    let mut lines = build_page_header_lines(detail, theme, width, show_inline_hrefs);
    let mut ranges: HashMap<usize, (usize, usize)> = HashMap::new();

    if detail.blocks.is_empty() {
        return (lines, ranges);
    }

    for (block_idx, block) in detail.blocks.iter().enumerate() {
        let start = lines.len();
        let is_selected = selected_block == Some(block_idx);
        let expanded_storage;
        let effective_block = if show_inline_hrefs {
            expanded_storage = expand_block_hrefs(block);
            &expanded_storage
        } else {
            block
        };
        let thumb = match &effective_block.kind {
            OnenoteBlockKind::Image { resource_index, .. } => {
                cached_thumbs.get(resource_index).copied()
            }
            _ => None,
        };
        render_block_into(
            &mut lines,
            block_idx,
            effective_block,
            is_selected,
            thumb,
            theme,
            width,
        );
        // Subtle spacing line between major blocks
        lines.push(RenderedLine::plain(Line::from("")));
        let end = lines.len();
        ranges.insert(block_idx, (start, end));
    }

    (lines, ranges)
}

fn expand_block_hrefs(block: &OnenoteBlock) -> OnenoteBlock {
    let kind = match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => OnenoteBlockKind::Heading {
            level: *level,
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Paragraph { spans } => OnenoteBlockKind::Paragraph {
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => OnenoteBlockKind::ListItem {
            ordered: *ordered,
            index: *index,
            depth: *depth,
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Quote { spans } => OnenoteBlockKind::Quote {
            spans: expand_inline_href_spans(spans, true),
        },
        OnenoteBlockKind::Table { headers, rows } => OnenoteBlockKind::Table {
            headers: headers
                .iter()
                .map(|c| expand_inline_href_spans(c, true))
                .collect(),
            rows: rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|c| expand_inline_href_spans(c, true))
                        .collect()
                })
                .collect(),
        },
        other => other.clone(),
    };
    OnenoteBlock {
        element_id: block.element_id.clone(),
        tag: block.tag.clone(),
        raw_html: block.raw_html.clone(),
        kind,
    }
}

fn tag_badge(tag: Option<&OnenoteTagKind>, theme: &Theme) -> Option<(&'static str, Style, bool)> {
    match tag? {
        OnenoteTagKind::Todo { completed: false } => Some((
            "☐ ",
            Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD),
            true,
        )),
        OnenoteTagKind::Todo { completed: true } => Some((
            "☑ ",
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD),
            true,
        )),
        OnenoteTagKind::Important => Some((
            "★ ",
            Style::default()
                .fg(Color::Rgb(245, 194, 66))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Question => Some((
            "❓ ",
            Style::default()
                .fg(Color::Rgb(86, 212, 221))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Critical => Some((
            "❗ ",
            Style::default()
                .fg(Color::Rgb(242, 95, 92))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Highlight => Some((
            "🖍 ",
            Style::default()
                .fg(Color::Rgb(255, 226, 102))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Idea => Some((
            "💡 ",
            Style::default()
                .fg(Color::Rgb(245, 194, 66))
                .add_modifier(Modifier::BOLD),
            false,
        )),
        OnenoteTagKind::Custom(_) => Some(("🏷 ", theme.accent_style(), false)),
    }
}

fn render_block_into(
    out: &mut Vec<RenderedLine>,
    block_idx: usize,
    block: &OnenoteBlock,
    selected: bool,
    image_thumb: Option<&RenderedTerminalImage>,
    theme: &Theme,
    width: usize,
) {
    let sel_marker = if selected { "▸ " } else { "  " };
    let sel_marker_style = if selected {
        Style::default()
            .fg(ONENOTE_PURPLE)
            .bg(theme.selection_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let row_bg = if matches!(block.tag, Some(OnenoteTagKind::Highlight)) {
        Some(Color::Rgb(72, 60, 16))
    } else if selected {
        Some(theme.selection_bg)
    } else {
        None
    };

    let todo_completed = matches!(block.tag, Some(OnenoteTagKind::Todo { completed: true }));
    let badge_info = tag_badge(block.tag.as_ref(), theme);
    let block_hit = HitTarget::OnenoteBlock(block_idx);

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            let heading_color = match *level {
                1 => ONENOTE_PURPLE,
                2 => Color::Rgb(110, 168, 255),
                3 => Color::Rgb(86, 212, 221),
                _ => theme.fg,
            };
            let prefix_hashes = format!("{} ", "#".repeat((*level).clamp(1, 6) as usize));
            let mut base_style = Style::default()
                .fg(heading_color)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = row_bg {
                base_style = base_style.bg(bg);
            }
            if todo_completed {
                base_style = base_style.add_modifier(Modifier::DIM | Modifier::CROSSED_OUT);
            }

            render_rich_text_lines(
                out,
                block_idx,
                sel_marker,
                sel_marker_style,
                &prefix_hashes,
                base_style,
                None,
                badge_info,
                spans,
                base_style,
                row_bg,
                theme,
                width,
            );

            if *level <= 2 {
                let max_seg_w = spans_plain_text(spans)
                    .split('\n')
                    .map(|s| UnicodeWidthStr::width(s.trim_end_matches('\r')))
                    .max()
                    .unwrap_or(0);
                let text_w = max_seg_w + (*level as usize) + 1;
                let rule_char = if *level == 1 { "═" } else { "─" };
                let max_rule_w = width.saturating_sub(4);
                let rule_len = text_w.min(max_rule_w).max(6.min(max_rule_w));
                let rule = rule_char.repeat(rule_len);
                out.push(RenderedLine::clickable(
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled(rule, Style::default().fg(heading_color)),
                    ]),
                    block_hit,
                ));
            }
        }
        OnenoteBlockKind::Paragraph { spans } => {
            let base_style = default_rich_base_style(todo_completed, row_bg, theme);
            render_rich_text_lines(
                out,
                block_idx,
                sel_marker,
                sel_marker_style,
                "",
                Style::default(),
                None,
                badge_info,
                spans,
                base_style,
                row_bg,
                theme,
                width,
            );
        }
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            let max_indent = width.saturating_sub(14);
            let indent_w = ((*depth).min(6) as usize * 2).min(max_indent);
            let indent = " ".repeat(indent_w);
            let bullet = if *ordered {
                format!("{indent}{}. ", index.unwrap_or(1))
            } else {
                format!("{indent}• ")
            };
            let mut bullet_style = Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = row_bg {
                bullet_style = bullet_style.bg(bg);
            }
            let base_style = default_rich_base_style(todo_completed, row_bg, theme);
            render_rich_text_lines(
                out,
                block_idx,
                sel_marker,
                sel_marker_style,
                &bullet,
                bullet_style,
                None,
                badge_info,
                spans,
                base_style,
                row_bg,
                theme,
                width,
            );
        }
        OnenoteBlockKind::Quote { spans } => {
            let mut bar_style = Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = row_bg {
                bar_style = bar_style.bg(bg);
            }
            let base_style = default_rich_base_style(todo_completed, row_bg, theme);
            render_rich_text_lines(
                out,
                block_idx,
                sel_marker,
                sel_marker_style,
                "│ ",
                bar_style,
                Some(("│ ", bar_style)),
                badge_info,
                spans,
                base_style,
                row_bg,
                theme,
                width,
            );
        }
        OnenoteBlockKind::Table { headers, rows } => {
            let sel_w = UnicodeWidthStr::width(sel_marker);
            for line in
                render_unicode_table(headers, rows, selected, theme, width.saturating_sub(sel_w))
            {
                let mut prefixed = vec![Span::styled(sel_marker, sel_marker_style)];
                prefixed.extend(line.spans);
                out.push(RenderedLine::clickable(Line::from(prefixed), block_hit));
            }
        }
        OnenoteBlockKind::CodeBlock { lang, code } => {
            let sel_w = UnicodeWidthStr::width(sel_marker);
            let box_w = width
                .saturating_sub(sel_w + 2)
                .min(width.saturating_sub(sel_w))
                .max(6);
            let lang_raw = lang
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("code");
            let lang_label = truncate_clean(lang_raw, box_w.saturating_sub(5).max(1));
            let top_label = format!("─ {lang_label} ");
            let top_rem = box_w.saturating_sub(UnicodeWidthStr::width(top_label.as_str()) + 2);
            let border_st = if selected {
                Style::default().fg(ONENOTE_PURPLE)
            } else {
                theme.muted_style()
            };
            let code_bg = Color::Rgb(28, 30, 38);
            let code_st = Style::default().fg(Color::Rgb(220, 228, 240)).bg(code_bg);

            out.push(RenderedLine::clickable(
                Line::from(vec![
                    Span::styled(sel_marker, sel_marker_style),
                    Span::styled(format!("┌{top_label}{}┐", "─".repeat(top_rem)), border_st),
                ]),
                block_hit,
            ));

            let inner_code_w = box_w.saturating_sub(4).max(2);
            let wrapped = wrap_styled_spans(
                &[Span::styled(code.clone(), code_st)],
                inner_code_w,
                WrapPrefix::empty(),
            );
            for line in wrapped {
                let pad = inner_code_w.saturating_sub(line.width());
                let mut row_spans = vec![
                    Span::styled(sel_marker, sel_marker_style),
                    Span::styled("│ ", border_st.bg(code_bg)),
                ];
                row_spans.extend(line.spans);
                if pad > 0 {
                    row_spans.push(Span::styled(" ".repeat(pad), code_st));
                }
                row_spans.push(Span::styled(" │", border_st.bg(code_bg)));
                out.push(RenderedLine::clickable(Line::from(row_spans), block_hit));
            }

            out.push(RenderedLine::clickable(
                Line::from(vec![
                    Span::styled(sel_marker, sel_marker_style),
                    Span::styled(
                        format!("└{}┘", "─".repeat(box_w.saturating_sub(2))),
                        border_st,
                    ),
                ]),
                block_hit,
            ));
        }
        OnenoteBlockKind::Image {
            resource_index,
            alt,
            width: img_w,
            height: img_h,
            ..
        } => {
            let dim_tag = match (img_w, img_h) {
                (Some(w), Some(h)) if *w > 0 && *h > 0 => format!(" ({w}x{h})"),
                _ => String::new(),
            };
            let alt_tag = alt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|a| format!(" \"{a}\""))
                .unwrap_or_default();
            let chip = format!(
                "[IMG #{}{dim_tag}{alt_tag} — v preview]",
                resource_index + 1
            );
            let mut chip_style = Style::default()
                .fg(ONENOTE_PURPLE)
                .add_modifier(Modifier::BOLD);
            if let Some(bg) = row_bg {
                chip_style = chip_style.bg(bg);
            }
            let sel_w = UnicodeWidthStr::width(sel_marker);
            let first_p = [Span::styled(sel_marker, sel_marker_style)];
            let cont_p = [Span::styled(" ".repeat(sel_w), sel_marker_style)];
            let off = sel_w as u16;
            for line in wrap_styled_spans(
                &[Span::styled(chip, chip_style)],
                width,
                WrapPrefix {
                    first: &first_p,
                    cont: &cont_p,
                },
            ) {
                let hit_w = (line.width() as u16).saturating_sub(off);
                let inline_hits: SmallVec<[(u16, u16, HitTarget); 2]> = if hit_w > 0 {
                    smallvec![(off, hit_w, HitTarget::OnenoteResource(*resource_index))]
                } else {
                    SmallVec::new()
                };
                out.push(RenderedLine::with_inline(
                    line,
                    Some(block_hit),
                    inline_hits,
                ));
            }

            if let Some(thumb) = image_thumb {
                for img_line in &thumb.lines {
                    let mut spans = vec![Span::styled("    ", Style::default())];
                    spans.extend(img_line.spans.clone());
                    out.push(RenderedLine::with_inline(
                        Line::from(spans),
                        Some(block_hit),
                        smallvec![(4, thumb.cols, HitTarget::OnenoteResource(*resource_index))],
                    ));
                }
            }
        }
        OnenoteBlockKind::Attachment {
            resource_index,
            name,
            mime_type,
            ..
        } => {
            let is_html = crate::ui::app::is_html_resource_meta(Some(mime_type), Some(name));
            let is_md = crate::ui::app::is_markdown_resource_meta(Some(mime_type), Some(name));
            let chip = if is_html {
                format!("[HTML {name} ({mime_type}) — Enter/click preview]")
            } else if is_md {
                format!("[MD {name} ({mime_type}) — Enter/click preview]")
            } else {
                format!("[FILE {name} ({mime_type}) — A download]")
            };
            let mut chip_style = theme.accent_style().add_modifier(Modifier::BOLD);
            if let Some(bg) = row_bg {
                chip_style = chip_style.bg(bg);
            }
            let sel_w = UnicodeWidthStr::width(sel_marker);
            let first_p = [Span::styled(sel_marker, sel_marker_style)];
            let cont_p = [Span::styled(" ".repeat(sel_w), sel_marker_style)];
            let off = sel_w as u16;
            for line in wrap_styled_spans(
                &[Span::styled(chip, chip_style)],
                width,
                WrapPrefix {
                    first: &first_p,
                    cont: &cont_p,
                },
            ) {
                let hit_w = (line.width() as u16).saturating_sub(off);
                let inline_hits: SmallVec<[(u16, u16, HitTarget); 2]> = if hit_w > 0 {
                    smallvec![(off, hit_w, HitTarget::OnenoteResource(*resource_index))]
                } else {
                    SmallVec::new()
                };
                out.push(RenderedLine::with_inline(
                    line,
                    Some(block_hit),
                    inline_hits,
                ));
            }
        }
        OnenoteBlockKind::Divider => {
            out.push(RenderedLine::clickable(
                Line::from(vec![
                    Span::styled(sel_marker, sel_marker_style),
                    Span::styled(
                        "─".repeat(width.saturating_sub(4).min(64)),
                        theme.muted_style(),
                    ),
                ]),
                block_hit,
            ));
        }
    }
}

fn default_rich_base_style(todo_completed: bool, row_bg: Option<Color>, theme: &Theme) -> Style {
    let mut base_style = if todo_completed {
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::DIM | Modifier::CROSSED_OUT)
    } else {
        Style::default().fg(theme.fg)
    };
    if let Some(bg) = row_bg {
        base_style = base_style.bg(bg);
    }
    base_style
}

#[allow(clippy::too_many_arguments)]
fn render_rich_text_lines(
    out: &mut Vec<RenderedLine>,
    block_idx: usize,
    sel_marker: &'static str,
    sel_marker_style: Style,
    lead_prefix: &str,
    lead_style: Style,
    cont_lead: Option<(&str, Style)>,
    badge_info: Option<(&'static str, Style, bool)>,
    spans: &[RichSpan],
    base_style: Style,
    row_bg: Option<Color>,
    theme: &Theme,
    width: usize,
) {
    let block_hit = HitTarget::OnenoteBlock(block_idx);
    let badge_w = badge_info
        .as_ref()
        .map(|(txt, _, _)| UnicodeWidthStr::width(*txt))
        .unwrap_or(0);
    let lead_w = UnicodeWidthStr::width(lead_prefix);

    let mut first_prefix = vec![Span::styled(sel_marker, sel_marker_style)];
    let mut first_inline_hits: SmallVec<[(u16, u16, HitTarget); 2]> = SmallVec::new();
    let mut col_off = UnicodeWidthStr::width(sel_marker) as u16;

    if !lead_prefix.is_empty() {
        first_prefix.push(Span::styled(lead_prefix.to_string(), lead_style));
        col_off = col_off.saturating_add(lead_w as u16);
    }
    if let Some((b_txt, mut b_st, is_todo)) = badge_info {
        if let Some(bg) = row_bg {
            b_st = b_st.bg(bg);
        }
        let bw = UnicodeWidthStr::width(b_txt) as u16;
        if is_todo {
            first_inline_hits.push((col_off, bw.max(2), HitTarget::OnenoteTodoToggle(block_idx)));
        }
        first_prefix.push(Span::styled(b_txt, b_st));
    }

    let mut cont_prefix = vec![Span::styled(sel_marker, sel_marker_style)];
    let mut pad_st = Style::default();
    if let Some(bg) = row_bg {
        pad_st = pad_st.bg(bg);
    }
    if let Some((c_txt, c_st)) = cont_lead {
        cont_prefix.push(Span::styled(c_txt.to_string(), c_st));
        if badge_w > 0 {
            cont_prefix.push(Span::styled(" ".repeat(badge_w), pad_st));
        }
    } else if lead_w + badge_w > 0 {
        cont_prefix.push(Span::styled(" ".repeat(lead_w + badge_w), pad_st));
    }

    let wrapped = wrap_rich_spans(
        spans,
        width,
        WrapPrefix {
            first: &first_prefix,
            cont: &cont_prefix,
        },
        base_style,
        theme,
    );

    for (line_idx, line) in wrapped.into_iter().enumerate() {
        let inline_hits = if line_idx == 0 {
            std::mem::take(&mut first_inline_hits)
        } else {
            SmallVec::new()
        };
        out.push(RenderedLine::with_inline(
            line,
            Some(block_hit),
            inline_hits,
        ));
    }
}

fn style_for_rich_span(span: &RichSpan, base_style: Style, theme: &Theme) -> Style {
    let mut st = base_style;
    if span.style.bold {
        st = st.add_modifier(Modifier::BOLD);
    }
    if span.style.italic {
        st = st.add_modifier(Modifier::ITALIC);
    }
    if span.style.strike {
        st = st.add_modifier(Modifier::CROSSED_OUT);
    }
    if span.style.underline || span.style.link_url.is_some() {
        st = st.add_modifier(Modifier::UNDERLINED);
    }
    if span.style.link_url.is_some() {
        st = st.fg(theme.accent);
    }
    if span.style.code {
        st = st.fg(Color::Rgb(245, 194, 107)).bg(Color::Rgb(36, 38, 48));
    }
    st
}

fn rich_spans_to_ratatui(
    spans: &[RichSpan],
    base_style: Style,
    theme: &Theme,
) -> Vec<Span<'static>> {
    spans
        .iter()
        .map(|sp| Span::styled(sp.text.clone(), style_for_rich_span(sp, base_style, theme)))
        .collect()
}

fn expand_inline_href_spans(spans: &[RichSpan], show_inline_hrefs: bool) -> Vec<RichSpan> {
    if !show_inline_hrefs {
        return spans.to_vec();
    }
    let mut out = Vec::with_capacity(spans.len() * 2);
    for sp in spans {
        out.push(sp.clone());
        if let Some(url) = sp.style.link_url.as_deref() {
            let trimmed = url.trim();
            if !trimmed.is_empty() && !sp.text.contains(trimmed) {
                out.push(RichSpan {
                    text: format!(" ({trimmed})"),
                    style: crate::models::TextStyleFlags::default(),
                });
            }
        }
    }
    out
}

fn wrap_rich_spans(
    spans: &[RichSpan],
    max_width: usize,
    prefix: WrapPrefix<'_>,
    base_style: Style,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let styled = rich_spans_to_ratatui(spans, base_style, theme);
    wrap_styled_spans(&styled, max_width, prefix)
}

/// Renders a crisp Unicode box-drawn table (`┌──┬──┐` / `│  │  │` / `├──┼──┤` / `└──┴──┘`) fit to `max_width`
/// via the shared `bitefoundry_html::layout::render_wrapped_table` primitive (lossless multi-line cells,
/// strict `line.width() <= max_width`, stacked fallback on ultra-narrow viewports).
pub fn render_unicode_table(
    headers: &[Vec<RichSpan>],
    rows: &[Vec<Vec<RichSpan>>],
    selected: bool,
    theme: &Theme,
    max_width: usize,
) -> Vec<Line<'static>> {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return Vec::new();
    }

    let border_style = if selected {
        Style::default().fg(ONENOTE_PURPLE)
    } else {
        theme.muted_style()
    };
    let header_style = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let cell_style = Style::default().fg(theme.fg);

    let has_non_empty_header = headers
        .iter()
        .any(|cell| cell.iter().any(|sp| !sp.text.trim().is_empty()));
    let styled_headers: Vec<Vec<Span<'static>>> = if has_non_empty_header {
        (0..col_count)
            .map(|c| {
                headers
                    .get(c)
                    .map(|cell| rich_spans_to_ratatui(cell, header_style, theme))
                    .unwrap_or_default()
            })
            .collect()
    } else {
        Vec::new()
    };

    let styled_rows: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .map(|row| {
            (0..col_count)
                .map(|c| {
                    row.get(c)
                        .map(|cell| rich_spans_to_ratatui(cell, cell_style, theme))
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();

    let spec = TableSpec {
        headers: &styled_headers,
        rows: &styled_rows,
        alignments: &[],
        border: TableBorder::Box,
        prefix: &[],
        border_style,
        header_style,
        cell_style,
    };
    render_wrapped_table(&spec, max_width)
}

/// Converts a single `OnenoteBlock` back into clean Markdown for surgical block editing (`e`).
pub fn block_to_markdown(block: &OnenoteBlock) -> String {
    let todo_prefix = match &block.tag {
        Some(OnenoteTagKind::Todo { completed: false }) => "- [ ] ",
        Some(OnenoteTagKind::Todo { completed: true }) => "- [x] ",
        _ => "",
    };

    match &block.kind {
        OnenoteBlockKind::Heading { level, spans } => {
            format!(
                "{} {}",
                "#".repeat((*level).clamp(1, 6) as usize),
                spans_to_markdown(spans)
            )
        }
        OnenoteBlockKind::Paragraph { spans } => {
            format!("{todo_prefix}{}", spans_to_markdown(spans))
        }
        OnenoteBlockKind::ListItem {
            ordered,
            index,
            depth,
            spans,
        } => {
            let indent = "  ".repeat(*depth as usize);
            if !todo_prefix.is_empty() {
                format!("{indent}{todo_prefix}{}", spans_to_markdown(spans))
            } else if *ordered {
                format!(
                    "{indent}{}. {}",
                    index.unwrap_or(1),
                    spans_to_markdown(spans)
                )
            } else {
                format!("{indent}- {}", spans_to_markdown(spans))
            }
        }
        OnenoteBlockKind::Quote { spans } => format!("> {}", spans_to_markdown(spans)),
        OnenoteBlockKind::CodeBlock { lang, code } => {
            let l = lang.as_deref().unwrap_or("");
            format!("```{l}\n{code}\n```")
        }
        OnenoteBlockKind::Table { headers, rows } => {
            let cols = headers
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if cols == 0 {
                return String::new();
            }
            let mut md = Vec::new();
            let h_cells: Vec<String> = (0..cols)
                .map(|c| {
                    headers
                        .get(c)
                        .map(|s| spans_to_markdown(s))
                        .unwrap_or_default()
                })
                .collect();
            md.push(format!("| {} |", h_cells.join(" | ")));
            md.push(format!("| {} |", vec!["---"; cols].join(" | ")));
            for r in rows {
                let r_cells: Vec<String> = (0..cols)
                    .map(|c| r.get(c).map(|s| spans_to_markdown(s)).unwrap_or_default())
                    .collect();
                md.push(format!("| {} |", r_cells.join(" | ")));
            }
            md.join("\n")
        }
        OnenoteBlockKind::Image { alt, src, .. } => {
            format!("![{}]({src})", alt.as_deref().unwrap_or("image"))
        }
        OnenoteBlockKind::Attachment { name, src, .. } => format!("[{name}]({src})"),
        OnenoteBlockKind::Divider => "---".to_string(),
    }
}

fn spans_plain_text(spans: &[RichSpan]) -> String {
    let mut out = String::new();
    for s in spans {
        out.push_str(&s.text);
    }
    out
}

fn spans_to_markdown(spans: &[RichSpan]) -> String {
    crate::parser::onenote::spans_to_markdown(spans)
}

fn truncate_clean(text: &str, max_width: usize) -> String {
    crate::ui::chrome::truncate_width(text, max_width)
}

fn short_timestamp(iso: &str) -> String {
    if let (Some(date), Some(time)) = (iso.get(0..10), iso.get(11..16)) {
        format!("{date} {time}")
    } else {
        iso.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{OnenoteResource, OnenoteScope};

    fn sample_summary(title: &str, level: i32, has_todo: bool) -> OnenotePageSummary {
        OnenotePageSummary {
            page_key: format!("me|p-{title}"),
            id: format!("p-{title}"),
            scope: OnenoteScope::Me,
            section_id: "sec-1".to_string(),
            section_name: Some("Meeting Notes".to_string()),
            notebook_id: Some("nb-1".to_string()),
            notebook_name: Some("Engineering".to_string()),
            title: title.to_string(),
            level,
            order: 0,
            created_at: Some("2026-11-15T09:00:00Z".to_string()),
            last_modified_at: Some("2026-11-15T14:20:00Z".to_string()),
            content_url: None,
            web_url: Some("https://onedrive.live.com/onenote".to_string()),
            preview_text: None,
            has_todo,
        }
    }

    #[test]
    fn subpage_indentation_formats_levels_authentically() {
        let p0 = sample_summary("Root Page", 0, false);
        let p0_todo = sample_summary("Todo Page", 0, true);
        let p1 = sample_summary("Sub Page", 1, false);
        let p2 = sample_summary("Nested Page", 2, false);

        assert_eq!(format_page_row_label(&p0), ("• ", "Root Page".to_string()));
        assert_eq!(
            format_page_row_label(&p0_todo),
            ("☐ ", "Todo Page".to_string())
        );
        assert_eq!(
            format_page_row_label(&p1),
            ("  └─ ", "Sub Page".to_string())
        );
        assert_eq!(
            format_page_row_label(&p2),
            ("    └─ ", "Nested Page".to_string())
        );
    }

    #[test]
    fn unicode_box_table_renders_headers_and_rows_cleanly() {
        let headers = vec![
            vec![RichSpan::plain("Service")],
            vec![RichSpan::plain("Status")],
        ];
        let rows = vec![
            vec![
                vec![RichSpan::plain("Teams")],
                vec![RichSpan::plain("Healthy")],
            ],
            vec![
                vec![RichSpan::plain("OneNote")],
                vec![RichSpan::plain("Deployed")],
            ],
        ];
        let rendered = render_unicode_table(&headers, &rows, false, &Theme::default(), 60);
        let plain: String = rendered
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(plain.contains('┌') && plain.contains('┬') && plain.contains('┐'));
        assert!(
            plain.contains("Service") && plain.contains("OneNote") && plain.contains("Deployed")
        );
        assert!(plain.contains('├') && plain.contains('┼') && plain.contains('┤'));
        assert!(plain.contains('└') && plain.contains('┴') && plain.contains('┘'));
    }

    #[test]
    fn note_canvas_renders_tags_todo_hit_targets_code_and_resources() {
        let detail = OnenotePageDetail {
            summary: sample_summary("v0.1.0 Release Notes", 0, true),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks: vec![
                OnenoteBlock {
                    element_id: Some("h1:1".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::Heading {
                        level: 1,
                        spans: vec![RichSpan::plain("Key Goals")],
                    },
                },
                OnenoteBlock {
                    element_id: Some("p:2".to_string()),
                    tag: Some(OnenoteTagKind::Todo { completed: false }),
                    raw_html: None,
                    kind: OnenoteBlockKind::Paragraph {
                        spans: vec![RichSpan::plain("Complete OneNote TUI")],
                    },
                },
                OnenoteBlock {
                    element_id: Some("p:3".to_string()),
                    tag: Some(OnenoteTagKind::Todo { completed: true }),
                    raw_html: None,
                    kind: OnenoteBlockKind::Paragraph {
                        spans: vec![RichSpan::plain("Verify XHTML parser")],
                    },
                },
                OnenoteBlock {
                    element_id: Some("pre:4".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::CodeBlock {
                        lang: Some("rust".to_string()),
                        code: "let ok = true;".to_string(),
                    },
                },
                OnenoteBlock {
                    element_id: Some("img:5".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::Image {
                        resource_index: 0,
                        src: "https://graph.microsoft.com/v1.0/me/onenote/resources/r1/content"
                            .to_string(),
                        alt: Some("Architecture".to_string()),
                        width: Some(800),
                        height: Some(600),
                    },
                },
            ],
            resources: vec![OnenoteResource {
                element_id: Some("img:5".to_string()),
                resource_url: "https://graph.microsoft.com/v1.0/me/onenote/resources/r1/content"
                    .to_string(),
                fullres_url: None,
                mime_type: "image/png".to_string(),
                file_name: Some("arch.png".to_string()),
                is_image: true,
                alt_text: Some("Architecture".to_string()),
            }],
            primary_div_id: Some("div:main".to_string()),
            synced_at: None,
        };

        let (lines, ranges) =
            build_page_canvas_lines(&detail, Some(1), &HashMap::new(), &Theme::default(), 80);
        assert_eq!(ranges.len(), 5);

        let all_text: String = lines
            .iter()
            .map(|r| {
                r.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("v0.1.0 Release Notes"));
        assert!(all_text.contains("☐ Complete OneNote TUI"));
        assert!(all_text.contains("☑ Verify XHTML parser"));
        assert!(all_text.contains("─ rust "));
        assert!(all_text.contains("[IMG #1"));

        // Verify block #1 has inline HitTarget::OnenoteTodoToggle(1)
        let has_todo_hit = lines.iter().any(|r| {
            r.inline_hits
                .iter()
                .any(|&(_, _, t)| t == HitTarget::OnenoteTodoToggle(1))
        });
        assert!(has_todo_hit);

        assert_eq!(
            block_to_markdown(&detail.blocks[1]),
            "- [ ] Complete OneNote TUI"
        );
        assert_eq!(
            block_to_markdown(&detail.blocks[2]),
            "- [x] Verify XHTML parser"
        );
    }

    #[test]
    fn fallback_markdown_and_outbound_underscore_callout() {
        // 1. Plain-text fallback when blocks is empty renders Markdown via bitefoundry_html::markdown
        let detail = OnenotePageDetail {
            summary: sample_summary("Fallback Page", 0, false),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: "# H1\n**bold**".to_string(),
            blocks: Vec::new(),
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        };

        let (lines, ranges) =
            build_page_canvas_lines(&detail, None, &HashMap::new(), &Theme::default(), 80);
        assert!(ranges.is_empty());
        // Skip the 3 header lines (page title `# Fallback Page`, metadata, divider) to inspect body
        let body_text: String = lines
            .iter()
            .skip(3)
            .map(|r| {
                r.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            body_text.contains("H1"),
            "expected H1 in fallback:\n{body_text}"
        );
        assert!(
            body_text.contains("bold"),
            "expected bold in fallback:\n{body_text}"
        );
        assert!(
            !body_text.contains("# "),
            "raw '#' leaked in fallback:\n{body_text}"
        );
        assert!(
            !body_text.contains("**"),
            "raw '**' leaked in fallback:\n{body_text}"
        );

        // 2. Outbound Markdown -> OneNote XHTML via pulldown-cmark:
        //    underscore _italic_ / __bold__, backslash escapes, and GFM Callout (> [!note])
        let outbound_md = "_italic_ __bold__ \\*escaped\\*\n\n> [!note]\n> Callout body text\n\n> [!warning] Inline warning";
        let xhtml = crate::parser::markdown_to_onenote_html_fragment(outbound_md, &[]);
        assert!(
            xhtml.contains("<em>italic</em>"),
            "expected <em>italic</em>, got: {xhtml}"
        );
        assert!(
            xhtml.contains("<strong>bold</strong>"),
            "expected <strong>bold</strong>, got: {xhtml}"
        );
        assert!(
            xhtml.contains("*escaped*") && !xhtml.contains("\\*escaped"),
            "expected backslash escape resolved, got: {xhtml}"
        );
        assert!(
            xhtml.contains(r#"data-callout="note""#)
                && xhtml.contains("border-left:4px solid")
                && xhtml.contains("<strong>NOTE</strong>")
                && xhtml.contains("Callout body text"),
            "expected styled GFM note callout, got: {xhtml}"
        );
        assert!(
            xhtml.contains(r#"data-callout="warning""#)
                && xhtml.contains("<strong>WARNING</strong>")
                && xhtml.contains("Inline warning"),
            "expected styled GFM warning callout, got: {xhtml}"
        );
    }

    #[test]
    fn heading_90_char_korean_and_embedded_newline_wraps_losslessly_at_width_50() {
        let part1 = "가나다라마바사아자차카타파하가나다라마바사아자차카타파하가나다라마바사아자차카타파하가나다라마바사";
        let part2 = "둘째줄한글제목내용가나다라마바사아자차카타파하끝토큰마무리테스트긴제목표시확인완료추가검증문구";
        let full_heading = format!("{part1}\n{part2}");
        assert!(
            full_heading.chars().count() >= 90,
            "heading must be >= 90 chars, got {}",
            full_heading.chars().count()
        );

        let detail = OnenotePageDetail {
            summary: sample_summary("Heading Wrap Test", 0, false),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks: vec![OnenoteBlock {
                element_id: Some("h1:1".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Heading {
                    level: 1,
                    spans: vec![RichSpan::plain(full_heading.clone())],
                },
            }],
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        };

        let width = 50usize;
        let (lines, ranges) =
            build_page_canvas_lines(&detail, None, &HashMap::new(), &Theme::default(), width);
        let &(start, end) = ranges.get(&0).expect("heading block range missing");
        let block_lines = &lines[start..end];

        for (idx, rl) in block_lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "heading line {idx} exceeded width {width}: {} ({:?})",
                rl.line.width(),
                rl.line
            );
        }

        // Exclude underline rule (`═`) and trailing blank separator line.
        let text_lines: Vec<String> = block_lines
            .iter()
            .map(|rl| {
                rl.line
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .filter(|s| !s.trim().is_empty() && !s.contains('═'))
            .collect();

        assert!(
            text_lines.len() >= 4,
            "expected multi-line wrapped heading at width=50, got {} lines: {:?}",
            text_lines.len(),
            text_lines
        );

        // Embedded `\n` must start `part2` on a distinct line after `part1`.
        let part2_line_idx = text_lines
            .iter()
            .position(|l| l.contains("둘째줄한글"))
            .expect("second paragraph after embedded newline missing");
        assert!(
            part2_line_idx > 0,
            "embedded newline must place second part on a subsequent line: {:?}",
            text_lines
        );
        assert!(
            !text_lines[part2_line_idx].contains("카타파하둘째줄"),
            "embedded newline must not be flattened into a single line: {:?}",
            text_lines
        );

        // Lossless character check across all wrapped heading lines.
        let stripped: String = text_lines
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if i == 0 {
                    s.strip_prefix("  # ").unwrap_or(s)
                } else {
                    s.strip_prefix("    ").unwrap_or(s)
                }
            })
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let expected: String = full_heading
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(stripped, expected, "heading text must wrap losslessly");
    }

    #[test]
    fn wide_6_col_table_with_8_line_cell_preserves_all_lines_and_width_invariant() {
        let headers: Vec<Vec<RichSpan>> = (1..=6)
            .map(|c| vec![RichSpan::plain(format!("C{c}"))])
            .collect();
        let eight_line_cell = (1..=8)
            .map(|n| format!("L{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = vec![vec![
            vec![RichSpan::plain("A1")],
            vec![RichSpan::plain(eight_line_cell)],
            vec![RichSpan::plain("A3")],
            vec![RichSpan::plain("A4")],
            vec![RichSpan::plain("A5")],
            vec![RichSpan::plain("END6")],
        ]];

        let width = 60usize;
        let rendered = render_unicode_table(&headers, &rows, false, &Theme::default(), width);
        assert!(!rendered.is_empty());

        for (idx, line) in rendered.iter().enumerate() {
            assert!(
                line.width() <= width,
                "6-col table line {idx} exceeded width {width}: {} ({:?})",
                line.width(),
                line
            );
        }

        let plain: String = rendered
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        // All 6 columns (headers + cells) must be preserved without right-column clipping.
        for tok in [
            "C1", "C2", "C3", "C4", "C5", "C6", "A1", "A3", "A4", "A5", "END6",
        ] {
            assert!(
                plain.contains(tok),
                "missing 6-col table token '{tok}' at width={width}:\n{plain}"
            );
        }

        // Lines 5-8 of the 8-line cell must ALL survive (old `.take(4)` silently dropped them).
        for n in 1..=8 {
            let marker = format!("L{n}");
            assert!(
                plain.contains(&marker),
                "cell line '{marker}' was truncated in 8-line cell:\n{plain}"
            );
        }

        // Also check the full canvas integration (with 2-col selection gutter) keeps `line.width() <= 60`.
        let detail = OnenotePageDetail {
            summary: sample_summary("Wide Table", 0, false),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks: vec![OnenoteBlock {
                element_id: Some("tbl:1".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Table { headers, rows },
            }],
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        };
        let (canvas_lines, _) =
            build_page_canvas_lines(&detail, Some(0), &HashMap::new(), &Theme::default(), width);
        for (idx, rl) in canvas_lines.iter().enumerate() {
            assert!(
                rl.line.width() <= width,
                "canvas table line {idx} exceeded width {width}: {} ({:?})",
                rl.line.width(),
                rl.line
            );
        }
    }

    #[test]
    fn deep_list_chips_code_quote_and_empty_state_satisfy_width_invariant() {
        let detail = OnenotePageDetail {
            summary: sample_summary("Invariants", 0, false),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks: vec![
                OnenoteBlock {
                    element_id: Some("li:1".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::ListItem {
                        ordered: true,
                        index: Some(12),
                        depth: 6,
                        spans: vec![RichSpan::plain(
                            "깊은중첩리스트항목텍스트가좁은폭에서도절대우측경계를넘지않고전량표시된다",
                        )],
                    },
                },
                OnenoteBlock {
                    element_id: Some("q:2".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::Quote {
                        spans: vec![RichSpan::plain("인용문첫줄\n인용문둘째줄긴내용확인테스트")],
                    },
                },
                OnenoteBlock {
                    element_id: Some("pre:3".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::CodeBlock {
                        lang: Some("rust".to_string()),
                        code: "\tlet very_long_identifier_name = \"한글코드문자열테스트\";".to_string(),
                    },
                },
                OnenoteBlock {
                    element_id: Some("img:4".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::Image {
                        resource_index: 0,
                        src: "https://example.com/img.png".to_string(),
                        alt: Some("아주긴이미지대체텍스트설명문구확인용".to_string()),
                        width: Some(1920),
                        height: Some(1080),
                    },
                },
                OnenoteBlock {
                    element_id: Some("att:5".to_string()),
                    tag: None,
                    raw_html: None,
                    kind: OnenoteBlockKind::Attachment {
                        resource_index: 1,
                        src: "https://example.com/report.md".to_string(),
                        name: "quarterly_architecture_review_2026_final_v3.md".to_string(),
                        mime_type: "text/markdown".to_string(),
                    },
                },
            ],
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        };

        for width in [24usize, 36, 50] {
            let (lines, ranges) = build_page_canvas_lines(
                &detail,
                Some(0),
                &HashMap::new(),
                &Theme::default(),
                width,
            );
            for (idx, rl) in lines.iter().enumerate() {
                assert!(
                    rl.line.width() <= width,
                    "width={width} line {idx} overflowed: {} > {width} ({:?})",
                    rl.line.width(),
                    rl.line
                );
            }

            // Image and Attachment chips must wrap into multiple rows at narrow width
            // AND preserve `HitTarget::OnenoteResource` on every wrapped row.
            for &(blk_idx, res_idx) in &[(3usize, 0usize), (4usize, 1usize)] {
                let &(start, end) = ranges.get(&blk_idx).unwrap();
                let chip_rows: Vec<&RenderedLine> = lines[start..end]
                    .iter()
                    .filter(|rl| {
                        !rl.line
                            .spans
                            .iter()
                            .map(|s| s.content.as_ref())
                            .collect::<String>()
                            .trim()
                            .is_empty()
                    })
                    .collect();
                assert!(
                    chip_rows.len() >= 2 || width >= 50,
                    "expected wrapped chip rows at width={width} for block {blk_idx}"
                );
                for row in chip_rows {
                    assert!(
                        row.inline_hits
                            .iter()
                            .any(|&(_, _, t)| t == HitTarget::OnenoteResource(res_idx)),
                        "wrapped chip row missing HitTarget::OnenoteResource({res_idx}) at width={width}"
                    );
                }
            }
        }

        // Empty-state prompt must wrap cleanly within width.
        let empty_detail = OnenotePageDetail {
            summary: sample_summary("Empty", 0, false),
            raw_xhtml: String::new(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks: Vec::new(),
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: None,
        };
        let (empty_lines, _) =
            build_page_canvas_lines(&empty_detail, None, &HashMap::new(), &Theme::default(), 28);
        for (idx, rl) in empty_lines.iter().enumerate() {
            assert!(
                rl.line.width() <= 28,
                "empty page line {idx} overflowed width 28: {}",
                rl.line.width()
            );
        }
    }

    #[test]
    fn incremental_canvas_cache_skips_rebuilds_on_hover_scroll_search_and_reuses_unchanged_blocks()
    {
        use ratatui::{backend::TestBackend, Terminal};

        BLOCK_RENDER_CACHE.with_borrow_mut(BlockRenderCache::clear);
        RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));

        let cfg = crate::config::AppConfig::default();
        let tokens = crate::auth::StoredTokens {
            access_token: "test-token".to_string(),
            refresh_token: None,
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".to_string(),
            tenant_id: "tid".to_string(),
            user_id: Some("u1".to_string()),
            user_display_name: Some("Tester".to_string()),
            user_email: Some("tester@example.com".to_string()),
            auth_mode: "access_token".to_string(),
        };
        let auth = crate::auth::AuthManager::from_tokens(cfg.clone(), tokens);
        let graph = crate::graph::GraphClient::new(cfg.clone(), auth.clone()).unwrap();
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let (focus_tx, _focus_rx) =
            tokio::sync::watch::channel(crate::sync::FocusTarget::default());
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ui_tx, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let sync_ctrl = crate::sync::SyncController::from_channels(focus_tx, cmd_tx);
        let mut app = AppState::new(cfg.clone(), auth, graph, storage, sync_ctrl, ui_tx);
        let mut ui = UiState::from_config(&cfg);

        let page_key = "me|p-cache".to_string();
        let blocks: Vec<OnenoteBlock> = (0..12)
            .map(|i| OnenoteBlock {
                element_id: Some(format!("p:{i}")),
                tag: if i == 1 {
                    Some(OnenoteTagKind::Todo { completed: false })
                } else {
                    None
                },
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: vec![RichSpan::plain(format!(
                        "Block {i} body content for cache test"
                    ))],
                },
            })
            .collect();
        let detail = OnenotePageDetail {
            summary: OnenotePageSummary {
                page_key: page_key.clone(),
                ..sample_summary("Cache Test Page", 0, true)
            },
            raw_xhtml: "<p>test</p>".to_string(),
            body_markdown: String::new(),
            body_plain: String::new(),
            blocks,
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: Some("2026-11-20T00:00:00Z".to_string()),
        };
        app.page_details.insert(page_key.clone(), detail);
        app.set_active_page_key(Some(page_key.clone()));

        let area = Rect::new(0, 0, 80, 14);
        let theme = ui.theme.clone();
        let mut term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();

        // 1. Initial draw renders all 12 unselected blocks + 1 visible selected block (0) = 13.
        let mut hitmap = HitMap::new();
        term.draw(|f| {
            draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
        })
        .unwrap();
        assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 13);
        let initial_segments = Arc::clone(&ui.onenote_canvas_cache.as_ref().unwrap().segments);

        // Verify cell-for-cell equivalence against direct `build_page_canvas_lines` output.
        let (direct_lines, _) = build_page_canvas_lines(
            app.active_page_detail().unwrap(),
            Some(0),
            &HashMap::new(),
            &theme,
            (area.width - 2) as usize,
        );
        let mut direct_term = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        let mut direct_hitmap = HitMap::new();
        direct_term
            .draw(|f| {
                let inner = Rect::new(1, 0, area.width - 2, area.height);
                render_scrolled_lines(
                    f,
                    inner,
                    &direct_lines,
                    0,
                    area.height as usize,
                    &mut direct_hitmap,
                );
            })
            .unwrap();
        let cached_buf = term.backend().buffer();
        let direct_buf = direct_term.backend().buffer();
        for y in 0..area.height {
            for x in 1..(area.width - 1) {
                assert_eq!(
                    cached_buf[(x, y)],
                    direct_buf[(x, y)],
                    "cell mismatch at ({x}, {y})"
                );
            }
        }

        // 2. Hover, scroll, and search query changes cause ZERO cache invalidations & ZERO block renders.
        RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
        ui.hover.set_coords(10, 5);
        ui.onenote_scroll = 2;
        app.search_query = "Block 1".to_string();
        term.draw(|f| {
            draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
        })
        .unwrap();
        assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 0);
        assert!(Arc::ptr_eq(
            &initial_segments,
            &ui.onenote_canvas_cache.as_ref().unwrap().segments
        ));

        // 3. Moving selection to block 1 keeps `CanvasRenderCache` intact (0 page rebuilds) and renders only 1 selected block.
        ui.onenote_selected_block = 1;
        term.draw(|f| {
            draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
        })
        .unwrap();
        assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 1);
        assert!(Arc::ptr_eq(
            &initial_segments,
            &ui.onenote_canvas_cache.as_ref().unwrap().segments
        ));

        // Moving selection back to block 0 is a 100% BlockRenderCache hit (0 renders).
        RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
        ui.onenote_selected_block = 0;
        term.draw(|f| {
            draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
        })
        .unwrap();
        assert_eq!(RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get), 0);

        // 4. Editing a single block (e.g., toggling todo on block 1) re-renders ONLY that 1 block out of 12!
        RENDERED_CANVAS_BLOCKS.with(|c| c.set(0));
        if let Some(d) = app.page_details.get_mut(&page_key) {
            d.blocks[1].tag = Some(OnenoteTagKind::Todo { completed: true });
        }
        app.bump_canvas_gen();
        term.draw(|f| {
            draw_note_canvas(f, area, &mut app, &mut ui, &theme, &mut hitmap);
        })
        .unwrap();
        assert_eq!(
            RENDERED_CANVAS_BLOCKS.with(std::cell::Cell::get),
            1,
            "mutating 1 block must reuse the other 11 cached blocks"
        );
    }
}
