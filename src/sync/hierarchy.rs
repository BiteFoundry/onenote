use std::collections::HashSet;

use anyhow::Result;
use futures_util::stream::{self, StreamExt};

use crate::{
    graph::{
        onenote::{OnenotePageListing, ScopedNotebooksResult, ScopedSectionsResult},
        GraphClient,
    },
    models::{
        OnenoteNotebook, OnenotePageDetail, OnenotePageSummary, OnenoteSection,
        OnenoteSectionGroup, SyncCursor,
    },
    storage::Storage,
};

use super::{
    classify_sync_error, resolve_effective_scope, section_pages_cursor_key,
    section_sync::section_pages_limit, OnenoteBootstrapSummary, SyncErrorKind,
    BACKGROUND_MAX_REHYDRATE, BACKGROUND_MAX_SECTIONS, BOOTSTRAP_MAX_SECTIONS,
    BOOTSTRAP_SECTION_CONCURRENCY, INACTIVE_SECTION_STALE_SECS, MAX_REHYDRATE_PER_SYNC,
};

/// Performs an initial OneNote sync: reconciles notebooks, section groups, sections,
/// and syncs pages across all accessible sections (bounded concurrency).
pub async fn bootstrap_onenote(
    graph: &GraphClient,
    storage: &Storage,
) -> Result<OnenoteBootstrapSummary> {
    Ok(
        sync_hierarchy_and_sections_inner(graph, storage, true, None)
            .await?
            .summary,
    )
}

pub(super) struct HierarchySyncOutcome {
    pub(super) summary: OnenoteBootstrapSummary,
    pub(super) synced_section_keys: HashSet<String>,
}

#[cfg(test)]
pub(super) async fn sync_hierarchy_and_sections(
    graph: &GraphClient,
    storage: &Storage,
    force_all_sections: bool,
) -> Result<OnenoteBootstrapSummary> {
    Ok(
        sync_hierarchy_and_sections_inner(graph, storage, force_all_sections, None)
            .await?
            .summary,
    )
}

/// One section and the result of listing its pages (pages, whether more exist).
type SectionPagesFetch = (OnenoteSection, Result<OnenotePageListing>);

type ReconciledHierarchy = (
    Vec<OnenoteNotebook>,
    Vec<OnenoteSectionGroup>,
    Vec<OnenoteSection>,
    Vec<Option<SyncCursor>>,
);

async fn reconcile_fetched_hierarchy(
    storage: &Storage,
    mut nb_res: ScopedNotebooksResult,
    mut sec_res: ScopedSectionsResult,
    start_epoch: u64,
) -> Result<ReconciledHierarchy> {
    storage
        .blocking(move |s| {
            // Guard against in-flight local notebook/section creations that completed after `start_epoch`.
            if s.hierarchy_mutated_since(start_epoch) {
                let created_nbs = s.notebooks_created_since(start_epoch);
                if !created_nbs.is_empty() {
                    if let Ok(local_nbs) = s.list_onenote_notebooks() {
                        for nb in local_nbs {
                            if created_nbs.contains(&nb.notebook_key)
                                && !nb_res
                                    .notebooks
                                    .iter()
                                    .any(|existing| existing.notebook_key == nb.notebook_key)
                            {
                                nb_res.notebooks.push(nb);
                            }
                        }
                    }
                }
                let created_secs = s.sections_created_since(start_epoch);
                if !created_secs.is_empty() {
                    if let Ok(local_secs) = s.list_onenote_sections(None) {
                        for sec in local_secs {
                            if created_secs.contains(&sec.section_key)
                                && !sec_res
                                    .sections
                                    .iter()
                                    .any(|existing| existing.section_key == sec.section_key)
                            {
                                sec_res.sections.push(sec);
                            }
                        }
                    }
                }
            }

            let reconciled_scopes: HashSet<String> = nb_res
                .complete_scopes
                .intersection(&sec_res.complete_scopes)
                .cloned()
                .collect();
            if !reconciled_scopes.is_empty() {
                s.reconcile_onenote_hierarchy_for_scopes(
                    &nb_res.notebooks,
                    &sec_res.section_groups,
                    &sec_res.sections,
                    &reconciled_scopes,
                )?;
            } else {
                s.reconcile_onenote_notebooks_for_scopes(
                    &nb_res.notebooks,
                    &nb_res.complete_scopes,
                )?;
                s.reconcile_onenote_sections_for_scopes(
                    &sec_res.section_groups,
                    &sec_res.sections,
                    &sec_res.complete_scopes,
                )?;
            }

            let cursors: Vec<Option<SyncCursor>> = sec_res
                .sections
                .iter()
                .map(|sec| {
                    s.get_sync_cursor(&section_pages_cursor_key(&sec.section_key))
                        .ok()
                        .flatten()
                })
                .collect();

            Ok((
                nb_res.notebooks,
                sec_res.section_groups,
                sec_res.sections,
                cursors,
            ))
        })
        .await
}

fn select_sections_to_sync(
    sections: &[OnenoteSection],
    cursors: Vec<Option<SyncCursor>>,
    force_all_sections: bool,
    skip_recent_section_key: Option<&str>,
) -> Vec<OnenoteSection> {
    let now = chrono::Utc::now();
    let mut ordered_sections: Vec<(&OnenoteSection, Option<SyncCursor>, bool)> = sections
        .iter()
        .zip(cursors)
        .map(|(s, cur)| {
            let modified_changed = cur.as_ref().is_none_or(|c| {
                s.last_modified_at.is_none()
                    || c.delta_link.as_deref() != s.last_modified_at.as_deref()
            });
            (s, cur, modified_changed)
        })
        .collect();
    ordered_sections.sort_by(|(a, cur_a, mod_a), (b, cur_b, mod_b)| {
        let prio = |s: &OnenoteSection| {
            if s.is_default && s.scope.is_personal() {
                0u8
            } else if s.scope.is_personal() {
                1u8
            } else {
                2u8
            }
        };
        let sync_ts_a = cur_a
            .as_ref()
            .map(|c| c.last_synced_at.as_str())
            .unwrap_or("");
        let sync_ts_b = cur_b
            .as_ref()
            .map(|c| c.last_synced_at.as_str())
            .unwrap_or("");
        mod_b
            .cmp(mod_a)
            .then_with(|| prio(a).cmp(&prio(b)))
            .then_with(|| sync_ts_a.cmp(sync_ts_b))
    });

    let iter = ordered_sections
        .into_iter()
        .filter_map(|(sec, cursor, modified_changed)| {
            if skip_recent_section_key == Some(sec.section_key.as_str()) {
                // Only the active-section path can confirm that a missing open page moved.
                return None;
            }
            if force_all_sections {
                return Some(sec.clone());
            }
            let needs_sync = match cursor {
                None => true,
                Some(cur) => {
                    let stale_by_age = chrono::DateTime::parse_from_rfc3339(&cur.last_synced_at)
                        .ok()
                        .is_some_and(|dt| {
                            now.signed_duration_since(dt.with_timezone(&chrono::Utc))
                                .num_seconds()
                                >= INACTIVE_SECTION_STALE_SECS
                        });
                    modified_changed || stale_by_age
                }
            };
            needs_sync.then(|| sec.clone())
        });

    let section_cap = if force_all_sections {
        usize::MAX
    } else if skip_recent_section_key.is_some() {
        BACKGROUND_MAX_SECTIONS
    } else {
        BOOTSTRAP_MAX_SECTIONS
    };
    iter.take(section_cap).collect()
}

async fn persist_fetched_section_pages(
    storage: &Storage,
    fetched_ok: Vec<(OnenoteSection, OnenotePageListing)>,
    start_epoch: u64,
    rehydrate_cap: usize,
) -> Result<(usize, usize, Vec<String>, HashSet<String>)> {
    storage
        .blocking(move |s| {
            let mut pages_synced = 0usize;
            let mut sections_succeeded = 0usize;
            let mut invalidated_pages: Vec<String> = Vec::new();
            let mut succeeded_sections: Vec<(OnenoteSection, Vec<OnenotePageSummary>, bool)> =
                Vec::with_capacity(fetched_ok.len());
            let mut synced_section_keys: HashSet<String> = HashSet::with_capacity(fetched_ok.len());

            for (sec, mut listing) in fetched_ok {
                // Without page levels, keep the cached subpage hierarchy.
                if !listing.levels_known {
                    let _ = s.preserve_cached_page_hierarchy(&sec.section_key, &mut listing.pages);
                }
                synced_section_keys.insert(sec.section_key.clone());
                succeeded_sections.push((sec, listing.pages, listing.has_more));
            }

            // Pass 1: Upsert all fetched pages across succeeded sections first so pages moved
            // between sections update their `section_key` in place without losing cached `detail_json`.
            // Guard against in-flight local page deletions/mutations started after `start_epoch`.
            let protected_pages = s.pages_protected_since(start_epoch);
            for (sec, pages, _has_more) in &succeeded_sections {
                let filtered_pages: Vec<OnenotePageSummary> = pages
                    .iter()
                    .filter(|p| {
                        !s.page_deleted_since(&p.page_key, start_epoch)
                            && !s.page_mutated_since(&p.page_key, start_epoch)
                    })
                    .cloned()
                    .collect();
                let invalidated = s.reconcile_onenote_section_pages_returning_invalidated(
                    &sec.section_key,
                    &filtered_pages,
                    false,
                )?;
                for pk in invalidated {
                    if invalidated_pages.len() < rehydrate_cap && !invalidated_pages.contains(&pk) {
                        invalidated_pages.push(pk);
                    }
                }
                pages_synced += filtered_pages.len();
                sections_succeeded += 1;
            }

            // Pass 2: Prune deleted pages only for sections whose full page list was fetched,
            // while preserving any pages created/mutated locally after `start_epoch`.
            for (sec, pages, has_more) in &succeeded_sections {
                if !has_more {
                    let filtered_pages: Vec<OnenotePageSummary> = pages
                        .iter()
                        .filter(|p| !s.page_deleted_since(&p.page_key, start_epoch))
                        .cloned()
                        .collect();
                    s.prune_onenote_section_pages_preserving_set(
                        &sec.section_key,
                        &filtered_pages,
                        &protected_pages,
                    )?;
                }
                let _ = s.upsert_sync_cursor(&SyncCursor {
                    scope_key: section_pages_cursor_key(&sec.section_key),
                    delta_link: sec.last_modified_at.clone(),
                    history_next_link: None,
                    last_synced_at: chrono::Utc::now().to_rfc3339(),
                });
            }

            Ok((
                pages_synced,
                sections_succeeded,
                invalidated_pages,
                synced_section_keys,
            ))
        })
        .await
}

async fn rehydrate_invalidated_pages(
    graph: &GraphClient,
    storage: &Storage,
    invalidated_pages: Vec<String>,
    start_epoch: u64,
) {
    if invalidated_pages.is_empty() {
        return;
    }
    let rehydrate_results: Vec<Option<OnenotePageDetail>> =
        stream::iter(invalidated_pages.into_iter().map(|pk| async move {
            let pk_lookup = pk.clone();
            let hint = storage
                .blocking(move |s| s.get_onenote_page_summary(&pk_lookup))
                .await
                .ok()
                .flatten();
            let (scope, raw_id) = resolve_effective_scope(&pk, hint.as_ref()).ok()?;
            graph
                .get_onenote_page_detail(&scope, &raw_id, hint)
                .await
                .ok()
        }))
        .buffer_unordered(BOOTSTRAP_SECTION_CONCURRENCY)
        .collect()
        .await;
    let details: Vec<OnenotePageDetail> = rehydrate_results.into_iter().flatten().collect();
    if !details.is_empty() {
        let _ = storage
            .blocking(move |s| {
                for detail in &details {
                    if !s.page_mutated_since(&detail.summary.page_key, start_epoch) {
                        let _ = s.upsert_onenote_page_detail(detail);
                    }
                }
                Ok(())
            })
            .await;
    }
}

pub(super) async fn sync_hierarchy_and_sections_inner(
    graph: &GraphClient,
    storage: &Storage,
    force_all_sections: bool,
    skip_recent_section_key: Option<&str>,
) -> Result<HierarchySyncOutcome> {
    let start_epoch = storage.current_mutation_epoch();
    let (nb_res, sec_res) = graph.list_all_accessible_hierarchy_scoped(true).await?;
    let (notebooks, section_groups, sections, cursors) =
        reconcile_fetched_hierarchy(storage, nb_res, sec_res, start_epoch).await?;

    let sections_to_sync = select_sections_to_sync(
        &sections,
        cursors,
        force_all_sections,
        skip_recent_section_key,
    );
    let attempted_sections = sections_to_sync.len();
    let page_limit = section_pages_limit(graph);
    let results: Vec<SectionPagesFetch> =
        stream::iter(sections_to_sync.into_iter().map(|sec| async move {
            let res = graph
                .list_onenote_page_listing(&sec.scope, &sec.id, page_limit)
                .await;
            (sec, res)
        }))
        .buffer_unordered(BOOTSTRAP_SECTION_CONCURRENCY)
        .collect()
        .await;

    let mut auth_err: Option<anyhow::Error> = None;
    let mut first_err: Option<anyhow::Error> = None;
    let mut fetched_ok: Vec<(OnenoteSection, OnenotePageListing)> = Vec::new();
    let rehydrate_cap = if force_all_sections {
        MAX_REHYDRATE_PER_SYNC
    } else {
        BACKGROUND_MAX_REHYDRATE
    };

    for (sec, pages_res) in results {
        match pages_res {
            Ok(listing) => fetched_ok.push((sec, listing)),
            Err(err) => {
                if classify_sync_error(&err) == SyncErrorKind::Unauthorized401 && auth_err.is_none()
                {
                    auth_err = Some(err);
                } else if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    let (pages_synced, sections_succeeded, invalidated_pages, synced_section_keys) =
        persist_fetched_section_pages(storage, fetched_ok, start_epoch, rehydrate_cap).await?;

    rehydrate_invalidated_pages(graph, storage, invalidated_pages, start_epoch).await;

    if let Some(err) = auth_err {
        return Err(err);
    }
    if attempted_sections > 0 && sections_succeeded == 0 {
        if let Some(err) = first_err {
            return Err(err);
        }
    }

    let _ = storage
        .blocking(move |s| {
            s.upsert_sync_cursor(&SyncCursor {
                scope_key: "onenote:hierarchy".to_string(),
                delta_link: None,
                history_next_link: None,
                last_synced_at: chrono::Utc::now().to_rfc3339(),
            })
        })
        .await;

    Ok(HierarchySyncOutcome {
        summary: OnenoteBootstrapSummary {
            notebooks: notebooks.len(),
            section_groups: section_groups.len(),
            sections: sections.len(),
            pages: pages_synced,
        },
        synced_section_keys,
    })
}
