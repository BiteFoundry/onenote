use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

use crate::{
    graph::{AutomaticRequestBudgetExhausted, GraphClient},
    models::{CoreEvent, OnenotePageSummary, POLL_RETRY_SUMMARY},
    storage::Storage,
};

use super::{
    classify_sync_error,
    hierarchy::sync_hierarchy_and_sections_inner,
    resolve_effective_scope,
    schedule::SyncScheduleState,
    section_sync::{run_hydrate_page, run_section_pages_refresh, spawn_prefetch_section_pages},
    ErrorBackoffState, FocusTarget, SyncErrorKind, SyncSharedState, AUTH_EXPIRY_PAUSE_SECS,
    AUTO_HOURLY_BUDGET, STARTUP_HTTP_BUDGET,
};

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_full_refresh(
    focused_graph: &GraphClient,
    bulk_graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    focus: &FocusTarget,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    schedule: &mut SyncScheduleState,
) {
    let now = Instant::now();
    let _ = event_tx.send(CoreEvent::SyncStateChanged {
        busy: true,
        summary: "Syncing OneNote...".to_string(),
    });

    // Prioritize profile, focused section & open page concurrently BEFORE bulk hierarchy
    // so large accounts cannot exhaust `STARTUP_HTTP_BUDGET` before the user's active view loads.
    let auth_paused = shared.is_auth_paused(Instant::now());
    let me_fut = async {
        if let Ok(me) = focused_graph.get_me().await {
            let _ = event_tx.send(CoreEvent::ProfileLoaded(me));
        }
    };
    let focused_sec_fut = async {
        if let Some(sec_key) = focus.section_key.as_deref() {
            if !auth_paused {
                let before_s = focused_graph.http_request_count();
                let ok = run_section_pages_refresh(
                    focused_graph,
                    storage,
                    event_tx,
                    sec_key,
                    focus.page_key.as_deref(),
                    false,
                    backoff,
                    shared,
                    Instant::now(),
                )
                .await;
                let cost_s = focused_graph.http_request_count().saturating_sub(before_s);
                (ok, Some((sec_key.to_string(), cost_s)))
            } else {
                (false, None)
            }
        } else {
            (true, None)
        }
    };
    let focused_page_fut = async {
        if let Some(page_key) = focus.page_key.as_deref() {
            if auth_paused {
                (false, None)
            } else {
                let ok = run_hydrate_page(focused_graph, storage, event_tx, page_key).await;
                (ok, ok.then(|| page_key.to_string()))
            }
        } else {
            (true, None)
        }
    };

    let ((), (focused_pages_ok, synced_sec_info), (hydrate_ok, hydrated_page_key)) =
        tokio::join!(me_fut, focused_sec_fut, focused_page_fut);

    let synced_focused_sec = if let Some((sec_key, cost_s)) = synced_sec_info {
        schedule.mark_section_fetched(&sec_key, Instant::now(), true, Duration::ZERO, cost_s);
        Some(sec_key)
    } else {
        None
    };
    if let Some(page_key) = hydrated_page_key {
        schedule.mark_page_hydrated(&page_key, Instant::now(), true);
    }

    let (hierarchy_ok, synced_secs) = if shared.is_auth_paused(Instant::now()) {
        (false, HashSet::new())
    } else {
        let before_h = bulk_graph.http_request_count();
        let res = run_hierarchy_refresh(
            bulk_graph,
            storage,
            event_tx,
            false,
            synced_focused_sec.as_deref(),
            backoff,
            shared,
            now,
        )
        .await;
        let cost_h = bulk_graph.http_request_count().saturating_sub(before_h);
        schedule.mark_hierarchy_synced(&res.1, Instant::now(), focus, Duration::ZERO, cost_h);
        res
    };

    // If no section was focused at start (e.g. cold start with empty cache), sync the first discovered section.
    let pages_ok = if synced_focused_sec.is_some() {
        focused_pages_ok
    } else {
        let target_sec = storage
            .blocking(|s| {
                Ok(s.list_onenote_sections(None)
                    .ok()
                    .and_then(|secs| secs.into_iter().next().map(|sec| sec.section_key)))
            })
            .await
            .ok()
            .flatten();
        if let Some(sec_key) = target_sec {
            if !hierarchy_ok && shared.is_auth_paused(Instant::now()) {
                false
            } else if synced_secs.contains(&sec_key) {
                let sk_owned = sec_key.clone();
                let persisted = storage
                    .blocking(move |s| s.list_onenote_pages(&sk_owned))
                    .await
                    .unwrap_or_default();
                let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                    section_key: sec_key,
                    pages: persisted,
                    notify_candidate: None,
                });
                true
            } else {
                let before_s = focused_graph.http_request_count();
                let ok = run_section_pages_refresh(
                    focused_graph,
                    storage,
                    event_tx,
                    &sec_key,
                    focus.page_key.as_deref(),
                    false,
                    backoff,
                    shared,
                    Instant::now(),
                )
                .await;
                let cost_s = focused_graph.http_request_count().saturating_sub(before_s);
                schedule.mark_section_fetched(
                    &sec_key,
                    Instant::now(),
                    false,
                    Duration::ZERO,
                    cost_s,
                );
                ok
            }
        } else {
            true
        }
    };

    if pages_ok && !shared.is_auth_paused(Instant::now()) {
        if let Some(sec_key) = synced_focused_sec
            .as_deref()
            .or(focus.section_key.as_deref())
        {
            let budget_limit = if bulk_graph.has_automatic_budget() {
                STARTUP_HTTP_BUDGET
            } else {
                AUTO_HOURLY_BUDGET
            };
            spawn_prefetch_section_pages(
                focused_graph,
                storage,
                &schedule.automatic_budget,
                budget_limit,
                sec_key,
                focus.page_key.as_deref(),
            );
        }
    }

    if hierarchy_ok && pages_ok && hydrate_ok {
        let _ = event_tx.send(CoreEvent::SyncStateChanged {
            busy: false,
            summary: "Synced".to_string(),
        });
    } else if backoff.is_degraded() {
        let _ = event_tx.send(CoreEvent::SyncStateChanged {
            busy: false,
            summary: POLL_RETRY_SUMMARY.to_string(),
        });
    } else if bulk_graph.has_automatic_budget()
        && pages_ok
        && hydrate_ok
        && !shared.is_auth_paused(Instant::now())
    {
        // Bulk hierarchy hit startup cap, while focused section & page succeeded cleanly.
        let _ = event_tx.send(CoreEvent::SyncStateChanged {
            busy: false,
            summary: "Synced".to_string(),
        });
    } else {
        let _ = event_tx.send(CoreEvent::SyncStateChanged {
            busy: false,
            summary: "Sync failed".to_string(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_hierarchy_refresh(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    incremental: bool,
    skip_recent_section_key: Option<&str>,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    now: Instant,
) -> (bool, HashSet<String>) {
    match sync_hierarchy_and_sections_inner(graph, storage, !incremental, skip_recent_section_key)
        .await
    {
        Ok(outcome) => {
            if backoff.record_success() {
                let _ = event_tx.send(CoreEvent::SyncStateChanged {
                    busy: false,
                    summary: "Synced".to_string(),
                });
            }
            let (notebooks, section_groups, sections) = storage
                .blocking(|s| {
                    Ok((
                        s.list_onenote_notebooks().unwrap_or_default(),
                        s.list_onenote_section_groups().unwrap_or_default(),
                        s.list_onenote_sections(None).unwrap_or_default(),
                    ))
                })
                .await
                .unwrap_or_default();
            let _ = event_tx.send(CoreEvent::OnenoteHierarchyUpdated {
                notebooks,
                section_groups,
                sections,
            });
            (true, outcome.synced_section_keys)
        }
        Err(err) => {
            handle_sync_error(err, graph, event_tx, backoff, shared, now).await;
            (false, HashSet::new())
        }
    }
}

/// Steady-state open-page poll: fetches ONLY `GET /{scope}/pages/{id}/content?includeIDs=true`.
/// If XHTML is unchanged vs cached storage, exits immediately (1 HTTP call).
/// Reuses a known summary for edits. The section lane checks the page's location.
pub(super) async fn run_open_page_content_poll(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    page_key: &str,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    now: Instant,
) -> bool {
    let start_epoch = storage.current_mutation_epoch();
    let pk_lookup = page_key.to_string();
    let (cached_detail, cached_summary) = storage
        .blocking(move |s| {
            let detail = s.get_onenote_page_detail(&pk_lookup).ok().flatten();
            let summary = detail
                .as_ref()
                .map(|d| d.summary.clone())
                .or_else(|| s.get_onenote_page_summary(&pk_lookup).ok().flatten());
            Ok((detail, summary))
        })
        .await
        .unwrap_or((None, None));
    let prev_section_key = cached_summary
        .as_ref()
        .filter(|s| !s.section_id.trim().is_empty())
        .map(|s| s.scope.make_entity_key(&s.section_id));
    let Ok((scope, raw_id)) = resolve_effective_scope(page_key, cached_summary.as_ref()) else {
        return false;
    };

    match graph.get_onenote_page_content_xhtml(&scope, &raw_id).await {
        Ok(raw_xhtml) => {
            if backoff.record_success() {
                let _ = event_tx.send(CoreEvent::SyncStateChanged {
                    busy: false,
                    summary: "Synced".to_string(),
                });
            }
            if storage.page_mutated_since(page_key, start_epoch) {
                return true;
            }
            if let Some(ref existing) = cached_detail {
                if existing.raw_xhtml == raw_xhtml {
                    return true;
                }
            }

            let summary = match cached_summary {
                Some(summary) if !summary.section_id.trim().is_empty() => summary,
                hint => match graph
                    .get_onenote_page_summary(&scope, &raw_id, hint.clone())
                    .await
                {
                    Ok(fresh) => fresh,
                    Err(err) if crate::graph::onenote::is_not_found_error(&err) => {
                        if !storage.page_mutated_since(page_key, start_epoch) {
                            let pk_del = page_key.to_string();
                            let _ = storage
                                .blocking(move |s| s.delete_onenote_page(&pk_del))
                                .await;
                        }
                        return false;
                    }
                    Err(_) => hint.unwrap_or_else(|| OnenotePageSummary {
                        page_key: scope.make_entity_key(&raw_id),
                        id: raw_id.clone(),
                        scope: scope.clone(),
                        section_id: String::new(),
                        section_name: None,
                        notebook_id: None,
                        notebook_name: None,
                        title: "(Untitled)".to_string(),
                        level: 0,
                        order: 0,
                        created_at: None,
                        last_modified_at: None,
                        content_url: None,
                        web_url: None,
                        preview_text: None,
                        has_todo: false,
                    }),
                },
            };

            if storage.page_mutated_since(page_key, start_epoch) {
                return true;
            }
            let Ok(detail) = storage
                .blocking(move |s| {
                    let detail =
                        crate::parser::onenote::parse_onenote_page_xhtml(summary, &raw_xhtml);
                    s.upsert_onenote_page_detail(&detail)?;
                    Ok(detail)
                })
                .await
            else {
                return false;
            };
            let _ = event_tx.send(CoreEvent::OnenotePageDetailUpdated(Box::new(detail)));
            true
        }
        Err(err) => {
            if crate::graph::onenote::is_not_found_error(&err)
                && !storage.page_mutated_since(page_key, start_epoch)
            {
                let pk_del = page_key.to_string();
                let sec_lookup = prev_section_key.clone();
                let persisted = storage
                    .blocking(move |s| {
                        let _ = s.delete_onenote_page(&pk_del);
                        Ok(sec_lookup
                            .as_deref()
                            .map(|sk| s.list_onenote_pages(sk).unwrap_or_default()))
                    })
                    .await
                    .ok()
                    .flatten();
                if let (Some(sec_key), Some(pages)) = (prev_section_key, persisted) {
                    let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                        section_key: sec_key,
                        pages,
                        notify_candidate: None,
                    });
                }
            } else {
                // Transient failure: preserve last read result and back off normally.
                handle_sync_error(err, graph, event_tx, backoff, shared, now).await;
            }
            false
        }
    }
}

pub(super) async fn handle_sync_error(
    err: anyhow::Error,
    graph: &GraphClient,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    now: Instant,
) {
    if err.is::<AutomaticRequestBudgetExhausted>() {
        return;
    }
    match classify_sync_error(&err) {
        SyncErrorKind::Unauthorized401 => {
            let _ = backoff.record_success();
            shared.pause_auth(now, Duration::from_secs(AUTH_EXPIRY_PAUSE_SECS));
            let _ = event_tx.send(CoreEvent::SyncError(format!(
                "Authentication required: {err}"
            )));
        }
        SyncErrorKind::Forbidden403 => {
            let _ = backoff.record_success();
            let tok = graph.auth().current_tokens().await.map(|t| t.access_token);
            let msg = crate::auth::explain_graph_permission_error(&err.to_string(), tok.as_deref())
                .unwrap_or_else(|| err.to_string());
            let _ = event_tx.send(CoreEvent::SyncError(msg));
        }
        SyncErrorKind::Transient => {
            let entered_degraded = backoff.record_transient_failure(now);
            if entered_degraded {
                let _ = event_tx.send(CoreEvent::SyncStateChanged {
                    busy: false,
                    summary: POLL_RETRY_SUMMARY.to_string(),
                });
            }
        }
    }
}
