//! TUI terminal setup, frame drawing, pixel-layer reconciliation, and external editor suspension.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufWriter, Stdout, Write};

use anyhow::Result;
use bitefoundry_media::pixel_layer::{
    clamp_pixel_rect_above_status, emit_pixel_payloads, erase_pixel_plan,
    flush_kitty_cleanup_if_used, parse_pixel_key, PixelLayerTracker,
};
use bitefoundry_tui_chrome::{
    is_safe_terminal_area, mark_always_update_rects, open_resilient_terminal,
    run_with_suspended_tui, EventReader, SafeCursorBackend, SyncGuard, TerminalGuard,
    TerminalOptions,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Position, Rect};
use ratatui::Terminal;

use crate::config::ImageProtocolPreference;
use crate::img_preview::{self, ActivePixelGraphic, RenderedTerminalImage, TerminalGraphicsCaps};
use crate::ui::{
    self,
    app::{AppState, UiState},
    composer,
    overlays::Overlay,
};

pub(super) type TuiTerminal = Terminal<SafeCursorBackend<CrosstermBackend<BufWriter<Stdout>>>>;

pub(super) fn cleanup_kitty_on_panic() {
    let mut stdout = io::stdout();
    let _ = flush_kitty_cleanup_if_used(&mut stdout, false);
}

/// Overlay Z-order guard: allows modal pixel graphics only when `ImagePreview` or `HtmlPreview`
/// is the top-most overlay, and blocks all pixel graphics whenever another modal sits on top.
pub(super) fn pixel_graphics_allowed_for_overlays(overlays: &[Overlay], cache_key: &str) -> bool {
    if overlays.is_empty() {
        !cache_key.starts_with("hd:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::ImagePreview(_))) {
        !cache_key.starts_with("inline:") && !cache_key.starts_with("html:")
    } else if matches!(overlays.last(), Some(Overlay::HtmlPreview(_))) {
        cache_key.starts_with("html:")
    } else {
        false
    }
}

fn cached_map_payload_len(
    cache: &HashMap<String, RenderedTerminalImage>,
    cache_key: &str,
    fit_cols: u16,
    fit_rows: u16,
) -> Option<usize> {
    if fit_cols == 0 || fit_rows == 0 {
        return None;
    }
    let parsed = parse_pixel_key(cache_key);
    let rendered = cache.get(parsed.base_key)?;
    if !rendered.protocol.is_pixel() {
        return None;
    }
    if parsed.crop.is_some() || rendered.cols > fit_cols || rendered.rows > fit_rows {
        if rendered.has_scroll_backing()
            || (rendered.cols <= fit_cols
                && rendered.rows <= fit_rows
                && rendered.pixel_payload.is_some())
        {
            Some(rendered.pixel_payload.as_ref().map_or(0, String::len))
        } else {
            None
        }
    } else {
        rendered.pixel_payload.as_ref().map(String::len)
    }
}

fn resolve_map_payload<'a>(
    cache: &'a HashMap<String, RenderedTerminalImage>,
    cache_key: &str,
    fit_cols: u16,
    fit_rows: u16,
) -> Option<Cow<'a, str>> {
    if fit_cols == 0 || fit_rows == 0 {
        return None;
    }
    let parsed = parse_pixel_key(cache_key);
    let rendered = cache.get(parsed.base_key)?;
    if !rendered.protocol.is_pixel() {
        return None;
    }
    if let Some((sx, sy, vw, vh)) = parsed.crop {
        let eff_vw = vw.min(fit_cols);
        let eff_vh = vh.min(fit_rows);
        rendered
            .viewport_pixel_payload(sx, sy, eff_vw, eff_vh)
            .map(|(p, _, _)| Cow::Owned(p))
            .or_else(|| {
                if rendered.cols <= eff_vw && rendered.rows <= eff_vh {
                    rendered.pixel_payload.as_deref().map(Cow::Borrowed)
                } else {
                    None
                }
            })
    } else if rendered.cols <= fit_cols && rendered.rows <= fit_rows {
        rendered.pixel_payload.as_deref().map(Cow::Borrowed)
    } else {
        rendered
            .viewport_pixel_payload(0, 0, fit_cols, fit_rows)
            .map(|(p, _, _)| Cow::Owned(p))
    }
}

pub(super) fn enter_tui_terminal(
    image_protocol: ImageProtocolPreference,
) -> Result<(TerminalGuard, TuiTerminal, TerminalGraphicsCaps)> {
    // Enter raw mode & alternate screen (without mouse capture yet) so Windows ConPTY
    // snapshots the original shell mode before probing graphics & cell pixel dimensions.
    let guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: false,
        bracketed_paste: cfg!(not(windows)),
        focus_change: true,
        keyboard_enhancement: true,
    })?;
    let graphics_caps = img_preview::probe_terminal_graphics_caps(image_protocol);
    guard.set_mouse_capture(true)?;

    let mut terminal = open_resilient_terminal(BufWriter::with_capacity(64 * 1024, io::stdout()))?;
    terminal.hide_cursor()?;
    terminal.clear()?;
    Ok((guard, terminal, graphics_caps))
}

pub(super) fn flush_pending_terminal_side_effects(ui: &mut UiState, guard: &TerminalGuard) {
    if ui.mouse_capture_sync_needed {
        ui.mouse_capture_sync_needed = false;
        let _ = guard.set_mouse_capture(ui.hover.capture_enabled);
    }
    if let Some(seq) = ui.pending_osc52.take() {
        let mut stdout = io::stdout();
        let _ = stdout.write_all(seq.as_bytes());
        let _ = stdout.flush();
    }
}

pub(super) fn draw_frame(
    terminal: &mut TuiTerminal,
    app: &mut AppState,
    ui: &mut UiState,
    pixel_tracker: &mut PixelLayerTracker,
) -> Result<()> {
    let size = terminal.size()?;
    if !is_safe_terminal_area(Rect::new(0, 0, size.width, size.height)) {
        return Ok(());
    }

    let sync_guard = SyncGuard::begin()?;
    terminal.autoresize()?;
    let cursor_pos = {
        let mut frame = terminal.get_frame();
        ui::draw(&mut frame, app, ui)
    };

    let mut desired: Vec<ActivePixelGraphic> = Vec::new();
    let mut desired_pg_indices: Vec<usize> = Vec::new();
    for (pg_idx, pg) in ui.pending_pixel_graphics.iter().enumerate() {
        if !pixel_graphics_allowed_for_overlays(&ui.overlays, &pg.cache_key) {
            continue;
        }
        let Some(clamped) = clamp_pixel_rect_above_status(pg.rect, ui.term_width, ui.term_height)
        else {
            continue;
        };
        let Some(payload_len) = pg.preencoded_payload.as_ref().map(String::len).or_else(|| {
            cached_map_payload_len(
                &app.image_cache,
                &pg.cache_key,
                clamped.width,
                clamped.height,
            )
        }) else {
            continue;
        };
        desired.push(ActivePixelGraphic::new(
            pg.cache_key.clone(),
            clamped,
            pg.protocol,
            payload_len,
        ));
        desired_pg_indices.push(pg_idx);
    }

    let term_size = (ui.term_width, ui.term_height);
    let plan = pixel_tracker.plan_transition(&desired, term_size);

    if plan.erase_and_redraw {
        let _ = erase_pixel_plan(terminal.backend_mut().inner_mut(), &plan, term_size)?;
        mark_always_update_rects(terminal.current_buffer_mut(), &plan.erase_rects);
        ui.active_pixel_graphic = None;
    }

    let apply_cursor = (!plan.emit_desired)
        .then_some(cursor_pos)
        .flatten()
        .map(|(cx, cy)| Position::new(cx, cy));
    let completed = terminal.apply_buffer_with_cursor(apply_cursor)?;
    ui.last_frame_buf = (ui.drag_selection.is_pending() || ui.drag_selection.is_active())
        .then(|| completed.buffer.clone());

    let pending_ref = &ui.pending_pixel_graphics;
    let img_cache = &app.image_cache;
    let committed = emit_pixel_payloads(
        terminal.backend_mut().inner_mut(),
        &desired,
        &plan,
        |idx, graphic| -> Option<Cow<'_, str>> {
            let pg = pending_ref.get(desired_pg_indices[idx])?;
            if let Some(ref preencoded) = pg.preencoded_payload {
                Some(Cow::Borrowed(preencoded.as_str()))
            } else {
                resolve_map_payload(
                    img_cache,
                    &graphic.cache_key,
                    graphic.rect.width,
                    graphic.rect.height,
                )
            }
        },
    )?;

    ui.active_pixel_graphic = committed
        .first()
        .map(|g| (g.cache_key.clone(), g.rect, g.protocol));
    pixel_tracker.commit_with_plan(committed, term_size, &plan);

    if plan.emit_desired {
        if let Some((cx, cy)) = cursor_pos {
            let _ = terminal.show_cursor();
            let _ = terminal.set_cursor_position((cx, cy));
        } else {
            let _ = terminal.hide_cursor();
        }
        let _ = terminal.backend_mut().flush();
    }

    sync_guard.finish()?;
    Ok(())
}

pub(super) fn handle_external_editor_request(
    terminal: &mut TuiTerminal,
    guard: &mut TerminalGuard,
    event_reader: &EventReader,
    pixel_tracker: &mut PixelLayerTracker,
    app: &mut AppState,
    ui: &mut UiState,
) {
    let mut stdout = io::stdout();
    let _ = flush_kitty_cleanup_if_used(&mut stdout, pixel_tracker.was_kitty_used());
    pixel_tracker.clear();
    ui.active_pixel_graphic = None;

    let initial_body = match ui.overlays.last() {
        Some(Overlay::OnenoteForm(form)) => form.body.clone(),
        _ => ui
            .inline_editor
            .as_ref()
            .map(|ed| ed.composer.text().to_string())
            .unwrap_or_default(),
    };
    let result = run_with_suspended_tui(terminal, guard, Some(event_reader), || {
        composer::external_edit(&initial_body)
    });
    let _ = guard.set_mouse_capture(ui.hover.capture_enabled);

    match result {
        Ok(edited) => {
            if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
                form.body = edited;
            } else if let Some(ref mut ed) = ui.inline_editor {
                ed.composer.load_text(&edited);
                ed.mark_dirty();
                app.flush_inline_editor(ui, false);
            }
            ui.info("Updated OneNote Markdown from external editor");
        }
        Err(err) => ui.error(format!("External editor error: {err}")),
    }
}
