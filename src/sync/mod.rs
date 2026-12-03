//! Adaptive two-lane background synchronization engine for Microsoft OneNote
//! (Lane 1: Fast Interactive Lane + Lane 2: Quiet Background Poll Lane).

mod engine;
mod hierarchy;
mod refresh;
mod schedule;
mod section_sync;

#[cfg(test)]
mod tests;

pub(crate) use bitefoundry_runtime::sync::{ErrorBackoffState, SyncSharedState};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::models::{split_onenote_entity_key, OnenotePageSummary, OnenoteScope};

#[cfg(test)]
pub(crate) use engine::run_scheduled_due_work_at;
pub use engine::spawn_sync_engine;
pub use hierarchy::bootstrap_onenote;
#[cfg(test)]
pub(crate) use schedule::SyncScheduleState;

pub(super) const IDLE_THRESHOLD_SECS: u64 = bitefoundry_runtime::sync::DEFAULT_IDLE_THRESHOLD_SECS;
pub(super) const DEEP_IDLE_THRESHOLD_SECS: u64 =
    bitefoundry_runtime::sync::DEFAULT_DEEP_IDLE_THRESHOLD_SECS;
pub(super) const AUTH_EXPIRY_PAUSE_SECS: u64 = 30;
pub(super) const BOOTSTRAP_MAX_SECTIONS: usize = 64;
pub(super) const BACKGROUND_MAX_SECTIONS: usize = 6;
pub(super) const BOOTSTRAP_SECTION_CONCURRENCY: usize = 4;
/// Page-list cap per section for explicit refreshes (20 requests at `$top=100`).
pub(super) const SECTION_PAGES_LIMIT: usize = 2_000;
/// Cap for polls running under the automatic request budget (5 requests).
pub(super) const BUDGETED_SECTION_PAGES_LIMIT: usize = 500;
pub(super) const INACTIVE_SECTION_STALE_SECS: i64 = 300;
pub(super) const MAX_REHYDRATE_PER_SYNC: usize = 16;
pub(super) const BACKGROUND_MAX_REHYDRATE: usize = 4;
pub(super) const DEFAULT_OPEN_PAGE_POLL_MS: u64 = 15_000;
pub(super) const DEFAULT_ACTIVE_SECTION_POLL_MS: u64 = 60_000;
pub(super) const AUTO_HOURLY_BUDGET: usize = 340;
pub(super) const AUTO_HOURLY_HARD_CAP: usize = 350;
pub(super) const STARTUP_HTTP_BUDGET: usize = 40;
pub(super) const HIERARCHY_HOURLY_BUDGET: u64 = 40;
pub(super) const MIN_BUDGETED_HIERARCHY_SECS: u64 = 270;
pub(super) const MAX_BUDGETED_HIERARCHY_SECS: u64 = 3_600;
pub(super) const OVERLAP_COALESCE_MS: u64 = 450;
pub(super) const SECTION_COALESCE_MS: u64 = 1_500;
pub(super) const SECTION_PAGE_PREFETCH_LIMIT: usize = 4;
pub(super) const SECTION_PAGE_PREFETCH_CONCURRENCY: usize = 2;

pub(super) fn section_pages_cursor_key(section_key: &str) -> String {
    format!("onenote:pages:{section_key}")
}

pub(super) fn resolve_effective_scope(
    entity_key: &str,
    summary_hint: Option<&OnenotePageSummary>,
) -> anyhow::Result<(OnenoteScope, String)> {
    let (parsed_scope, raw_id) = split_onenote_entity_key(entity_key)?;
    let scope = summary_hint
        .filter(|h| h.scope.scope_key() == parsed_scope.scope_key())
        .map(|h| h.scope.clone())
        .unwrap_or(parsed_scope);
    Ok((scope, raw_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncErrorKind {
    Forbidden403,
    Unauthorized401,
    Transient,
}

fn extract_error_detail_for_status(lower: &str) -> &str {
    if let Some(idx) = lower.find("graph api error (") {
        let rest = &lower[idx..];
        if let Some((_, tail)) = rest.split_once("): ") {
            return tail;
        }
        return rest;
    }
    lower
}

pub(crate) fn classify_sync_error(err: &anyhow::Error) -> SyncErrorKind {
    let lower = format!("{err:#}").to_ascii_lowercase();
    let detail = extract_error_detail_for_status(&lower);

    if detail.contains("403")
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("erroraccessdenied")
        || lower.contains("insufficient")
    {
        return SyncErrorKind::Forbidden403;
    }

    if detail.contains("401") || lower.contains("unauthorized") || lower.contains("token expired") {
        return SyncErrorKind::Unauthorized401;
    }

    SyncErrorKind::Transient
}

/// Active focus context shared from TUI/daemon clients to prioritize sync work.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusTarget {
    pub notebook_key: Option<String>,
    pub section_key: Option<String>,
    pub page_key: Option<String>,
}

/// Interactive commands sent to the background sync engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum SyncCommand {
    Bootstrap,
    RefreshAll,
    RefreshHierarchy,
    RefreshSectionPages { section_key: String },
    HydratePage { page_key: String },
    NotifyUserActivity,
    Shutdown,
}

#[derive(Clone)]
pub struct SyncController {
    focus_tx: watch::Sender<FocusTarget>,
    nudge_tx: mpsc::UnboundedSender<SyncCommand>,
}

impl SyncController {
    pub fn from_channels(
        focus_tx: watch::Sender<FocusTarget>,
        nudge_tx: mpsc::UnboundedSender<SyncCommand>,
    ) -> Self {
        Self { focus_tx, nudge_tx }
    }

    pub fn set_focus(&self, target: FocusTarget) {
        self.focus_tx.send_if_modified(|current| {
            if *current == target {
                false
            } else {
                *current = target;
                true
            }
        });
    }

    pub fn request(&self, cmd: SyncCommand) {
        let _ = self.nudge_tx.send(cmd);
    }

    pub fn notify_activity(&self) {
        self.request(SyncCommand::NotifyUserActivity);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OnenoteBootstrapSummary {
    pub notebooks: usize,
    pub section_groups: usize,
    pub sections: usize,
    pub pages: usize,
}
