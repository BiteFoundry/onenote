//! Sync-cursor freshness, timestamps, and slice pagination primitives shared across CLI, HTTP, MCP, and UI.

use crate::{models::OnenoteNotebook, storage::Storage};

pub(crate) const CURSOR_NOTEBOOKS_PERSONAL: &str = "onenote:notebooks:personal";
pub(crate) const CURSOR_NOTEBOOKS_ALL: &str = "onenote:notebooks:all";
pub(crate) const CURSOR_SECTIONS_ALL: &str = "onenote:sections:all";
pub(crate) const CURSOR_HIERARCHY: &str = "onenote:hierarchy";

pub(crate) fn is_cursor_fresh(storage: &Storage, scope_key: &str, ttl_secs: u64) -> bool {
    if ttl_secs == 0 {
        return false;
    }
    let Ok(Some(cursor)) = storage.get_sync_cursor(scope_key) else {
        return false;
    };
    let Ok(synced_at) = chrono::DateTime::parse_from_rfc3339(&cursor.last_synced_at) else {
        return false;
    };
    let age_secs = chrono::Utc::now()
        .signed_duration_since(synced_at.with_timezone(&chrono::Utc))
        .num_seconds();
    age_secs < (ttl_secs as i64)
}

pub(crate) fn latest_sync_at(storage: &Storage, scope_keys: &[&str]) -> Option<String> {
    let mut best: Option<(chrono::DateTime<chrono::FixedOffset>, String)> = None;
    for &key in scope_keys {
        let Ok(Some(cursor)) = storage.get_sync_cursor(key) else {
            continue;
        };
        let Ok(ts) = chrono::DateTime::parse_from_rfc3339(&cursor.last_synced_at) else {
            continue;
        };
        if best.as_ref().is_none_or(|(cur, _)| ts > *cur) {
            best = Some((ts, cursor.last_synced_at));
        }
    }
    best.map(|(_, raw)| raw)
}

pub(crate) fn notebooks_cache_synced_at(storage: &Storage) -> Option<String> {
    latest_sync_at(
        storage,
        &[
            CURSOR_NOTEBOOKS_PERSONAL,
            CURSOR_NOTEBOOKS_ALL,
            CURSOR_HIERARCHY,
        ],
    )
}

pub(crate) fn sections_cache_synced_at(
    storage: &Storage,
    notebook: Option<&OnenoteNotebook>,
) -> Option<String> {
    if let Some(nb) = notebook {
        let nb_cursor = format!("onenote:sections:{}", nb.notebook_key);
        latest_sync_at(
            storage,
            &[nb_cursor.as_str(), CURSOR_SECTIONS_ALL, CURSOR_HIERARCHY],
        )
    } else {
        latest_sync_at(storage, &[CURSOR_SECTIONS_ALL, CURSOR_HIERARCHY])
    }
}

pub(crate) fn pages_cache_synced_at(storage: &Storage, section_key: &str) -> Option<String> {
    let page_cursor = format!("onenote:pages:{section_key}");
    latest_sync_at(storage, &[page_cursor.as_str()])
}

pub(crate) fn record_sync_cursor(
    storage: &Storage,
    scope_key: impl Into<String>,
    delta_link: Option<String>,
) {
    let _ = storage.upsert_sync_cursor(&crate::models::SyncCursor {
        scope_key: scope_key.into(),
        delta_link,
        history_next_link: None,
        last_synced_at: chrono::Utc::now().to_rfc3339(),
    });
}

pub(crate) fn page_slice<T>(items: Vec<T>, offset: usize, limit: usize) -> (Vec<T>, bool) {
    let has_more = items.len() > offset.saturating_add(limit);
    (
        items.into_iter().skip(offset).take(limit).collect(),
        has_more,
    )
}
