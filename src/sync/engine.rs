use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, watch},
    time,
};

use crate::{config::AppConfig, graph::GraphClient, models::CoreEvent, storage::Storage};

use super::{
    refresh::{run_full_refresh, run_hierarchy_refresh, run_open_page_content_poll},
    schedule::SyncScheduleState,
    section_sync::{run_hydrate_page, run_section_pages_refresh, spawn_prefetch_section_pages},
    ErrorBackoffState, FocusTarget, SyncCommand, SyncController, SyncSharedState,
    AUTO_HOURLY_BUDGET, AUTO_HOURLY_HARD_CAP, STARTUP_HTTP_BUDGET,
};

pub fn spawn_sync_engine(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
) -> SyncController {
    let (focus_tx, focus_rx) = watch::channel(FocusTarget::default());
    let (nudge_tx, nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
    let shared = Arc::new(SyncSharedState::new());

    tokio::spawn(run_sync_loop(
        config, graph, storage, event_tx, focus_rx, nudge_rx, shared,
    ));

    SyncController { focus_tx, nudge_tx }
}

fn drain_matching_pending_commands(
    nudge_rx: &mut mpsc::UnboundedReceiver<SyncCommand>,
    pending: &mut VecDeque<SyncCommand>,
    drop_page_key: Option<&str>,
    drop_section_key: Option<&str>,
) {
    while let Ok(cmd) = nudge_rx.try_recv() {
        let should_drop = match &cmd {
            SyncCommand::HydratePage { page_key } => {
                drop_page_key.is_some_and(|k| k == page_key.as_str())
            }
            SyncCommand::RefreshSectionPages { section_key } => {
                drop_section_key.is_some_and(|k| k == section_key.as_str())
            }
            SyncCommand::NotifyUserActivity => true,
            _ => false,
        };
        if !should_drop {
            pending.push_back(cmd);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_scheduled_due_work_at(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    focus: &FocusTarget,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    schedule: &mut SyncScheduleState,
    now: Instant,
) {
    if shared.is_auth_paused(now) || backoff.is_backed_off(now) {
        let retry_at = backoff
            .next_retry_at()
            .unwrap_or_else(|| now + Duration::from_secs(1))
            .max(now + Duration::from_secs(1));
        if focus.page_key.is_some() && schedule.next_page_poll_at <= now {
            schedule.next_page_poll_at = retry_at;
        }
        if focus.section_key.is_some() && schedule.next_section_poll_at <= now {
            schedule.next_section_poll_at = retry_at;
        }
        if schedule.next_hierarchy_poll_at <= now {
            schedule.next_hierarchy_poll_at = retry_at;
        }
        return;
    }

    let (idle, _) = shared.idle_snapshot(now);

    // Priority 1: Open page content poll (GET /content?includeIDs=true every 15s, even across 2m/10m idle).
    if let Some(page_key) = focus.page_key.as_deref() {
        if now >= schedule.next_page_poll_at {
            schedule.next_page_poll_at = now + schedule.open_page_interval();
            if schedule.can_run_page_poll(now) {
                let page_graph = graph.with_automatic_budget(
                    &schedule.automatic_budget,
                    now,
                    AUTO_HOURLY_HARD_CAP,
                );
                let _ = run_open_page_content_poll(
                    &page_graph,
                    storage,
                    event_tx,
                    page_key,
                    backoff,
                    shared,
                    now,
                )
                .await;
            }
        }
    }

    if shared.is_auth_paused(now) || backoff.is_backed_off(now) {
        return;
    }

    // Priority 2: Active section page-list poll (60s default; probes missing open page once).
    if let Some(sec_key) = focus.section_key.as_deref() {
        if now >= schedule.next_section_poll_at {
            schedule.next_section_poll_at = now + schedule.active_section_interval(idle);
            if schedule.can_run_section_poll(now) {
                let before = graph.http_request_count();
                let section_graph = graph.with_automatic_budget(
                    &schedule.automatic_budget,
                    now,
                    AUTO_HOURLY_BUDGET,
                );
                let _ = run_section_pages_refresh(
                    &section_graph,
                    storage,
                    event_tx,
                    sec_key,
                    focus.page_key.as_deref(),
                    true,
                    backoff,
                    shared,
                    now,
                )
                .await;
                let cost = graph.http_request_count().saturating_sub(before);
                schedule.mark_section_fetched(sec_key, now, true, idle, cost);
            } else {
                schedule.next_section_poll_at = now + Duration::from_secs(60);
            }
        }
    }

    if shared.is_auth_paused(now) || backoff.is_backed_off(now) {
        return;
    }

    // Priority 3: Background hierarchy poll (slowed automatically for heavy/paginated notebooks).
    if now >= schedule.next_hierarchy_poll_at {
        schedule.next_hierarchy_poll_at = now + schedule.hierarchy_interval(idle);
        if schedule.can_run_hierarchy_poll(now) {
            let before = graph.http_request_count();
            let hierarchy_graph =
                graph.with_automatic_budget(&schedule.automatic_budget, now, AUTO_HOURLY_BUDGET);
            let (_ok, synced_secs) = run_hierarchy_refresh(
                &hierarchy_graph,
                storage,
                event_tx,
                true,
                focus.section_key.as_deref(),
                backoff,
                shared,
                now,
            )
            .await;
            let cost = graph.http_request_count().saturating_sub(before);
            schedule.mark_hierarchy_synced(&synced_secs, now, focus, idle, cost);
        } else {
            schedule.next_hierarchy_poll_at = now + Duration::from_secs(60);
        }
    }
}

async fn run_sync_loop(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    event_tx: mpsc::UnboundedSender<CoreEvent>,
    mut focus_rx: watch::Receiver<FocusTarget>,
    mut nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
    shared: Arc<SyncSharedState>,
) {
    let start_now = Instant::now();
    let mut schedule = SyncScheduleState::new(&config, start_now);
    let mut backoff = ErrorBackoffState::new(schedule.open_page_ms);
    let mut last_focus = focus_rx.borrow().clone();
    let mut pending_cmds: VecDeque<SyncCommand> = VecDeque::new();

    loop {
        if let Some(cmd) = pending_cmds.pop_front() {
            if !handle_sync_command(
                cmd,
                &graph,
                &storage,
                &event_tx,
                &mut focus_rx,
                &mut nudge_rx,
                &mut pending_cmds,
                &mut last_focus,
                &mut backoff,
                &shared,
                &mut schedule,
            )
            .await
            {
                break;
            }
            continue;
        }

        let focus_snapshot = focus_rx.borrow().clone();
        let next_wakeup = schedule.next_wakeup(&focus_snapshot);
        let sleep_dur = next_wakeup.saturating_duration_since(Instant::now());

        tokio::select! {
            maybe_cmd = nudge_rx.recv() => {
                match maybe_cmd {
                    None | Some(SyncCommand::Shutdown) => break,
                    Some(cmd) => {
                        if !handle_sync_command(
                            cmd,
                            &graph,
                            &storage,
                            &event_tx,
                            &mut focus_rx,
                            &mut nudge_rx,
                            &mut pending_cmds,
                            &mut last_focus,
                            &mut backoff,
                            &shared,
                            &mut schedule,
                        )
                        .await
                        {
                            break;
                        }
                    }
                }
            }
            changed = focus_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                apply_focus_change(
                    &graph, &storage, &event_tx, &mut focus_rx, &mut nudge_rx,
                    &mut pending_cmds, &mut last_focus, &mut backoff, &shared, &mut schedule,
                ).await;
            }
            _ = time::sleep(sleep_dur) => {
                let now = Instant::now();
                let focus = focus_rx.borrow().clone();
                tokio::select! {
                    changed = focus_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        apply_focus_change(
                            &graph, &storage, &event_tx, &mut focus_rx, &mut nudge_rx,
                            &mut pending_cmds, &mut last_focus, &mut backoff, &shared, &mut schedule,
                        ).await;
                    }
                    urgent = next_page_command(&mut nudge_rx, &mut pending_cmds, &shared) => {
                        match urgent {
                            Some(SyncCommand::Shutdown) | None => break,
                            Some(cmd) => pending_cmds.push_front(cmd),
                        }
                    }
                    () = run_scheduled_due_work_at(
                        &graph, &storage, &event_tx, &focus, &mut backoff, &shared,
                        &mut schedule, now,
                    ) => {}
                }
            }
        }
    }
}

async fn next_page_command(
    nudge_rx: &mut mpsc::UnboundedReceiver<SyncCommand>,
    pending: &mut VecDeque<SyncCommand>,
    shared: &SyncSharedState,
) -> Option<SyncCommand> {
    while let Some(cmd) = nudge_rx.recv().await {
        match cmd {
            SyncCommand::HydratePage { .. } | SyncCommand::Shutdown => return Some(cmd),
            SyncCommand::NotifyUserActivity => shared.record_activity(Instant::now()),
            other => pending.push_back(other),
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn apply_focus_change(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    focus_rx: &mut watch::Receiver<FocusTarget>,
    nudge_rx: &mut mpsc::UnboundedReceiver<SyncCommand>,
    pending: &mut VecDeque<SyncCommand>,
    last_focus: &mut FocusTarget,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    schedule: &mut SyncScheduleState,
) {
    let now = Instant::now();
    shared.record_activity(now);
    let focus = focus_rx.borrow_and_update().clone();
    let section_changed = focus.section_key != last_focus.section_key;
    let page_changed = focus.page_key != last_focus.page_key;
    *last_focus = focus.clone();

    if let Some(page_key) = focus.page_key.as_deref().filter(|_| page_changed) {
        if !schedule.should_coalesce_page_hydrate(page_key, now) {
            if run_hydrate_page(graph, storage, event_tx, page_key).await {
                schedule.mark_page_hydrated(page_key, Instant::now(), true);
            }
        } else {
            let pk_owned = page_key.to_string();
            if let Ok(Some(detail)) = storage
                .blocking(move |s| s.get_onenote_page_detail(&pk_owned))
                .await
            {
                let _ = event_tx.send(CoreEvent::OnenotePageDetailUpdated(Box::new(detail)));
            }
        }
        drain_matching_pending_commands(nudge_rx, pending, Some(page_key), None);
    }
    if let Some(sec_key) = focus.section_key.as_deref().filter(|_| section_changed) {
        if !schedule.should_coalesce_section_fetch(sec_key, now) {
            let before = graph.http_request_count();
            let ok = run_section_pages_refresh(
                graph,
                storage,
                event_tx,
                sec_key,
                focus.page_key.as_deref(),
                false,
                backoff,
                shared,
                now,
            )
            .await;
            let cost = graph.http_request_count().saturating_sub(before);
            schedule.mark_section_fetched(sec_key, Instant::now(), true, Duration::ZERO, cost);
            if ok && !shared.is_auth_paused(Instant::now()) {
                spawn_prefetch_section_pages(
                    graph,
                    storage,
                    &schedule.automatic_budget,
                    AUTO_HOURLY_BUDGET,
                    sec_key,
                    focus.page_key.as_deref(),
                );
            }
        } else {
            let sk_owned = sec_key.to_string();
            let persisted = storage
                .blocking(move |s| s.list_onenote_pages(&sk_owned))
                .await
                .unwrap_or_default();
            let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                section_key: sec_key.to_string(),
                pages: persisted,
                notify_candidate: None,
            });
        }
        drain_matching_pending_commands(nudge_rx, pending, None, Some(sec_key));
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_sync_command(
    cmd: SyncCommand,
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    focus_rx: &mut watch::Receiver<FocusTarget>,
    nudge_rx: &mut mpsc::UnboundedReceiver<SyncCommand>,
    pending_cmds: &mut VecDeque<SyncCommand>,
    last_focus: &mut FocusTarget,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    schedule: &mut SyncScheduleState,
) -> bool {
    let now = Instant::now();
    match cmd {
        SyncCommand::Shutdown => return false,
        SyncCommand::NotifyUserActivity => {
            shared.record_activity(now);
        }
        cmd @ (SyncCommand::Bootstrap | SyncCommand::RefreshAll) => {
            shared.record_activity(now);
            shared.clear_auth_pause();
            let focus = focus_rx.borrow_and_update().clone();
            *last_focus = focus.clone();
            let automatic_graph;
            let bulk_graph = if matches!(cmd, SyncCommand::Bootstrap) {
                automatic_graph = graph.with_automatic_budget(
                    &schedule.automatic_budget,
                    now,
                    STARTUP_HTTP_BUDGET,
                );
                &automatic_graph
            } else {
                graph
            };
            run_full_refresh(
                graph, bulk_graph, storage, event_tx, &focus, backoff, shared, schedule,
            )
            .await;
            let _ = storage
                .blocking(|s| {
                    s.shrink_memory();
                    Ok(())
                })
                .await;
            drain_matching_pending_commands(
                nudge_rx,
                pending_cmds,
                focus.page_key.as_deref(),
                focus.section_key.as_deref(),
            );
        }
        SyncCommand::RefreshHierarchy => {
            shared.record_activity(now);
            let focus = focus_rx.borrow().clone();
            let before = graph.http_request_count();
            let (_ok, synced_secs) =
                run_hierarchy_refresh(graph, storage, event_tx, true, None, backoff, shared, now)
                    .await;
            let _ = storage
                .blocking(|s| {
                    s.shrink_memory();
                    Ok(())
                })
                .await;
            let cost = graph.http_request_count().saturating_sub(before);
            schedule.mark_hierarchy_synced(
                &synced_secs,
                Instant::now(),
                &focus,
                Duration::ZERO,
                cost,
            );
        }
        SyncCommand::RefreshSectionPages { section_key } => {
            shared.record_activity(now);
            let focus = focus_rx.borrow().clone();
            if !schedule.should_coalesce_section_fetch(&section_key, now) {
                let before = graph.http_request_count();
                let ok = run_section_pages_refresh(
                    graph,
                    storage,
                    event_tx,
                    &section_key,
                    focus.page_key.as_deref(),
                    false,
                    backoff,
                    shared,
                    now,
                )
                .await;
                let cost = graph.http_request_count().saturating_sub(before);
                let is_focused = focus.section_key.as_deref() == Some(section_key.as_str());
                schedule.mark_section_fetched(
                    &section_key,
                    Instant::now(),
                    is_focused,
                    Duration::ZERO,
                    cost,
                );
                if ok && is_focused && !shared.is_auth_paused(Instant::now()) {
                    spawn_prefetch_section_pages(
                        graph,
                        storage,
                        &schedule.automatic_budget,
                        AUTO_HOURLY_BUDGET,
                        &section_key,
                        focus.page_key.as_deref(),
                    );
                }
            } else {
                let sk_owned = section_key.clone();
                let persisted = storage
                    .blocking(move |s| s.list_onenote_pages(&sk_owned))
                    .await
                    .unwrap_or_default();
                let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                    section_key: section_key.clone(),
                    pages: persisted,
                    notify_candidate: None,
                });
            }
            drain_matching_pending_commands(nudge_rx, pending_cmds, None, Some(&section_key));
        }
        SyncCommand::HydratePage { page_key } => {
            shared.record_activity(now);
            let focus = focus_rx.borrow().clone();
            if !schedule.should_coalesce_page_hydrate(&page_key, now) {
                let ok = run_hydrate_page(graph, storage, event_tx, &page_key).await;
                if ok {
                    let is_focused = focus.page_key.as_deref() == Some(page_key.as_str());
                    schedule.mark_page_hydrated(&page_key, Instant::now(), is_focused);
                }
            } else {
                let pk_owned = page_key.clone();
                if let Ok(Some(detail)) = storage
                    .blocking(move |s| s.get_onenote_page_detail(&pk_owned))
                    .await
                {
                    let _ = event_tx.send(CoreEvent::OnenotePageDetailUpdated(Box::new(detail)));
                }
            }
            drain_matching_pending_commands(nudge_rx, pending_cmds, Some(&page_key), None);
        }
    }
    true
}
