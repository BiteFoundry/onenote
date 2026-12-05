use std::collections::{HashMap, HashSet};

use anyhow::{bail, Result};
use futures_util::stream::{self, StreamExt};

use crate::graph::{client::GraphListPage, GraphClient};
use crate::models::{OnenoteNotebook, OnenoteScope};

use super::{
    dto::{GraphJoinedTeamLite, GraphOnenoteNotebook, NotebookDriveItem, RenamedNotebookStorage},
    BUDGETED_MAX_JOINED_TEAMS_FOR_ONENOTE, DEFAULT_MAX_JOINED_TEAMS_FOR_ONENOTE,
    MAX_JOINED_TEAMS_LIMIT, ONENOTE_SCOPE_CONCURRENCY, TEAMS_SKIPPED_MISSING_ORG_SCOPES_WARNING,
};

/// Scope-aware notebook fetch result tracking which scopes were completely fetched without error.
#[derive(Debug, Clone, Default)]
pub struct ScopedNotebooksResult {
    pub notebooks: Vec<OnenoteNotebook>,
    pub complete_scopes: HashSet<String>,
    /// Human-readable notes about notebooks that may be missing from the
    /// result (Teams skipped, Teams cap reached, Teams listing failed).
    pub warnings: Vec<String>,
}

/// Whether `/me/joinedTeams` should be queried for the current sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinedTeamsDecision {
    Query,
    /// Personal Microsoft account: Teams do not exist, stay silent.
    SkipConsumer,
    /// Work or school token that carries scope claims but none that can list
    /// Teams (typically a `/common` sign-in without the organization scopes).
    SkipMissingOrgScopes,
}

pub(crate) fn joined_teams_decision(
    tokens: Option<&crate::auth::StoredTokens>,
) -> JoinedTeamsDecision {
    let Some(tok) = tokens else {
        return JoinedTeamsDecision::Query;
    };
    if crate::auth::is_consumer_msa_token(tok) {
        return JoinedTeamsDecision::SkipConsumer;
    }
    let diag = crate::auth::diagnose_access_token_scopes(&tok.access_token);
    if diag.has_scope_claims && !diag.can_read_groups {
        return JoinedTeamsDecision::SkipMissingOrgScopes;
    }
    JoinedTeamsDecision::Query
}

/// The warning to show when Teams notebooks cannot be listed with this
/// sign-in, or `None` when they can (or when the account has no Teams).
pub fn teams_skipped_warning(tokens: Option<&crate::auth::StoredTokens>) -> Option<&'static str> {
    (joined_teams_decision(tokens) == JoinedTeamsDecision::SkipMissingOrgScopes)
        .then_some(TEAMS_SKIPPED_MISSING_ORG_SCOPES_WARNING)
}

/// Parses `ONENOTE_MAX_TEAMS`; anything missing or invalid gives the default.
pub(super) fn max_joined_teams_from(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, MAX_JOINED_TEAMS_LIMIT))
        .unwrap_or(DEFAULT_MAX_JOINED_TEAMS_FOR_ONENOTE)
}

/// One section's page list as returned by [`GraphClient::list_onenote_page_listing`].
fn notebook_richness(nb: &OnenoteNotebook) -> usize {
    let mut score = 0usize;
    if !nb.scope.is_personal() {
        score += 2;
    }
    if nb.color.is_some() {
        score += 1;
    }
    if nb.user_role.is_some() {
        score += 1;
    }
    if nb.created_at.is_some() {
        score += 1;
    }
    if nb.last_modified_at.is_some() {
        score += 1;
    }
    if nb.created_by.is_some() {
        score += 1;
    }
    if nb.web_url.is_some() {
        score += 1;
    }
    score
}

fn merge_duplicate_notebook(existing: &mut OnenoteNotebook, mut candidate: OnenoteNotebook) {
    if notebook_richness(&candidate) > notebook_richness(existing) {
        if candidate.color.is_none() {
            candidate.color = existing.color.clone();
        }
        if candidate.user_role.is_none() {
            candidate.user_role = existing.user_role.clone();
        }
        if candidate.created_at.is_none() {
            candidate.created_at = existing.created_at.clone();
        }
        if candidate.last_modified_at.is_none() {
            candidate.last_modified_at = existing.last_modified_at.clone();
        }
        if candidate.created_by.is_none() {
            candidate.created_by = existing.created_by.clone();
        }
        if candidate.web_url.is_none() {
            candidate.web_url = existing.web_url.clone();
        }
        candidate.is_default |= existing.is_default;
        candidate.is_shared |= existing.is_shared;
        *existing = candidate;
    } else {
        if existing.color.is_none() {
            existing.color = candidate.color;
        }
        if existing.user_role.is_none() {
            existing.user_role = candidate.user_role;
        }
        if existing.created_at.is_none() {
            existing.created_at = candidate.created_at;
        }
        if existing.last_modified_at.is_none() {
            existing.last_modified_at = candidate.last_modified_at;
        }
        if existing.created_by.is_none() {
            existing.created_by = candidate.created_by;
        }
        if existing.web_url.is_none() {
            existing.web_url = candidate.web_url;
        }
        existing.is_default |= candidate.is_default;
        existing.is_shared |= candidate.is_shared;
    }
}

impl GraphClient {
    /// Lists up to `max_teams` joined Teams. The flag is `true` only when at
    /// least one more Team (or another result page) exists beyond the cap.
    async fn list_joined_teams_lite(
        &self,
        max_teams: usize,
    ) -> Result<(Vec<(String, String)>, bool)> {
        let mut next_url = Some("/me/joinedTeams".to_string());
        let mut out = Vec::new();

        while let Some(url) = next_url {
            let page: GraphListPage<GraphJoinedTeamLite> = self.get_json(&url).await?;
            for raw in page.value {
                if raw.id.trim().is_empty() {
                    continue;
                }
                if out.len() >= max_teams {
                    return Ok((out, true));
                }
                let name = raw
                    .display_name
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| raw.id.clone());
                out.push((raw.id, name));
            }
            next_url = page.next_link;
            if out.len() >= max_teams && next_url.is_some() {
                return Ok((out, true));
            }
        }

        Ok((out, false))
    }

    pub async fn list_onenote_notebooks(
        &self,
        scope: &OnenoteScope,
    ) -> Result<Vec<OnenoteNotebook>> {
        let mut next_url = Some(format!("{}/notebooks?$top=100", scope.graph_base_path()?));
        let mut notebooks = Vec::new();

        while let Some(url) = next_url {
            let page: GraphListPage<GraphOnenoteNotebook> = self.get_json(&url).await?;
            for raw in page.value {
                if !raw.id.trim().is_empty() {
                    notebooks.push(raw.into_notebook(scope));
                }
            }
            next_url = page.next_link;
        }

        Ok(notebooks)
    }

    /// One notebook by ID (`GET {scope}/notebooks/{id}`).
    pub async fn get_onenote_notebook(
        &self,
        scope: &OnenoteScope,
        id: &str,
    ) -> Result<OnenoteNotebook> {
        let path = format!(
            "{}/notebooks/{}",
            scope.graph_base_path()?,
            urlencoding::encode(id)
        );
        let raw: GraphOnenoteNotebook = self.get_json(&path).await?;
        Ok(raw.into_notebook(scope))
    }

    /// Teams cap for this client: explicit calls use the configurable cap,
    /// budgeted background sync keeps the small one.
    pub(super) fn max_joined_teams(&self) -> usize {
        if self.request_allowance.is_some() {
            BUDGETED_MAX_JOINED_TEAMS_FOR_ONENOTE
        } else {
            max_joined_teams_from(std::env::var("ONENOTE_MAX_TEAMS").ok().as_deref())
        }
    }

    pub async fn list_all_accessible_notebooks(
        &self,
        include_teams: bool,
    ) -> Result<Vec<OnenoteNotebook>> {
        Ok(self
            .list_all_accessible_notebooks_scoped(include_teams)
            .await?
            .notebooks)
    }

    pub async fn list_all_accessible_notebooks_scoped(
        &self,
        include_teams: bool,
    ) -> Result<ScopedNotebooksResult> {
        self.list_all_accessible_notebooks_with_team_cap(include_teams, self.max_joined_teams())
            .await
    }

    pub(super) async fn list_all_accessible_notebooks_with_team_cap(
        &self,
        include_teams: bool,
        max_teams: usize,
    ) -> Result<ScopedNotebooksResult> {
        if !include_teams {
            let notebooks = self.list_onenote_notebooks(&OnenoteScope::Me).await?;
            let mut complete_scopes = HashSet::new();
            complete_scopes.insert(OnenoteScope::Me.scope_key());
            return Ok(ScopedNotebooksResult {
                notebooks,
                complete_scopes,
                warnings: Vec::new(),
            });
        }
        let mut warnings: Vec<String> = Vec::new();

        let tokens = self.auth.current_tokens().await;
        let teams_decision = joined_teams_decision(tokens.as_ref());
        let (me_res, teams_list_res) = match teams_decision {
            JoinedTeamsDecision::Query => {
                let (me_res, joined) = tokio::join!(
                    self.list_onenote_notebooks(&OnenoteScope::Me),
                    self.list_joined_teams_lite(max_teams)
                );
                (me_res, Some(joined))
            }
            JoinedTeamsDecision::SkipMissingOrgScopes => {
                warnings.push(TEAMS_SKIPPED_MISSING_ORG_SCOPES_WARNING.to_string());
                (self.list_onenote_notebooks(&OnenoteScope::Me).await, None)
            }
            JoinedTeamsDecision::SkipConsumer => {
                (self.list_onenote_notebooks(&OnenoteScope::Me).await, None)
            }
        };

        let mut merged: Vec<OnenoteNotebook> = Vec::new();
        let mut index_by_id: HashMap<String, usize> = HashMap::new();
        let mut complete_scopes: HashSet<String> = HashSet::new();
        let mut any_succeeded = false;
        let mut me_err = None;

        match me_res {
            Ok(personal) => {
                any_succeeded = true;
                complete_scopes.insert(OnenoteScope::Me.scope_key());
                for nb in personal {
                    if let Some(&pos) = index_by_id.get(&nb.id) {
                        merge_duplicate_notebook(&mut merged[pos], nb);
                    } else {
                        index_by_id.insert(nb.id.clone(), merged.len());
                        merged.push(nb);
                    }
                }
            }
            Err(err) => {
                me_err = Some(err);
            }
        }

        let teams = match teams_list_res {
            Some(Ok((teams, truncated))) => {
                if truncated {
                    warnings.push(format!(
                        "Showing notebooks for the first {} of your joined Teams; set ONENOTE_MAX_TEAMS to raise the limit.",
                        teams.len()
                    ));
                }
                Some(teams)
            }
            Some(Err(err)) => {
                warnings.push(format!(
                    "Teams notebooks were skipped: listing your joined Teams failed ({err})."
                ));
                None
            }
            None => None,
        };
        if let Some(teams) = teams {
            let scopes: Vec<OnenoteScope> = teams
                .into_iter()
                .map(|(group_id, group_name)| OnenoteScope::Group {
                    group_id,
                    group_name: Some(group_name),
                })
                .collect();

            let mut scope_stream = stream::iter(scopes.into_iter().map(|s| async move {
                let scope_key = s.scope_key();
                (scope_key, self.list_onenote_notebooks(&s).await)
            }))
            .buffer_unordered(ONENOTE_SCOPE_CONCURRENCY);
            while let Some((scope_key, res)) = scope_stream.next().await {
                if let Ok(group_nbs) = res {
                    complete_scopes.insert(scope_key);
                    if !group_nbs.is_empty() {
                        any_succeeded = true;
                    }
                    for nb in group_nbs {
                        if let Some(&pos) = index_by_id.get(&nb.id) {
                            merge_duplicate_notebook(&mut merged[pos], nb);
                        } else {
                            index_by_id.insert(nb.id.clone(), merged.len());
                            merged.push(nb);
                        }
                    }
                }
            }
        }

        if (!any_succeeded || merged.is_empty()) && me_err.is_some() {
            if let Some(err) = me_err {
                return Err(err);
            }
        }

        Ok(ScopedNotebooksResult {
            notebooks: merged,
            complete_scopes,
            warnings,
        })
    }

    pub async fn create_onenote_notebook(
        &self,
        scope: &OnenoteScope,
        display_name: &str,
    ) -> Result<OnenoteNotebook> {
        let name = display_name.trim();
        if name.is_empty() {
            bail!("OneNote notebook name is required.");
        }
        let path = format!("{}/notebooks", scope.graph_base_path()?);
        let raw: GraphOnenoteNotebook = self
            .post_json(&path, &serde_json::json!({ "displayName": name }))
            .await?;
        Ok(raw.into_notebook(scope))
    }

    /// Rename the existing drive item's OneNote package by its Files API identity.
    pub async fn rename_notebook_storage(
        &self,
        drive_id: &str,
        item_id: &str,
        name: &str,
    ) -> Result<RenamedNotebookStorage> {
        let (drive_id, item_id, name) = (drive_id.trim(), item_id.trim(), name.trim());
        if drive_id.is_empty() || item_id.is_empty() || name.is_empty() {
            bail!("Drive ID, item ID and new notebook name are required.");
        }
        let path = format!(
            "/drives/{}/items/{}",
            urlencoding::encode(drive_id),
            urlencoding::encode(item_id)
        );
        let before: NotebookDriveItem = self.get_json(&path).await?;
        let is_notebook = |item: &NotebookDriveItem| {
            item.id == item_id
                && item
                    .package
                    .as_ref()
                    .is_some_and(|pkg| pkg.kind == "oneNote")
        };
        if !is_notebook(&before) {
            bail!("The requested drive item is not a verified OneNote notebook package.");
        }
        let parent = before
            .parent_reference
            .filter(|parent| parent.drive_id == drive_id && !parent.id.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Graph did not confirm the notebook's parent in the requested drive."
                )
            })?;
        let changed = name != before.name;
        if changed {
            self.patch_json_with_etag(
                &path,
                &serde_json::json!({ "name": name }),
                before.etag.as_deref(),
            )
            .await?;
            let after: NotebookDriveItem = self.get_json(&path).await.map_err(|err| {
                anyhow::anyhow!("Graph accepted the notebook storage rename for '{item_id}', but read-back failed: {err}")
            })?;
            if !is_notebook(&after)
                || after.parent_reference.as_ref() != Some(&parent)
                || after.name != name
            {
                bail!("Graph accepted the notebook storage rename for '{item_id}', but read-back did not confirm the name, drive item ID, and parent.");
            }
        }
        Ok(RenamedNotebookStorage {
            drive_id: drive_id.to_owned(),
            item_id: item_id.to_owned(),
            parent_id: parent.id,
            name: name.to_owned(),
            changed,
        })
    }
}
