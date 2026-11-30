//! Microsoft Graph v1.0 OneNote operations across `/me/onenote`, `/groups/{id}/onenote`, and `/sites/{id}/onenote`.

mod dto;
mod notebooks;
mod pages;
mod section_groups;
mod sections;

#[cfg(test)]
mod tests;

use anyhow::Result;

use crate::models::{OnenoteSection, OnenoteSectionGroup};

pub use dto::{is_not_found_error, RenamedNotebookStorage};
#[cfg(test)]
pub(crate) use notebooks::{joined_teams_decision, JoinedTeamsDecision};
pub use notebooks::{teams_skipped_warning, ScopedNotebooksResult};
pub(crate) use pages::validate_page_creation_level;
pub use pages::OnenotePageListing;
pub use sections::ScopedSectionsResult;

/// Joined Teams queried for notebooks by explicit CLI / MCP / HTTP calls.
/// `ONENOTE_MAX_TEAMS` overrides it (clamped to 1..=`MAX_JOINED_TEAMS_LIMIT`).
pub(super) const DEFAULT_MAX_JOINED_TEAMS_FOR_ONENOTE: usize = 100;
/// Background sync runs under the automatic request budget (one request per
/// Team), so it keeps the smaller cap.
pub(super) const BUDGETED_MAX_JOINED_TEAMS_FOR_ONENOTE: usize = 25;
pub(super) const MAX_JOINED_TEAMS_LIMIT: usize = 500;
/// Shown when Teams notebooks were asked for but the sign-in cannot list Teams.
pub const TEAMS_SKIPPED_MISSING_ORG_SCOPES_WARNING: &str = "Teams notebooks were skipped: this sign-in has no Team.ReadBasic.All / Notes.Read.All permission. Sign in with your organization's tenant: onenote login --tenant-id <TENANT_ID>.";
pub(super) const ONENOTE_SCOPE_CONCURRENCY: usize = 4;
pub(super) const MAX_SECTION_GROUP_TRAVERSAL: usize = 256;

pub(super) type PrefetchedMeSections = (
    Result<Vec<OnenoteSectionGroup>>,
    Result<Vec<OnenoteSection>>,
);
