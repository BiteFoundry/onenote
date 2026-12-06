//! TUI terminal input handlers, paste-burst coalescing, and daemon/local sync supervisor.

use std::time::{Duration, Instant};

use bitefoundry_tui_chrome::{is_actionable_key, PasteBurstDetector, TermEventBacklog};
use ratatui::crossterm::event::{
    Event as CrosstermEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use tokio::sync::{mpsc, watch};

use crate::auth::AuthManager;
use crate::config::AppConfig;
use crate::graph::GraphClient;
use crate::models::CoreEvent;
use crate::storage::Storage;
use crate::sync::{self, FocusTarget, SyncCommand};
use crate::ui::{
    action::{self, Action},
    app::{AppState, UiMsg, UiState},
    event,
    hitmap::{ButtonId, HitTarget},
};

const ACTIVITY_THROTTLE: Duration = Duration::from_secs(5);
const PASTE_BURST_POLL: Duration = Duration::from_millis(2);
const MAX_PASTE_BURST_EVENTS: usize = 4096;

pub(super) enum LoopStep {
    Continue,
    Quit,
}

pub(super) struct EventLoopState {
    pub(super) dirty: bool,
    pub(super) pending_cell_px_refresh: bool,
    pub(super) last_activity_sent: Option<Instant>,
}

pub(super) struct SyncSupervisorArgs {
    pub(super) config: AppConfig,
    pub(super) auth: AuthManager,
    pub(super) graph: GraphClient,
    pub(super) storage: Storage,
    pub(super) core_tx: mpsc::UnboundedSender<CoreEvent>,
    pub(super) ui_tx: mpsc::UnboundedSender<UiMsg>,
    pub(super) proxy_focus_rx: watch::Receiver<FocusTarget>,
    pub(super) proxy_nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
}

fn notify_activity_throttled(app: &AppState, last_activity_sent: &mut Option<Instant>) {
    if last_activity_sent.is_none_or(|t| t.elapsed() >= ACTIVITY_THROTTLE) {
        app.sync_ctrl.request(SyncCommand::NotifyUserActivity);
        *last_activity_sent = Some(Instant::now());
    }
}

pub(super) async fn process_terminal_event_with_burst(
    first_ev: CrosstermEvent,
    backlog: &mut TermEventBacklog,
    events: &mut mpsc::UnboundedReceiver<CrosstermEvent>,
    app: &mut AppState,
    ui: &mut UiState,
    loop_state: &mut EventLoopState,
) -> LoopStep {
    let CrosstermEvent::Key(first_key) = first_ev else {
        return handle_terminal_event(first_ev, app, ui, loop_state);
    };
    if !ui.accepts_text_input() || !PasteBurstDetector::is_candidate_key(&first_key) {
        return handle_terminal_event(CrosstermEvent::Key(first_key), app, ui, loop_state);
    }

    let mut detector = PasteBurstDetector::default();
    detector.push(first_key);
    let mut trailing_event: Option<CrosstermEvent> = None;
    let mut stream_ended = false;

    while detector.len() < MAX_PASTE_BURST_EVENTS {
        let has_enter = detector.has_enter();
        // Events already queued in the backlog arrived before anything still in the channel.
        let next_ev = match backlog.pop().map_or_else(|| events.try_recv(), Ok) {
            Ok(ev) => Some(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                stream_ended = true;
                break;
            }
            Err(mpsc::error::TryRecvError::Empty) => {
                let wait_after_enter =
                    has_enter && (ui.inline_editor.is_none() || !ui.overlays.is_empty());
                if !wait_after_enter {
                    break;
                }
                match tokio::time::timeout(PASTE_BURST_POLL, events.recv()).await {
                    Ok(Some(ev)) => Some(ev),
                    Ok(None) => {
                        stream_ended = true;
                        break;
                    }
                    Err(_) => break,
                }
            }
        };
        match next_ev {
            Some(CrosstermEvent::Key(k)) if !is_actionable_key(k) => continue,
            Some(CrosstermEvent::Key(k)) if PasteBurstDetector::is_candidate_key(&k) => {
                detector.push(k);
            }
            Some(other) => {
                trailing_event = Some(other);
                break;
            }
            None => break,
        }
    }

    match detector.into_paste_or_keys() {
        Ok(coalesced) => {
            notify_activity_throttled(app, &mut loop_state.last_activity_sent);
            loop_state.dirty = true;
            if action::dispatch(Action::Paste(coalesced), app, ui) {
                return LoopStep::Quit;
            }
        }
        Err(keys) => {
            for k in keys {
                if matches!(
                    handle_terminal_event(CrosstermEvent::Key(k), app, ui, loop_state),
                    LoopStep::Quit
                ) {
                    return LoopStep::Quit;
                }
            }
        }
    }

    if let Some(extra) = trailing_event {
        if matches!(
            handle_terminal_event(extra, app, ui, loop_state),
            LoopStep::Quit
        ) {
            return LoopStep::Quit;
        }
    }

    if stream_ended {
        LoopStep::Quit
    } else {
        LoopStep::Continue
    }
}

fn handle_terminal_event(
    ev: CrosstermEvent,
    app: &mut AppState,
    ui: &mut UiState,
    loop_state: &mut EventLoopState,
) -> LoopStep {
    let dirty = &mut loop_state.dirty;
    let last_activity_sent = &mut loop_state.last_activity_sent;
    match ev {
        CrosstermEvent::Key(key) => {
            if let Some(act) = event::resolve_key_with_leader(key, ui) {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(act, app, ui) {
                    return LoopStep::Quit;
                }
            }
        }
        CrosstermEvent::Mouse(mouse) => {
            if !ui.hover.capture_enabled {
                return LoopStep::Continue;
            }
            return handle_mouse_event(mouse, app, ui, loop_state);
        }
        CrosstermEvent::Paste(text) => {
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(Action::Paste(text), app, ui) {
                return LoopStep::Quit;
            }
        }
        CrosstermEvent::Resize(w, h) => {
            ui.term_width = w;
            ui.term_height = h;
            *dirty = true;
            loop_state.pending_cell_px_refresh = true;
        }
        CrosstermEvent::FocusGained => {
            app.sync_ctrl.notify_activity();
            *last_activity_sent = Some(Instant::now());
            app.on_terminal_focus_gained();
        }
        _ => {}
    }
    LoopStep::Continue
}

fn handle_mouse_event(
    mouse: MouseEvent,
    app: &mut AppState,
    ui: &mut UiState,
    loop_state: &mut EventLoopState,
) -> LoopStep {
    let dirty = &mut loop_state.dirty;
    let last_activity_sent = &mut loop_state.last_activity_sent;
    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                -3
            } else {
                3
            };
            let act = if mouse.modifiers.contains(KeyModifiers::CONTROL) {
                Action::MouseZoom {
                    delta,
                    column: mouse.column,
                    row: mouse.row,
                }
            } else if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                Action::MouseScrollHorizontal {
                    delta,
                    column: mouse.column,
                    row: mouse.row,
                }
            } else {
                Action::MouseScroll {
                    delta,
                    column: mouse.column,
                    row: mouse.row,
                }
            };
            notify_activity_throttled(app, last_activity_sent);
            *dirty = true;
            if action::dispatch(act, app, ui) {
                return LoopStep::Quit;
            }
        }
        MouseEventKind::Moved => {
            let prev_pos = ui.hover.pos;
            if !ui.hover.set_coords(mouse.column, mouse.row) {
                return LoopStep::Continue;
            }
            let prev_picker_hover = ui.theme_picker_hover;
            let prev_target = prev_pos.and_then(|p| ui.hitmap.hit(p.y, p.x));
            let next_target = ui.hitmap.hit(mouse.row, mouse.column);
            let prev_link = ui.link_hits.hovered_url(prev_pos).map(str::to_string);
            let next_link = ui.link_hits.hovered_url(ui.hover.pos).map(str::to_string);
            if action::dispatch(
                Action::MouseMove {
                    col: mouse.column,
                    row: mouse.row,
                },
                app,
                ui,
            ) {
                return LoopStep::Quit;
            }
            let is_hover_visual = |t: Option<HitTarget>| {
                matches!(
                    t,
                    Some(
                        HitTarget::PaneDivider(_)
                            | HitTarget::Scrollbar { .. }
                            | HitTarget::Button(
                                ButtonId::ImagePrev
                                    | ButtonId::ImageNext
                                    | ButtonId::ImageZoomOut
                                    | ButtonId::ImageZoomIn
                                    | ButtonId::ImageFit
                                    | ButtonId::ImageProtocol
                            )
                    )
                )
            };
            if prev_picker_hover != ui.theme_picker_hover
                || prev_link != next_link
                || (prev_target != next_target
                    && (is_hover_visual(prev_target) || is_hover_visual(next_target)))
            {
                *dirty = true;
            }
        }
        MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
            let had_active = ui.divider_drag.is_dragging()
                || ui.scrollbar_drag.is_dragging()
                || ui.item_drag.is_engaged()
                || ui.drag_selection.is_pending()
                || ui.drag_selection.is_active();
            if had_active {
                if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                    if matches!(mouse.kind, MouseEventKind::Drag(_)) {
                        notify_activity_throttled(app, last_activity_sent);
                    }
                    *dirty = true;
                    if action::dispatch(act, app, ui) {
                        return LoopStep::Quit;
                    }
                }
            }
        }
        _ => {
            if let Some(act) = event::mouse_to_action(mouse, &ui.hitmap) {
                notify_activity_throttled(app, last_activity_sent);
                *dirty = true;
                if action::dispatch(act, app, ui) {
                    return LoopStep::Quit;
                }
            }
        }
    }
    LoopStep::Continue
}

pub(super) fn spawn_sync_supervisor(args: SyncSupervisorArgs) {
    let SyncSupervisorArgs {
        config,
        auth,
        graph,
        storage,
        core_tx,
        ui_tx,
        mut proxy_focus_rx,
        mut proxy_nudge_rx,
    } = args;
    tokio::spawn(async move {
        let expected_user_id = auth
            .current_tokens()
            .await
            .and_then(|t| t.user_id)
            .filter(|id| !id.is_empty());

        if core_tx.is_closed() {
            return;
        }
        if config.auto_daemon {
            let _ = crate::daemon::ensure_daemon_auto_started(&config).await;
        }
        if core_tx.is_closed() {
            return;
        }

        let mut fell_back_from_daemon = false;
        if let Some(mut conn) =
            crate::daemon::try_connect_tui(&config, expected_user_id.as_deref()).await
        {
            let _ = ui_tx.send(UiMsg::DaemonAttached {
                pid: conn.status.pid,
                sync_busy: conn.status.sync_busy,
            });
            let initial_focus = proxy_focus_rx.borrow_and_update().clone();
            if initial_focus != FocusTarget::default() {
                conn.sync_ctrl.set_focus(initial_focus);
            }
            loop {
                tokio::select! {
                    ev = conn.events_rx.recv() => match ev {
                        Some(core_ev) => {
                            if core_tx.send(core_ev).is_err() {
                                return;
                            }
                        }
                        None => {
                            fell_back_from_daemon = true;
                            break;
                        }
                    },
                    cmd = proxy_nudge_rx.recv() => match cmd {
                        None | Some(SyncCommand::Shutdown) => return,
                        Some(cmd) => conn.sync_ctrl.request(cmd),
                    },
                    changed = proxy_focus_rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        conn.sync_ctrl.set_focus(proxy_focus_rx.borrow_and_update().clone());
                    }
                }
            }
        }

        if core_tx.is_closed() {
            return;
        }

        let local_ctrl = sync::spawn_sync_engine(config, graph, storage, core_tx);
        let _ = ui_tx.send(if fell_back_from_daemon {
            UiMsg::DaemonDetached
        } else {
            UiMsg::StartLocalBootstrap
        });
        let current_focus = proxy_focus_rx.borrow_and_update().clone();
        if current_focus != FocusTarget::default() {
            local_ctrl.set_focus(current_focus);
        }

        loop {
            tokio::select! {
                cmd = proxy_nudge_rx.recv() => match cmd {
                    None | Some(SyncCommand::Shutdown) => {
                        local_ctrl.request(SyncCommand::Shutdown);
                        break;
                    }
                    Some(cmd) => local_ctrl.request(cmd),
                },
                changed = proxy_focus_rx.changed() => {
                    if changed.is_err() {
                        local_ctrl.request(SyncCommand::Shutdown);
                        break;
                    }
                    local_ctrl.set_focus(proxy_focus_rx.borrow_and_update().clone());
                }
            }
        }
    });
}
