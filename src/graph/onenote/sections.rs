use std::collections::{HashMap, HashSet};

use anyhow::{bail, Result};
use futures_util::stream::{self, StreamExt};

use crate::graph::GraphClient;
use crate::models::{OnenoteNotebook, OnenoteScope, OnenoteSection, OnenoteSectionGroup};

use super::{
    dto::{clean_raw_onenote_id, is_unauthorized_error, GraphOnenoteSection},
    notebooks::ScopedNotebooksResult,
    section_groups::backfill_section_hierarchy,
    PrefetchedMeSections, ONENOTE_SCOPE_CONCURRENCY,
};

#[derive(Debug, Clone, Default)]
pub struct ScopedSectionsResult {
    pub section_groups: Vec<OnenoteSectionGroup>,
    pub sections: Vec<OnenoteSection>,
    pub complete_scopes: HashSet<String>,
}

impl GraphClient {
    pub async fn list_onenote_sections(
        &self,
        scope: &OnenoteScope,
        notebook_id: Option<&str>,
    ) -> Result<Vec<OnenoteSection>> {
        Ok(self
            .list_onenote_sections_scoped(scope, notebook_id)
            .await?
            .0)
    }

    /// One section by ID (`GET {scope}/sections/{id}`), with its parent notebook and section group.
    pub async fn get_onenote_section(
        &self,
        scope: &OnenoteScope,
        id: &str,
    ) -> Result<OnenoteSection> {
        let path = format!(
            "{}/sections/{}?$expand=parentNotebook,parentSectionGroup",
            scope.graph_base_path()?,
            urlencoding::encode(id)
        );
        let raw: GraphOnenoteSection = self.get_json(&path).await?;
        Ok(raw.into_section(scope, None))
    }

    /// Like [`Self::list_onenote_sections`], plus whether the list is complete.
    /// `false` means some section or section-group request failed (or the
    /// traversal cap was reached): the sections returned are valid, but
    /// cached sections missing from the list must not be pruned.
    pub async fn list_onenote_sections_scoped(
        &self,
        scope: &OnenoteScope,
        notebook_id: Option<&str>,
    ) -> Result<(Vec<OnenoteSection>, bool)> {
        let nb_clean = notebook_id
            .map(clean_raw_onenote_id)
            .transpose()?
            .filter(|s| !s.is_empty());
        match nb_clean.as_deref() {
            Some(nb_id) => {
                let mut visited = HashSet::new();
                let (mut groups, mut sections, complete) = self
                    .collect_notebook_section_groups_and_sections(scope, nb_id, &mut visited)
                    .await?;
                backfill_section_hierarchy(&[], &mut groups, &mut sections);
                Ok((sections, complete))
            }
            None => Ok((self.list_onenote_sections_direct(scope, None).await?, true)),
        }
    }

    pub async fn list_all_accessible_sections(
        &self,
        notebooks: &[OnenoteNotebook],
    ) -> Result<(Vec<OnenoteSectionGroup>, Vec<OnenoteSection>)> {
        let res = self
            .list_all_accessible_sections_scoped(notebooks, None)
            .await?;
        Ok((res.section_groups, res.sections))
    }

    /// Fetches accessible notebooks, section groups, and sections together,
    /// overlapping personal (`/me/onenote`) notebooks, sectionGroups, and sections
    /// into a single parallel round-trip instead of two serial hops.
    pub async fn list_all_accessible_hierarchy_scoped(
        &self,
        include_teams: bool,
    ) -> Result<(ScopedNotebooksResult, ScopedSectionsResult)> {
        let (nb_res, me_groups_res, me_secs_res) = tokio::join!(
            self.list_all_accessible_notebooks_scoped(include_teams),
            self.list_onenote_section_groups(&OnenoteScope::Me, None),
            self.list_onenote_sections_direct(&OnenoteScope::Me, None),
        );
        let nb_res = nb_res?;
        let sec_res = self
            .list_all_accessible_sections_scoped_inner(
                &nb_res.notebooks,
                Some(&nb_res.complete_scopes),
                Some((me_groups_res, me_secs_res)),
            )
            .await?;
        Ok((nb_res, sec_res))
    }

    pub async fn list_all_accessible_sections_scoped(
        &self,
        notebooks: &[OnenoteNotebook],
        extra_complete_scopes: Option<&HashSet<String>>,
    ) -> Result<ScopedSectionsResult> {
        self.list_all_accessible_sections_scoped_inner(notebooks, extra_complete_scopes, None)
            .await
    }

    async fn list_all_accessible_sections_scoped_inner(
        &self,
        notebooks: &[OnenoteNotebook],
        extra_complete_scopes: Option<&HashSet<String>>,
        mut prefetched_me: Option<PrefetchedMeSections>,
    ) -> Result<ScopedSectionsResult> {
        let (unique_scopes, notebooks_by_scope) =
            collect_unique_scopes(notebooks, extra_complete_scopes);

        let mut all_groups: Vec<OnenoteSectionGroup> = Vec::new();
        let mut seen_groups: HashMap<String, usize> = HashMap::new();
        let mut all_sections: Vec<OnenoteSection> = Vec::new();
        let mut seen_sections: HashMap<String, usize> = HashMap::new();
        let mut complete_scopes: HashSet<String> = HashSet::new();
        let mut any_scope_succeeded = false;
        let mut me_err: Option<anyhow::Error> = None;
        let mut first_err: Option<anyhow::Error> = None;

        let scope_tasks: Vec<(
            OnenoteScope,
            Vec<OnenoteNotebook>,
            Option<PrefetchedMeSections>,
        )> = unique_scopes
            .into_iter()
            .map(|scope| {
                let scope_nbs = notebooks_by_scope
                    .get(&scope.scope_key())
                    .cloned()
                    .unwrap_or_default();
                let pre = if scope.is_personal() {
                    prefetched_me.take()
                } else {
                    None
                };
                (scope, scope_nbs, pre)
            })
            .collect();
        let mut scope_stream = stream::iter(scope_tasks.into_iter().map(
            |(scope, scope_nbs, pre)| async move {
                let (groups_res, secs_res) = match pre {
                    Some(res) => res,
                    None => tokio::join!(
                        self.list_onenote_section_groups(&scope, None),
                        self.list_onenote_sections_direct(&scope, None)
                    ),
                };
                (scope, scope_nbs, groups_res, secs_res)
            },
        ))
        .buffer_unordered(ONENOTE_SCOPE_CONCURRENCY);

        while let Some((scope, scope_nbs, groups_res, secs_res)) = scope_stream.next().await {
            let mut scope_groups: Vec<OnenoteSectionGroup> = Vec::new();
            let mut scope_sections: Vec<OnenoteSection> = Vec::new();
            let mut scope_succeeded = false;
            let mut scope_complete = false;
            let mut scope_err: Option<anyhow::Error> = None;

            let top_groups_from_scope = match groups_res {
                Ok(groups) => {
                    scope_groups.extend(groups.clone());
                    Some(groups)
                }
                Err(_) => None,
            };

            match secs_res {
                Ok(secs) => {
                    scope_succeeded = true;
                    scope_sections.extend(secs);
                    // The scope is complete (and may prune cached groups and
                    // sections) only when the section-group listing is whole
                    // too: either the scope-wide list succeeded, or every
                    // per-notebook walk below succeeded without hitting the
                    // traversal cap.
                    scope_complete = if top_groups_from_scope.is_some() {
                        true
                    } else if scope_nbs.is_empty() {
                        false
                    } else {
                        self.walk_notebook_section_groups(&scope, &scope_nbs, &mut scope_groups)
                            .await
                    };
                }
                Err(err) if !is_unauthorized_error(&err) => {
                    let (fallback_ok, all_nbs_ok) = self
                        .fallback_collect_scope_sections(
                            &scope,
                            &scope_nbs,
                            top_groups_from_scope,
                            &mut scope_groups,
                            &mut scope_sections,
                        )
                        .await;
                    if fallback_ok {
                        scope_succeeded = true;
                        scope_complete = all_nbs_ok;
                    } else {
                        scope_err = Some(err);
                    }
                }
                Err(err) => {
                    scope_err = Some(err);
                }
            }

            if scope_succeeded {
                any_scope_succeeded = true;
                if scope_complete {
                    complete_scopes.insert(scope.scope_key());
                }
            } else if let Some(err) = scope_err {
                if scope.is_personal() && me_err.is_none() {
                    me_err = Some(err);
                } else if first_err.is_none() {
                    first_err = Some(err);
                }
            }

            for g in scope_groups {
                if !seen_groups.contains_key(&g.section_group_key) {
                    seen_groups.insert(g.section_group_key.clone(), all_groups.len());
                    all_groups.push(g);
                }
            }
            for s in scope_sections {
                if !seen_sections.contains_key(&s.section_key) {
                    seen_sections.insert(s.section_key.clone(), all_sections.len());
                    all_sections.push(s);
                }
            }
        }

        if all_sections.is_empty() {
            if let Some(err) = me_err {
                return Err(err);
            }
            if !any_scope_succeeded {
                if let Some(err) = first_err {
                    return Err(err);
                }
            }
        }

        backfill_section_hierarchy(notebooks, &mut all_groups, &mut all_sections);

        Ok(ScopedSectionsResult {
            section_groups: all_groups,
            sections: all_sections,
            complete_scopes,
        })
    }

    async fn fallback_collect_scope_sections(
        &self,
        scope: &OnenoteScope,
        scope_nbs: &[OnenoteNotebook],
        top_groups_from_scope: Option<Vec<OnenoteSectionGroup>>,
        scope_groups: &mut Vec<OnenoteSectionGroup>,
        scope_sections: &mut Vec<OnenoteSection>,
    ) -> (bool, bool) {
        let mut visited_sg_ids: HashSet<String> = HashSet::new();
        let mut fallback_ok = false;
        let mut all_nbs_ok = !scope_nbs.is_empty();

        for nb in scope_nbs {
            match self
                .collect_notebook_section_groups_and_sections(scope, &nb.id, &mut visited_sg_ids)
                .await
            {
                Ok((nb_groups, nb_secs, nb_complete)) => {
                    fallback_ok = true;
                    if !nb_complete {
                        all_nbs_ok = false;
                    }
                    scope_groups.extend(nb_groups);
                    scope_sections.extend(nb_secs);
                }
                Err(_) => {
                    all_nbs_ok = false;
                }
            }
        }

        if let Some(top_groups) = top_groups_from_scope {
            let remaining: Vec<OnenoteSectionGroup> = top_groups
                .into_iter()
                .filter(|g| !visited_sg_ids.contains(&g.id))
                .collect();
            if !remaining.is_empty() {
                let (extra_groups, extra_secs, extra_complete) = self
                    .traverse_section_groups(scope, remaining, None, &mut visited_sg_ids)
                    .await;
                if !extra_complete {
                    all_nbs_ok = false;
                }
                if !extra_secs.is_empty() {
                    fallback_ok = true;
                }
                scope_groups.extend(extra_groups);
                scope_sections.extend(extra_secs);
            }
        }

        (fallback_ok, all_nbs_ok)
    }

    pub async fn create_onenote_section(
        &self,
        scope: &OnenoteScope,
        notebook_id: &str,
        display_name: &str,
    ) -> Result<OnenoteSection> {
        let nb_id = clean_raw_onenote_id(notebook_id)?;
        if nb_id.is_empty() {
            bail!("OneNote notebook ID is required.");
        }
        let name = display_name.trim();
        if name.is_empty() {
            bail!("OneNote section name is required.");
        }
        let path = format!(
            "{}/notebooks/{}/sections",
            scope.graph_base_path()?,
            urlencoding::encode(&nb_id)
        );
        let raw: GraphOnenoteSection = self
            .post_json(&path, &serde_json::json!({ "displayName": name }))
            .await?;
        Ok(raw.into_section(scope, Some(&nb_id)))
    }

    /// Rename a section addressed by the signed-in user's OneNote route.
    pub async fn rename_onenote_section(
        &self,
        scope: &OnenoteScope,
        section_id: &str,
        display_name: &str,
    ) -> Result<OnenoteSection> {
        if !scope.is_personal() {
            bail!("Section rename accepts a section ID under /me/onenote. Use OneNote for Windows for group or site routes.");
        }
        let id = section_id.trim();
        let name = display_name.trim();
        if id.is_empty() || name.is_empty() {
            bail!("Section ID and new name are required.");
        }
        let path = format!(
            "{}/sections/{}",
            scope.graph_base_path()?,
            urlencoding::encode(id)
        );
        let expand_path = format!("{path}?$expand=parentNotebook,parentSectionGroup");
        let before: GraphOnenoteSection = self.get_json(&expand_path).await?;
        if before.id != id || before.display_name.is_none() {
            bail!("Graph did not return the requested section identity and name.");
        }
        let before = before.into_section(scope, None);
        if before.notebook_id.is_none() {
            bail!("Graph did not return the section's parent notebook.");
        }
        if before.display_name == name {
            return Ok(before);
        }
        self.patch_json(&path, &serde_json::json!({ "displayName": name }))
            .await?;
        let after = self
            .get_json::<GraphOnenoteSection>(&expand_path)
            .await
            .map_err(|err| {
                anyhow::anyhow!(
                    "Graph accepted section rename for '{id}', but read-back failed: {err}"
                )
            })?;
        let name_matches = after.display_name.as_deref() == Some(name);
        let after = after.into_section(scope, None);
        if after.id != before.id
            || after.notebook_id != before.notebook_id
            || after.parent_section_group_id != before.parent_section_group_id
            || !name_matches
        {
            bail!("Graph accepted section rename for '{id}', but the read-back did not confirm the name and unchanged identity and parents.");
        }
        Ok(after)
    }
}

fn collect_unique_scopes(
    notebooks: &[OnenoteNotebook],
    extra_complete_scopes: Option<&HashSet<String>>,
) -> (Vec<OnenoteScope>, HashMap<String, Vec<OnenoteNotebook>>) {
    let mut unique_scopes: Vec<OnenoteScope> = Vec::new();
    let mut scope_pos_by_key: HashMap<String, usize> = HashMap::new();
    let mut notebooks_by_scope: HashMap<String, Vec<OnenoteNotebook>> = HashMap::new();

    if notebooks.is_empty() && extra_complete_scopes.is_none_or(HashSet::is_empty) {
        unique_scopes.push(OnenoteScope::Me);
        return (unique_scopes, notebooks_by_scope);
    }

    for nb in notebooks {
        let sk = nb.scope.scope_key();
        notebooks_by_scope
            .entry(sk.clone())
            .or_default()
            .push(nb.clone());
        if let Some(&pos) = scope_pos_by_key.get(&sk) {
            let replace = matches!(
                (&unique_scopes[pos], &nb.scope),
                (
                    OnenoteScope::Group {
                        group_name: None,
                        ..
                    },
                    OnenoteScope::Group {
                        group_name: Some(_),
                        ..
                    }
                ) | (
                    OnenoteScope::Site {
                        site_name: None,
                        ..
                    },
                    OnenoteScope::Site {
                        site_name: Some(_),
                        ..
                    }
                )
            );
            if replace {
                unique_scopes[pos] = nb.scope.clone();
            }
        } else {
            scope_pos_by_key.insert(sk, unique_scopes.len());
            unique_scopes.push(nb.scope.clone());
        }
    }
    if let Some(extra) = extra_complete_scopes {
        for sk in extra {
            if !scope_pos_by_key.contains_key(sk) {
                if let Some(scope) = OnenoteScope::from_scope_key(sk, None) {
                    scope_pos_by_key.insert(sk.clone(), unique_scopes.len());
                    unique_scopes.push(scope);
                }
            }
        }
    }
    (unique_scopes, notebooks_by_scope)
}
