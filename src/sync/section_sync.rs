use std::{collections::HashSet, time::Instant};

use futures_util::stream::{self, StreamExt};
use tokio::sync::mpsc;

use crate::{
    graph::{AutomaticRequestBudget, AutomaticRequestBudgetExhausted, GraphClient},
    models::{
        split_onenote_entity_key, CoreEvent, NotificationCandidate, OnenotePageSummary, SyncCursor,
    },
    storage::Storage,
};

use super::{
    refresh::handle_sync_error, resolve_effective_scope, section_pages_cursor_key,
    ErrorBackoffState, SyncSharedState, BUDGETED_SECTION_PAGES_LIMIT, SECTION_PAGES_LIMIT,
    SECTION_PAGE_PREFETCH_CONCURRENCY, SECTION_PAGE_PREFETCH_LIMIT,
};

/// Explicit refreshes read up to `SECTION_PAGES_LIMIT` pages; polls charged to
/// the automatic request budget keep the smaller cap so one large section
/// cannot spend the hourly budget.
pub(super) fn section_pages_limit(graph: &GraphClient) -> usize {
    if graph.has_automatic_budget() {
        BUDGETED_SECTION_PAGES_LIMIT
    } else {
        SECTION_PAGES_LIMIT
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_section_pages_refresh(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    section_key: &str,
    focused_page_key: Option<&str>,
    background: bool,
    backoff: &mut ErrorBackoffState,
    shared: &SyncSharedState,
    now: Instant,
) -> bool {
    let start_epoch = storage.current_mutation_epoch();
    let Ok((scope, section_id)) = split_onenote_entity_key(section_key) else {
        return false;
    };
    let sk_for_keys = section_key.to_string();
    let prev_ids: HashSet<String> = storage
        .blocking(move |s| s.list_onenote_page_keys(&sk_for_keys))
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();

    match graph
        .list_onenote_page_listing(&scope, &section_id, section_pages_limit(graph))
        .await
    {
        Ok(listing) => {
            let (mut pages, has_more) = (listing.pages, listing.has_more);
            // Without page levels, keep the cached subpage hierarchy.
            if !listing.levels_known {
                let sk_owned = section_key.to_string();
                pages = storage
                    .blocking(move |s| {
                        let _ = s.preserve_cached_page_hierarchy(&sk_owned, &mut pages);
                        Ok(pages)
                    })
                    .await
                    .unwrap_or_default();
            }
            // Prune only when Graph confirmed there is nothing past the limit.
            let is_complete = !has_more;
            let mut preserve_page_key: Option<String> = None;
            let mut moved_target: Option<(String, String)> = None;

            // If the currently open page vanished from this section's page list, probe it ONCE
            // with its original scope & page ID to distinguish move vs deletion vs transient error.
            if is_complete {
                if let Some(open_pk) = focused_page_key {
                    let was_in_section = prev_ids.contains(open_pk);
                    let still_in_list = pages.iter().any(|p| p.page_key == open_pk);
                    let locally_touched = storage.page_created_since(open_pk, start_epoch)
                        || storage.page_deleted_since(open_pk, start_epoch);
                    if was_in_section && !still_in_list && !locally_touched {
                        let pk_lookup = open_pk.to_string();
                        let cached_summary = storage
                            .blocking(move |s| s.get_onenote_page_summary(&pk_lookup))
                            .await
                            .ok()
                            .flatten();
                        let Ok((page_scope, raw_page_id)) =
                            resolve_effective_scope(open_pk, cached_summary.as_ref())
                        else {
                            return false;
                        };
                        match graph
                            .get_onenote_page_summary(&page_scope, &raw_page_id, cached_summary)
                            .await
                        {
                            Ok(mut fresh_summary) => {
                                let new_sec_key = fresh_summary
                                    .scope
                                    .make_entity_key(&fresh_summary.section_id);
                                if !fresh_summary.section_id.trim().is_empty()
                                    && new_sec_key != section_key
                                {
                                    // Relocate the last good XHTML and index atomically with the
                                    // summary. A transient replacement failure cannot blank them.
                                    let pk_move = open_pk.to_string();
                                    let stored = storage
                                        .blocking(move |s| {
                                            match s.get_onenote_page_detail(&pk_move).ok().flatten()
                                            {
                                                Some(mut detail) => {
                                                    fresh_summary.preview_text =
                                                        detail.summary.preview_text.clone();
                                                    fresh_summary.has_todo =
                                                        detail.summary.has_todo;
                                                    detail.summary = fresh_summary;
                                                    s.upsert_onenote_page_detail(&detail)
                                                }
                                                None => s.upsert_onenote_pages(&[fresh_summary]),
                                            }
                                        })
                                        .await;
                                    if stored.is_ok() {
                                        moved_target = Some((open_pk.to_string(), new_sec_key));
                                    } else {
                                        preserve_page_key = Some(open_pk.to_string());
                                    }
                                } else {
                                    // Still belongs to this section (eventual consistency lag).
                                    preserve_page_key = Some(open_pk.to_string());
                                }
                            }
                            Err(err) if crate::graph::onenote::is_not_found_error(&err) => {
                                // Confirmed deleted (404/410): use existing cache + search cleanup.
                                if !storage.page_mutated_since(open_pk, start_epoch) {
                                    let pk_del = open_pk.to_string();
                                    let _ = storage
                                        .blocking(move |s| s.delete_onenote_page(&pk_del))
                                        .await;
                                }
                            }
                            Err(err) => {
                                // Transient failure: preserve last read result without pruning.
                                preserve_page_key = Some(open_pk.to_string());
                                handle_sync_error(err, graph, event_tx, backoff, shared, now).await;
                            }
                        }
                    }
                }
            }

            // Guard against in-flight local page creates/edits/deletes after `start_epoch`.
            let mut preserve_keys = storage.pages_protected_since(start_epoch);
            if let Some(ref pk) = preserve_page_key {
                preserve_keys.insert(pk.clone());
            }
            let filtered_pages: Vec<OnenotePageSummary> = pages
                .iter()
                .filter(|p| {
                    !storage.page_deleted_since(&p.page_key, start_epoch)
                        && !storage.page_mutated_since(&p.page_key, start_epoch)
                })
                .cloned()
                .collect();

            let notify_candidate = if background && !prev_ids.is_empty() {
                find_new_page_notification(&prev_ids, &filtered_pages)
            } else {
                None
            };
            let sk_owned = section_key.to_string();
            let focused_pk_owned = focused_page_key.map(str::to_string);
            let persisted = storage
                .blocking(move |s| {
                    let _ = s.reconcile_onenote_section_pages_preserving_set(
                        &sk_owned,
                        &filtered_pages,
                        is_complete,
                        &preserve_keys,
                        focused_pk_owned.as_deref(),
                    );
                    let prev_delta = s
                        .get_sync_cursor(&section_pages_cursor_key(&sk_owned))
                        .ok()
                        .flatten()
                        .and_then(|c| c.delta_link);
                    let _ = s.upsert_sync_cursor(&SyncCursor {
                        scope_key: section_pages_cursor_key(&sk_owned),
                        delta_link: prev_delta,
                        history_next_link: None,
                        last_synced_at: chrono::Utc::now().to_rfc3339(),
                    });
                    Ok(s.list_onenote_pages(&sk_owned).unwrap_or(filtered_pages))
                })
                .await
                .unwrap_or_default();
            if preserve_page_key.is_none() && backoff.record_success() {
                let _ = event_tx.send(CoreEvent::SyncStateChanged {
                    busy: false,
                    summary: "Synced".to_string(),
                });
            }
            let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                section_key: section_key.to_string(),
                pages: persisted,
                notify_candidate,
            });

            if let Some((moved_pk, new_sec_key)) = moved_target {
                let new_sec_for_db = new_sec_key.clone();
                let (moved_detail, new_pages) = storage
                    .blocking(move |s| {
                        let detail = s.get_onenote_page_detail(&moved_pk).ok().flatten();
                        let new_pages = s.list_onenote_pages(&new_sec_for_db).unwrap_or_default();
                        Ok((detail, new_pages))
                    })
                    .await
                    .unwrap_or((None, Vec::new()));
                if let Some(detail) = moved_detail {
                    let _ = event_tx.send(CoreEvent::OnenotePageDetailUpdated(Box::new(detail)));
                }
                let _ = event_tx.send(CoreEvent::OnenotePagesUpdated {
                    section_key: new_sec_key,
                    pages: new_pages,
                    notify_candidate: None,
                });
            }
            true
        }
        Err(err) => {
            handle_sync_error(err, graph, event_tx, backoff, shared, now).await;
            false
        }
    }
}

pub(super) async fn run_hydrate_page(
    graph: &GraphClient,
    storage: &Storage,
    event_tx: &mpsc::UnboundedSender<CoreEvent>,
    page_key: &str,
) -> bool {
    let start_epoch = storage.current_mutation_epoch();
    let pk_lookup = page_key.to_string();
    let summary_hint = storage
        .blocking(move |s| s.get_onenote_page_summary(&pk_lookup))
        .await
        .ok()
        .flatten();
    let prev_section_key = summary_hint
        .as_ref()
        .filter(|s| !s.section_id.trim().is_empty())
        .map(|s| s.scope.make_entity_key(&s.section_id));
    let Ok((scope, raw_id)) = resolve_effective_scope(page_key, summary_hint.as_ref()) else {
        return false;
    };
    match graph
        .get_onenote_page_detail(&scope, &raw_id, summary_hint)
        .await
    {
        Ok(detail) => {
            if storage.page_mutated_since(page_key, start_epoch) {
                return true;
            }
            let detail_for_db = detail.clone();
            let _ = storage
                .blocking(move |s| s.upsert_onenote_page_detail(&detail_for_db))
                .await;
            let _ = event_tx.send(CoreEvent::OnenotePageDetailUpdated(Box::new(detail)));
            true
        }
        Err(err) => {
            if err.is::<AutomaticRequestBudgetExhausted>() {
                return false;
            }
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
            }
            let _ = event_tx.send(CoreEvent::SyncError(format!(
                "Failed to load OneNote page: {err}"
            )));
            false
        }
    }
}

/// Quietly warms SQLite with up to `SECTION_PAGE_PREFETCH_LIMIT` uncached pages in the
/// active section so switching pages with `j`/`k` renders immediately from cache.
pub(super) fn spawn_prefetch_section_pages(
    graph: &GraphClient,
    storage: &Storage,
    budget: &AutomaticRequestBudget,
    budget_limit: usize,
    section_key: &str,
    skip_page_key: Option<&str>,
) {
    let budgeted_graph = graph.with_automatic_budget(budget, Instant::now(), budget_limit);
    let storage = storage.clone();
    let section_key = section_key.to_string();
    let skip_page_key = skip_page_key.map(str::to_string);
    tokio::spawn(async move {
        let Ok(candidates) = storage
            .blocking(move |s| {
                let pages = s.list_onenote_pages(&section_key)?;
                let candidates: Vec<OnenotePageSummary> = pages
                    .into_iter()
                    .filter(|p| skip_page_key.as_deref() != Some(p.page_key.as_str()))
                    .filter(|p| !p.section_id.trim().is_empty())
                    .filter(|p| {
                        s.get_onenote_page_detail(&p.page_key)
                            .ok()
                            .flatten()
                            .is_none()
                    })
                    .take(SECTION_PAGE_PREFETCH_LIMIT)
                    .collect();
                Ok(candidates)
            })
            .await
        else {
            return;
        };
        if candidates.is_empty() {
            return;
        }

        stream::iter(candidates)
            .for_each_concurrent(SECTION_PAGE_PREFETCH_CONCURRENCY, |summary| {
                let graph = budgeted_graph.clone();
                let storage = storage.clone();
                async move {
                    let pk = summary.page_key.clone();
                    let start_epoch = storage.current_mutation_epoch();
                    let Ok((scope, raw_id)) = resolve_effective_scope(&pk, Some(&summary)) else {
                        return;
                    };
                    if let Ok(detail) = graph
                        .get_onenote_page_detail_content_only(&scope, &raw_id, summary)
                        .await
                    {
                        if !storage.page_mutated_since(&pk, start_epoch)
                            && !storage.page_deleted_since(&pk, start_epoch)
                        {
                            let _ = storage
                                .blocking(move |s| s.upsert_onenote_page_detail(&detail))
                                .await;
                        }
                    }
                }
            })
            .await;
    });
}

pub(super) fn find_new_page_notification(
    prev_keys: &HashSet<String>,
    pages: &[OnenotePageSummary],
) -> Option<NotificationCandidate> {
    pages
        .iter()
        .find(|p| !prev_keys.contains(&p.page_key))
        .map(|p| NotificationCandidate {
            item_id: p.page_key.clone(),
            section_name: p
                .section_name
                .clone()
                .unwrap_or_else(|| "OneNote".to_string()),
            title: p.title.clone(),
            preview: p.preview_text.clone().unwrap_or_default(),
        })
}
