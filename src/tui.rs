//! TUI entry shell: event loop lifecycle, deadline scheduling, and input/sync orchestration.

#[path = "tui_loop.rs"]
mod loop_io;
#[path = "tui_render.rs"]
mod render;

use std::io;
use std::time::{Duration, Instant};

use anyhow::Result;
use bitefoundry_media::pixel_layer::{flush_kitty_cleanup_if_used, PixelLayerTracker};
#[cfg(windows)]
use bitefoundry_tui_chrome::refresh_cell_px_paused;
use bitefoundry_tui_chrome::{
    earliest_deadline, event_invalidates_hitmap, install_panic_hook, next_loop_deadline,
    register_panic_cleanup, EventReader, FramePacer, TermEventBacklog, BATCH_EVENT_CAP,
    BATCH_TIME_CAP, WHICH_KEY_TIMEOUT,
};
use ratatui::crossterm::event::Event as CrosstermEvent;
use tokio::sync::{mpsc, watch};

use self::loop_io::{
    process_terminal_event_with_burst, spawn_sync_supervisor, EventLoopState, LoopStep,
    SyncSupervisorArgs,
};
#[cfg(test)]
use self::render::pixel_graphics_allowed_for_overlays;
use self::render::{
    cleanup_kitty_on_panic, draw_frame, enter_tui_terminal, flush_pending_terminal_side_effects,
    handle_external_editor_request,
};
use crate::auth::AuthManager;
use crate::config::{AppConfig, Persona};
use crate::graph::GraphClient;
use crate::img_preview;
#[cfg(test)]
use crate::img_preview::ActivePixelGraphic;
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{FocusTarget, SyncCommand, SyncController};
use crate::ui::{
    self, action,
    action::Action,
    app::{AppState, UiMsg, UiState},
    overlays::Overlay,
};

const SPINNER_TICK_INTERVAL: Duration = Duration::from_millis(120);

fn has_active_spinner(app: &AppState, ui: &UiState) -> bool {
    ui.poll_retrying || app.syncing || ui.tasks.first_running().is_some()
}

fn inline_autosave_deadline(ui: &UiState) -> Option<Instant> {
    ui.inline_editor
        .as_ref()
        .filter(|_| ui.overlays.is_empty())
        .and_then(|ed| ed.next_autosave_deadline())
}

fn next_ui_deadline(app: &AppState, ui: &UiState, now: Instant) -> Option<Instant> {
    next_loop_deadline(
        has_active_spinner(app, ui),
        SPINNER_TICK_INTERVAL,
        ui.toasts.next_expiry(),
        ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
        None,
        inline_autosave_deadline(ui),
        now,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutSnapshot {
    overlays_len: usize,
    top_overlay_kind: Option<ui::overlays::OverlayKind>,
    focus: ui::app::Focus,
    zoomed_pane: Option<ui::app::Focus>,
    leader: Option<char>,
    inline_editing: bool,
    inline_editor_scroll: usize,
    show_nav_rail: bool,
    nav_rail_width: Option<u16>,
    page_list_width: Option<u16>,
    page_list_scroll: Option<usize>,
    density: crate::config::DensityMode,
    onenote_scroll: usize,
    onenote_selected_block: usize,
    active_selection_epoch: u64,
    notebooks_len: usize,
    sections_len: usize,
    pages_len: usize,
    term_size: (u16, u16),
}

impl LayoutSnapshot {
    fn capture(app: &AppState, ui: &UiState) -> Self {
        Self {
            overlays_len: ui.overlays.len(),
            top_overlay_kind: ui.overlays.last().map(ui::overlays::Overlay::kind),
            focus: ui.focus,
            zoomed_pane: ui.zoomed_pane,
            leader: ui.leader.map(|l| l.leader),
            inline_editing: ui.inline_editor.is_some(),
            inline_editor_scroll: ui.inline_editor.as_ref().map_or(0, |ed| ed.scroll_offset),
            show_nav_rail: ui.show_nav_rail,
            nav_rail_width: ui.nav_rail_width,
            page_list_width: ui.page_list_width,
            page_list_scroll: ui.page_list_scroll,
            density: ui.density,
            onenote_scroll: ui.onenote_scroll,
            onenote_selected_block: ui.onenote_selected_block,
            active_selection_epoch: app.active_selection_epoch,
            notebooks_len: app.notebooks.len(),
            sections_len: app.sections.len(),
            pages_len: app.pages.len(),
            term_size: (ui.term_width, ui.term_height),
        }
    }
}

pub async fn run(
    config: AppConfig,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_persona(config, Persona::detect(), auth, graph, storage).await
}

pub async fn run_with_persona(
    config: AppConfig,
    persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
) -> Result<()> {
    run_with_persona_and_theme(config, persona, auth, graph, storage, None).await
}

pub async fn run_with_persona_and_theme(
    config: AppConfig,
    persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<&str>,
) -> Result<()> {
    run_with_options(config, persona, auth, graph, storage, theme_override, false).await
}

fn compute_wake_deadline(
    app: &AppState,
    ui: &UiState,
    pacer: &FramePacer,
    dirty: bool,
    next_spinner_at: &mut Option<Instant>,
    now: Instant,
) -> Option<Instant> {
    if !has_active_spinner(app, ui) {
        *next_spinner_at = None;
    } else if next_spinner_at.is_none() {
        *next_spinner_at = Some(now + SPINNER_TICK_INTERVAL);
    }
    let ui_deadline = match *next_spinner_at {
        Some(sp_at) => earliest_deadline(
            Some(sp_at),
            next_loop_deadline(
                false,
                Duration::ZERO,
                ui.toasts.next_expiry(),
                ui.leader.map(|l| l.expiry(WHICH_KEY_TIMEOUT)),
                None,
                inline_autosave_deadline(ui),
                now,
            ),
        ),
        None => next_ui_deadline(app, ui, now),
    };
    let render_deadline = dirty.then(|| pacer.next_render_deadline(now).unwrap_or(now));
    earliest_deadline(ui_deadline, render_deadline)
}

fn handle_loop_tick(
    app: &mut AppState,
    ui: &mut UiState,
    loop_state: &mut EventLoopState,
    next_spinner_at: &mut Option<Instant>,
) {
    let tick_now = Instant::now();
    if ui.toasts.tick(tick_now) {
        loop_state.dirty = true;
    }
    if ui
        .leader
        .is_some_and(|l| l.is_expired(tick_now, WHICH_KEY_TIMEOUT))
    {
        ui.leader = None;
        loop_state.dirty = true;
    }
    if inline_autosave_deadline(ui).is_some_and(|deadline| deadline <= tick_now) {
        app.flush_inline_editor(ui, false);
        loop_state.dirty = true;
    }
    if has_active_spinner(app, ui) {
        if next_spinner_at.is_none_or(|at| tick_now >= at) {
            ui.spinner_tick = ui.spinner_tick.wrapping_add(1);
            *next_spinner_at = Some(tick_now + SPINNER_TICK_INTERVAL);
            loop_state.dirty = true;
        }
    } else {
        *next_spinner_at = None;
    }
}

#[allow(clippy::too_many_arguments)]
async fn drain_pending_events(
    core_rx: &mut mpsc::UnboundedReceiver<CoreEvent>,
    ui_rx: &mut mpsc::UnboundedReceiver<UiMsg>,
    term_ev_rx: &mut mpsc::UnboundedReceiver<CrosstermEvent>,
    term_backlog: &mut TermEventBacklog,
    app: &mut AppState,
    ui: &mut UiState,
    loop_state: &mut EventLoopState,
    need_redraw: &mut bool,
) -> bool {
    let mut should_quit = false;
    while term_backlog.len() < BATCH_EVENT_CAP {
        match term_ev_rx.try_recv() {
            Ok(ev) => term_backlog.push(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                should_quit = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) => break,
        }
    }

    let batch_start = Instant::now();
    let mut drained = 0usize;
    while drained < BATCH_EVENT_CAP
        && batch_start.elapsed() < BATCH_TIME_CAP
        && !ui.editor_requested
        && !*need_redraw
    {
        let mut progressed = false;
        while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
            match core_rx.try_recv() {
                Ok(ev) => {
                    let before = LayoutSnapshot::capture(app, ui);
                    app.handle_core_event(ui, ev);
                    loop_state.dirty = true;
                    drained += 1;
                    progressed = true;
                    if LayoutSnapshot::capture(app, ui) != before {
                        *need_redraw = true;
                        break;
                    }
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    should_quit = true;
                    break;
                }
                Err(mpsc::error::TryRecvError::Empty) => break,
            }
        }
        if should_quit || *need_redraw {
            break;
        }
        while drained < BATCH_EVENT_CAP && batch_start.elapsed() < BATCH_TIME_CAP {
            match ui_rx.try_recv() {
                Ok(msg) => {
                    let before = LayoutSnapshot::capture(app, ui);
                    app.handle_ui_msg(ui, msg);
                    loop_state.dirty = true;
                    drained += 1;
                    progressed = true;
                    if LayoutSnapshot::capture(app, ui) != before {
                        *need_redraw = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if *need_redraw {
            break;
        }
        let remaining = BATCH_EVENT_CAP.saturating_sub(drained);
        for ev in term_backlog.drain_batch(
            remaining,
            BATCH_TIME_CAP.saturating_sub(batch_start.elapsed()),
        ) {
            let invalidates = event_invalidates_hitmap(&ev);
            let before = LayoutSnapshot::capture(app, ui);
            drained += 1;
            progressed = true;
            if matches!(
                process_terminal_event_with_burst(
                    ev,
                    term_backlog,
                    term_ev_rx,
                    app,
                    ui,
                    loop_state
                )
                .await,
                LoopStep::Quit
            ) {
                should_quit = true;
                break;
            }
            if invalidates || LayoutSnapshot::capture(app, ui) != before {
                *need_redraw = true;
                break;
            }
        }
        if should_quit || *need_redraw || !progressed {
            break;
        }
    }
    should_quit
}

async fn finish_writes(
    app: &mut AppState,
    ui: &mut UiState,
    ui_rx: &mut mpsc::UnboundedReceiver<UiMsg>,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let waited = tokio::time::timeout_at(deadline, async {
            for handle in &mut app.in_flight_writes {
                if let Err(err) = handle.await {
                    eprintln!("OneNote write task failed: {err}");
                }
            }
        })
        .await;
        app.in_flight_writes.retain(|h| !h.is_finished());
        // Completing an inline save may dispatch another queued edit.
        while let Ok(msg) = ui_rx.try_recv() {
            app.handle_ui_msg(ui, msg);
        }
        if waited.is_err() {
            anyhow::bail!("Timed out waiting for {} OneNote write(s). Drafts retained. Check OneNote before retrying.", app.in_flight_writes.len());
        }
        if app.in_flight_writes.is_empty() {
            return Ok(());
        }
    }
}

fn save_exit_drafts(app: &mut AppState, ui: &UiState) {
    for overlay in ui.overlays.iter().rev() {
        if let Overlay::OnenoteForm(form) = overlay {
            if let Some((key, entry)) = form.draft_entry_snapshot() {
                if let Err(err) = app.save_draft_entry(key, entry) {
                    eprintln!("Could not save draft to disk: {err}");
                }
            }
        }
    }
    if let Some(ed) = ui
        .inline_editor
        .as_ref()
        .filter(|ed| ed.has_unsaved_edits())
    {
        app.save_draft(
            ed.draft_key(),
            ed.page_title.clone(),
            ed.composer.text().to_string(),
        );
    }
}

pub async fn run_with_options(
    config: AppConfig,
    _persona: Persona,
    auth: AuthManager,
    graph: GraphClient,
    storage: Storage,
    theme_override: Option<&str>,
    no_nerd_fonts: bool,
) -> Result<()> {
    let (mut guard, mut terminal, graphics_caps) = enter_tui_terminal(config.image_protocol)?;
    register_panic_cleanup(cleanup_kitty_on_panic);
    install_panic_hook();

    let (core_tx, mut core_rx) = mpsc::unbounded_channel::<CoreEvent>();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let (proxy_focus_tx, proxy_focus_rx) = watch::channel(FocusTarget::default());
    let (proxy_nudge_tx, proxy_nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let sync_ctrl = SyncController::from_channels(proxy_focus_tx, proxy_nudge_tx);

    let mut ui = UiState::from_config_with_options(&config, theme_override, no_nerd_fonts);
    if let Ok(sz) = terminal.size() {
        ui.term_width = sz.width;
        ui.term_height = sz.height;
    }
    ui.graphics_caps = graphics_caps;
    ui.kitty_keyboard_supported = guard.keyboard_enhancement_enabled();
    let mut app = AppState::new(
        config.clone(),
        auth.clone(),
        graph.clone(),
        storage.clone(),
        sync_ctrl.clone(),
        ui_tx.clone(),
    );
    app.load_cached_initial();

    let mut pixel_tracker = PixelLayerTracker::new();
    draw_frame(&mut terminal, &mut app, &mut ui, &mut pixel_tracker)?;

    spawn_sync_supervisor(SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        proxy_focus_rx,
        proxy_nudge_rx,
    });

    let (term_ev_tx, mut term_ev_rx) = mpsc::unbounded_channel::<CrosstermEvent>();
    let event_reader = EventReader::spawn(move |ev| term_ev_tx.send(ev).is_ok())?;
    let mut pacer = FramePacer::default();
    pacer.mark_rendered(Instant::now());
    let mut loop_state = EventLoopState {
        dirty: false,
        pending_cell_px_refresh: false,
        last_activity_sent: None,
    };
    let mut force_immediate_draw = false;
    let mut next_spinner_at: Option<Instant> = None;
    let mut term_backlog = TermEventBacklog::new();

    loop {
        app.in_flight_writes.retain(|h| !h.is_finished());
        if loop_state.pending_cell_px_refresh {
            loop_state.pending_cell_px_refresh = false;
            #[cfg(windows)]
            refresh_cell_px_paused(Some(&event_reader), &guard, || {
                let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            });
            #[cfg(not(windows))]
            let _ = img_preview::refresh_cell_pixel_size(&mut ui.graphics_caps);
            if matches!(ui.overlays.last(), Some(Overlay::ImagePreview(_))) {
                let _ = action::dispatch(Action::LoadPreviewImage, &mut app, &mut ui);
            }
        }

        if ui.editor_requested {
            ui.editor_requested = false;
            handle_external_editor_request(
                &mut terminal,
                &mut guard,
                &event_reader,
                &mut pixel_tracker,
                &mut app,
                &mut ui,
            );
            loop_state.dirty = true;
            force_immediate_draw = true;
        }

        flush_pending_terminal_side_effects(&mut ui, &guard);

        if loop_state.dirty {
            let now = Instant::now();
            if force_immediate_draw || pacer.next_render_delay(now).is_none() {
                draw_frame(&mut terminal, &mut app, &mut ui, &mut pixel_tracker)?;
                pacer.mark_rendered(Instant::now());
                loop_state.dirty = false;
                force_immediate_draw = false;
            }
        }

        let mut should_quit = false;
        let mut need_redraw = false;
        if term_backlog.is_empty() {
            let wake_deadline = compute_wake_deadline(
                &app,
                &ui,
                &pacer,
                loop_state.dirty,
                &mut next_spinner_at,
                Instant::now(),
            );
            tokio::select! {
                () = async {
                    match wake_deadline {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    handle_loop_tick(&mut app, &mut ui, &mut loop_state, &mut next_spinner_at);
                }
                maybe_core = core_rx.recv() => match maybe_core {
                    Some(ev) => {
                        let before = LayoutSnapshot::capture(&app, &ui);
                        app.handle_core_event(&mut ui, ev);
                        loop_state.dirty = true;
                        need_redraw |= LayoutSnapshot::capture(&app, &ui) != before;
                    }
                    None => should_quit = true,
                },
                maybe_ui = ui_rx.recv() => if let Some(msg) = maybe_ui {
                    let before = LayoutSnapshot::capture(&app, &ui);
                    app.handle_ui_msg(&mut ui, msg);
                    loop_state.dirty = true;
                    need_redraw |= LayoutSnapshot::capture(&app, &ui) != before;
                },
                maybe_ev = term_ev_rx.recv() => match maybe_ev {
                    Some(ev) => term_backlog.push(ev),
                    None => should_quit = true,
                },
            }
        }
        if should_quit {
            break;
        }

        if drain_pending_events(
            &mut core_rx,
            &mut ui_rx,
            &mut term_ev_rx,
            &mut term_backlog,
            &mut app,
            &mut ui,
            &mut loop_state,
            &mut need_redraw,
        )
        .await
        {
            break;
        }
        if need_redraw {
            force_immediate_draw = true;
        }
    }

    let writes = finish_writes(&mut app, &mut ui, &mut ui_rx).await;
    save_exit_drafts(&mut app, &ui);
    app.html_server.shutdown();
    sync_ctrl.request(SyncCommand::Shutdown);
    event_reader.pause();
    drop(event_reader);
    let _ = flush_kitty_cleanup_if_used(&mut io::stdout(), pixel_tracker.was_kitty_used());
    drop(guard);
    writes
}

#[cfg(test)]
#[path = "tui_tests.rs"]
mod tests;
