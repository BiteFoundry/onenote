use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

use bitefoundry_html::layout::{wrap_styled_spans, WrapPrefix};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use rustc_hash::{FxHashMap, FxHasher};
use smallvec::SmallVec;
use unicode_width::UnicodeWidthStr;

use crate::{
    img_preview::RenderedTerminalImage,
    models::{OnenoteBlockKind, OnenotePageDetail},
    ui::{
        app::{AppState, UiState},
        hitmap::{ButtonId, HitMap, HitTarget, ScrollbarId},
        nav_pane::{ONENOTE_BRAND_BG, ONENOTE_PURPLE},
        theme::Theme,
    },
};

use super::{
    blocks::render_block_into,
    cache::{
        build_page_canvas_cache, build_page_canvas_lines_with_thumb_refs, compute_env_sig,
        render_block_cached_in, BlockRenderEnv, CanvasCacheKey, BLOCK_RENDER_CACHE,
    },
    render_scrolled_canvas,
    rich::{expand_block_hrefs, short_timestamp, truncate_clean},
    RenderedLine,
};

fn draw_empty_canvas_placeholder(frame: &mut Frame, inner: Rect, app: &AppState, theme: &Theme) {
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
}

fn collect_and_request_inline_thumbs(
    app: &mut AppState,
    ui: &mut UiState,
    width: usize,
) -> Vec<(usize, String)> {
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

    thumb_keys
}

fn compute_thumbs_sig(
    thumb_keys: &[(usize, String)],
    image_cache: &HashMap<String, RenderedTerminalImage>,
) -> u64 {
    let mut h = FxHasher::default();
    thumb_keys.len().hash(&mut h);
    for (resource_index, key) in thumb_keys {
        resource_index.hash(&mut h);
        key.hash(&mut h);
        if let Some(img) = image_cache.get(key) {
            img.width_px.hash(&mut h);
            img.height_px.hash(&mut h);
            img.cols.hash(&mut h);
            img.rows.hash(&mut h);
            img.lines.len().hash(&mut h);
        }
    }
    h.finish()
}

#[allow(clippy::too_many_arguments)]
fn ensure_canvas_cache(
    detail: &OnenotePageDetail,
    thumb_keys: &[(usize, String)],
    image_cache: &HashMap<String, RenderedTerminalImage>,
    content_gen: u64,
    theme: &Theme,
    width: usize,
    env_sig: u64,
    ui: &mut UiState,
) {
    let thumbs_sig = compute_thumbs_sig(thumb_keys, image_cache);
    let cache_hit = ui.onenote_canvas_cache.as_ref().is_some_and(|c| {
        c.key.page_key == detail.summary.page_key
            && c.key.content_gen == content_gen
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
        for (resource_index, key) in thumb_keys {
            if let Some(img) = image_cache.get(key) {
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
                content_gen,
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
}

#[allow(clippy::too_many_arguments)]
fn build_selected_block_overlay(
    detail: &OnenotePageDetail,
    thumb_keys: &[(usize, String)],
    image_cache: &HashMap<String, RenderedTerminalImage>,
    block_line_ranges: &HashMap<usize, (usize, usize)>,
    selected_block: usize,
    offset: usize,
    height: usize,
    block_env: BlockRenderEnv<'_>,
) -> Option<(usize, Arc<[RenderedLine]>)> {
    let &(start, end) = block_line_ranges.get(&selected_block)?;
    if end <= offset || start >= offset.saturating_add(height) {
        return None;
    }
    let block = detail.blocks.get(selected_block)?;
    let thumb = match &block.kind {
        OnenoteBlockKind::Image { resource_index, .. } => thumb_keys
            .iter()
            .find(|(ri, _)| ri == resource_index)
            .and_then(|(_, key)| image_cache.get(key).map(|img| (key.as_str(), img))),
        _ => None,
    };
    let lines = BLOCK_RENDER_CACHE.with_borrow_mut(|block_cache| {
        let frame_no = block_cache.frame();
        render_block_cached_in(block_cache, frame_no, block, true, thumb, block_env)
    });
    Some((selected_block, lines))
}

fn draw_canvas_scrollbar(
    frame: &mut Frame,
    area: Rect,
    scroll_metrics: (usize, usize, usize),
    ui: &UiState,
    theme: &Theme,
    hitmap: &mut HitMap,
) {
    let (total_lines, height, offset) = scroll_metrics;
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
}

pub(super) fn draw_note_canvas(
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
        draw_empty_canvas_placeholder(frame, inner, app, theme);
        return None;
    }

    // Lazily fetch/decode inline terminal images when inline_images is enabled,
    // without cloning `OnenotePageDetail` or any `RenderedTerminalImage`.
    let width = inner.width as usize;
    let thumb_keys = collect_and_request_inline_thumbs(app, ui, width);

    let detail = app.active_page_detail()?;
    let env_sig = compute_env_sig(theme, ui.show_inline_hrefs);
    ensure_canvas_cache(
        detail,
        &thumb_keys,
        &app.image_cache,
        app.canvas_content_gen,
        theme,
        width,
        env_sig,
        ui,
    );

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
    let block_env = BlockRenderEnv {
        theme,
        width: width.max(20),
        show_inline_hrefs: ui.show_inline_hrefs,
        env_sig,
    };
    let selected_overlay = build_selected_block_overlay(
        detail,
        &thumb_keys,
        &app.image_cache,
        &cache.block_line_ranges,
        ui.onenote_selected_block,
        offset,
        height,
        block_env,
    );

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

    draw_canvas_scrollbar(
        frame,
        area,
        (total_lines, height, offset),
        ui,
        theme,
        hitmap,
    );

    None
}

pub(super) fn ensure_range_visible(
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

pub(super) fn build_page_header_lines(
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
