use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

use bitefoundry_tui_chrome::cache::{FrameLruCache, SegmentedLineStream};
use ratatui::text::Line;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHasher};

use crate::{
    img_preview::RenderedTerminalImage,
    models::{OnenoteBlock, OnenoteBlockKind, OnenotePageDetail, OnenoteTagKind, RichSpan},
    ui::{hitmap::HitTarget, theme::Theme},
};

use super::{
    blocks::render_block_into, canvas::build_page_header_lines, rich::expand_block_hrefs,
    RenderedLine,
};

const BLOCK_RENDER_CACHE_MAX: usize = 1024;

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

/// Cached rendered canvas segments and block-to-line index ranges for the active OneNote page.
#[derive(Debug, Clone)]
pub struct CanvasRenderCache {
    pub key: CanvasCacheKey,
    pub stream: SegmentedLineStream<RenderedLine, Option<usize>>,
    pub block_line_ranges: HashMap<usize, (usize, usize)>,
    pub total_lines: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct BlockRenderKey {
    block_hash: u64,
    pub(super) env_sig: u64,
    width: u16,
    selected: bool,
}

pub(super) type BlockRenderCache =
    FrameLruCache<BlockRenderKey, Arc<[RenderedLine]>, FxBuildHasher>;

thread_local! {
    pub(super) static BLOCK_RENDER_CACHE: RefCell<BlockRenderCache> = RefCell::new(
        FrameLruCache::with_capacity_and_hasher(BLOCK_RENDER_CACHE_MAX, FxBuildHasher)
    );
    #[cfg(test)]
    pub(super) static RENDERED_CANVAS_BLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn compute_env_sig(theme: &Theme, show_inline_hrefs: bool) -> u64 {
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

pub(super) fn compute_block_hash(
    block: &OnenoteBlock,
    thumb: Option<(&str, &RenderedTerminalImage)>,
) -> u64 {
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

pub(super) fn remap_block_hit(target: HitTarget, block_idx: usize) -> HitTarget {
    match target {
        HitTarget::OnenoteBlock(_) => HitTarget::OnenoteBlock(block_idx),
        HitTarget::OnenoteTodoToggle(_) => HitTarget::OnenoteTodoToggle(block_idx),
        other => other,
    }
}

#[derive(Clone, Copy)]
pub(super) struct BlockRenderEnv<'a> {
    pub(super) theme: &'a Theme,
    pub(super) width: usize,
    pub(super) show_inline_hrefs: bool,
    pub(super) env_sig: u64,
}

pub(super) fn render_block_cached_in(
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
    if let Some(hit) = cache.get_cloned(&key, frame) {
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

pub(super) fn build_page_canvas_cache(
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
    let mut builder = SegmentedLineStream::<RenderedLine, Option<usize>>::builder();
    let mut ranges: HashMap<usize, (usize, usize)> = HashMap::with_capacity(detail.blocks.len());
    builder.push_segment(None, Arc::from(header_lines));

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
                let start = builder.total_lines();
                let thumb = match &block.kind {
                    OnenoteBlockKind::Image { resource_index, .. } => {
                        cached_thumbs.get(resource_index).copied()
                    }
                    _ => None,
                };
                let block_lines =
                    render_block_cached_in(block_cache, frame_no, block, false, thumb, block_env);
                let end = builder.push_segment(Some(block_idx), block_lines);
                ranges.insert(block_idx, (start, end));
            }
        });
    }

    let total_lines = builder.total_lines();
    CanvasRenderCache {
        key,
        stream: builder.build(),
        block_line_ranges: ranges,
        total_lines,
    }
}

pub(super) fn build_page_canvas_lines_with_thumb_refs(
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
