use std::collections::{HashMap, HashSet, VecDeque};

use anyhow::Result;
use futures_util::stream::{self, FuturesUnordered, StreamExt};

use crate::graph::{client::GraphListPage, GraphClient};
use crate::models::{OnenoteNotebook, OnenoteScope, OnenoteSection, OnenoteSectionGroup};

use super::{
    dto::{clean_raw_onenote_id, GraphOnenoteSection, GraphOnenoteSectionGroup},
    MAX_SECTION_GROUP_TRAVERSAL, ONENOTE_SCOPE_CONCURRENCY,
};

pub(super) fn backfill_section_hierarchy(
    notebooks: &[OnenoteNotebook],
    all_groups: &mut [OnenoteSectionGroup],
    all_sections: &mut [OnenoteSection],
) {
    let mut nb_name_by_scoped_id: HashMap<(String, String), String> = HashMap::new();
    let mut nb_name_by_id: HashMap<String, String> = HashMap::new();
    for nb in notebooks {
        nb_name_by_scoped_id.insert(
            (nb.scope.scope_key(), nb.id.clone()),
            nb.display_name.clone(),
        );
        nb_name_by_id
            .entry(nb.id.clone())
            .or_insert_with(|| nb.display_name.clone());
    }

    type SectionGroupInfoMap = HashMap<(String, String), (Option<String>, Option<String>, String)>;
    let mut sg_info: SectionGroupInfoMap = HashMap::new();
    for sg in all_groups.iter() {
        sg_info.insert(
            (sg.scope.scope_key(), sg.id.clone()),
            (
                sg.notebook_id.clone(),
                sg.parent_section_group_id.clone(),
                sg.display_name.clone(),
            ),
        );
    }

    let resolve_sg_notebook_id =
        |scope_key: &str, start_sg_id: &str, info: &SectionGroupInfoMap| -> Option<String> {
            let mut current = start_sg_id.to_string();
            let mut visited = HashSet::new();
            for _ in 0..32 {
                if !visited.insert(current.clone()) {
                    break;
                }
                let Some((nb_id, parent_sg_id, _)) = info.get(&(scope_key.to_string(), current))
                else {
                    break;
                };
                if let Some(nb) = nb_id {
                    return Some(nb.clone());
                }
                match parent_sg_id {
                    Some(parent) => current = parent.clone(),
                    None => break,
                }
            }
            None
        };

    for sg in all_groups.iter_mut() {
        if sg.notebook_id.is_none() {
            if let Some(ref parent_sg_id) = sg.parent_section_group_id {
                if let Some(nb_id) =
                    resolve_sg_notebook_id(&sg.scope.scope_key(), parent_sg_id, &sg_info)
                {
                    sg.notebook_id = Some(nb_id.clone());
                    if let Some(entry) = sg_info.get_mut(&(sg.scope.scope_key(), sg.id.clone())) {
                        entry.0 = Some(nb_id);
                    }
                }
            }
        }
    }

    for sec in all_sections.iter_mut() {
        let sk = sec.scope.scope_key();
        if sec.notebook_id.is_none() {
            if let Some(ref sg_id) = sec.parent_section_group_id {
                sec.notebook_id = resolve_sg_notebook_id(&sk, sg_id, &sg_info);
            }
        }
        if sec.notebook_name.is_none() {
            if let Some(ref nb_id) = sec.notebook_id {
                sec.notebook_name = nb_name_by_scoped_id
                    .get(&(sk.clone(), nb_id.clone()))
                    .or_else(|| nb_name_by_id.get(nb_id))
                    .cloned();
            }
        }
        if sec.parent_section_group_name.is_none() {
            if let Some(ref sg_id) = sec.parent_section_group_id {
                sec.parent_section_group_name = sg_info
                    .get(&(sk, sg_id.clone()))
                    .map(|(_, _, name)| name.clone());
            }
        }
    }
}

impl GraphClient {
    pub async fn list_onenote_section_groups(
        &self,
        scope: &OnenoteScope,
        notebook_id: Option<&str>,
    ) -> Result<Vec<OnenoteSectionGroup>> {
        let nb_clean = notebook_id
            .map(clean_raw_onenote_id)
            .transpose()?
            .filter(|s| !s.is_empty());
        let base = scope.graph_base_path()?;
        let mut next_url = Some(match nb_clean.as_deref() {
            Some(nb_id) => format!(
                "{base}/notebooks/{}/sectionGroups?$top=100",
                urlencoding::encode(nb_id)
            ),
            None => format!("{base}/sectionGroups?$top=100"),
        });

        let mut groups = Vec::new();
        while let Some(url) = next_url {
            let page: GraphListPage<GraphOnenoteSectionGroup> = self.get_json(&url).await?;
            for raw in page.value {
                if !raw.id.trim().is_empty() {
                    groups.push(raw.into_section_group(scope, nb_clean.as_deref()));
                }
            }
            next_url = page.next_link;
        }

        Ok(groups)
    }

    pub(super) async fn list_onenote_sections_direct(
        &self,
        scope: &OnenoteScope,
        notebook_id: Option<&str>,
    ) -> Result<Vec<OnenoteSection>> {
        let nb_clean = notebook_id
            .map(clean_raw_onenote_id)
            .transpose()?
            .filter(|s| !s.is_empty());
        let base = scope.graph_base_path()?;
        let mut next_url = Some(match nb_clean.as_deref() {
            Some(nb_id) => format!(
                "{base}/notebooks/{}/sections?$top=100",
                urlencoding::encode(nb_id)
            ),
            None => format!("{base}/sections?$top=100"),
        });

        let mut sections = Vec::new();
        while let Some(url) = next_url {
            let page: GraphListPage<GraphOnenoteSection> = self.get_json(&url).await?;
            for raw in page.value {
                if !raw.id.trim().is_empty() {
                    sections.push(raw.into_section(scope, nb_clean.as_deref()));
                }
            }
            next_url = page.next_link;
        }

        Ok(sections)
    }

    pub(super) async fn list_section_group_sections(
        &self,
        scope: &OnenoteScope,
        section_group_id: &str,
        fallback_notebook_id: Option<&str>,
    ) -> Result<Vec<OnenoteSection>> {
        let sg_clean = clean_raw_onenote_id(section_group_id)?;
        if sg_clean.is_empty() {
            return Ok(Vec::new());
        }
        let base = scope.graph_base_path()?;
        let mut next_url = Some(format!(
            "{base}/sectionGroups/{}/sections?$top=100",
            urlencoding::encode(&sg_clean)
        ));

        let mut sections = Vec::new();
        while let Some(url) = next_url {
            let page: GraphListPage<GraphOnenoteSection> = self.get_json(&url).await?;
            for raw in page.value {
                if !raw.id.trim().is_empty() {
                    let mut sec = raw.into_section(scope, fallback_notebook_id);
                    if sec.parent_section_group_id.is_none() {
                        sec.parent_section_group_id = Some(sg_clean.clone());
                    }
                    sections.push(sec);
                }
            }
            next_url = page.next_link;
        }

        Ok(sections)
    }

    pub(super) async fn list_child_section_groups(
        &self,
        scope: &OnenoteScope,
        section_group_id: &str,
        fallback_notebook_id: Option<&str>,
    ) -> Result<Vec<OnenoteSectionGroup>> {
        let sg_clean = clean_raw_onenote_id(section_group_id)?;
        if sg_clean.is_empty() {
            return Ok(Vec::new());
        }
        let base = scope.graph_base_path()?;
        let mut next_url = Some(format!(
            "{base}/sectionGroups/{}/sectionGroups?$top=100",
            urlencoding::encode(&sg_clean)
        ));

        let mut groups = Vec::new();
        while let Some(url) = next_url {
            let page: GraphListPage<GraphOnenoteSectionGroup> = self.get_json(&url).await?;
            for raw in page.value {
                if !raw.id.trim().is_empty() {
                    let mut sg = raw.into_section_group(scope, fallback_notebook_id);
                    if sg.parent_section_group_id.is_none() {
                        sg.parent_section_group_id = Some(sg_clean.clone());
                    }
                    groups.push(sg);
                }
            }
            next_url = page.next_link;
        }

        Ok(groups)
    }

    /// Lists every notebook's section groups (and nested groups) into
    /// `groups`. Returns `false` when any listing failed or the walk stopped
    /// at `MAX_SECTION_GROUP_TRAVERSAL`, so the caller must not prune.
    pub(super) async fn walk_notebook_section_groups(
        &self,
        scope: &OnenoteScope,
        notebooks: &[OnenoteNotebook],
        groups: &mut Vec<OnenoteSectionGroup>,
    ) -> bool {
        let mut complete = true;
        let mut visited_sg_ids: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<(OnenoteSectionGroup, String)> = VecDeque::new();

        let mut admit = |sg: OnenoteSectionGroup,
                         nb_id: &str,
                         queue: &mut VecDeque<(OnenoteSectionGroup, String)>,
                         complete: &mut bool|
         -> bool {
            if visited_sg_ids.contains(&sg.id) {
                return true;
            }
            if visited_sg_ids.len() >= MAX_SECTION_GROUP_TRAVERSAL {
                *complete = false;
                return false;
            }
            visited_sg_ids.insert(sg.id.clone());
            groups.push(sg.clone());
            queue.push_back((sg, nb_id.to_string()));
            true
        };

        let nb_ids: Vec<String> = notebooks.iter().map(|nb| nb.id.clone()).collect();
        let mut nb_stream = stream::iter(nb_ids.into_iter().map(|nb_id| async move {
            let res = self.list_onenote_section_groups(scope, Some(&nb_id)).await;
            (nb_id, res)
        }))
        .buffer_unordered(ONENOTE_SCOPE_CONCURRENCY);

        while let Some((nb_id, res)) = nb_stream.next().await {
            match res {
                Ok(nb_sgs) => {
                    for sg in nb_sgs {
                        if !admit(sg, &nb_id, &mut queue, &mut complete) {
                            break;
                        }
                    }
                }
                Err(_) => {
                    complete = false;
                }
            }
        }

        let mut in_flight = FuturesUnordered::new();
        loop {
            while in_flight.len() < ONENOTE_SCOPE_CONCURRENCY {
                let Some((sg, nb_id)) = queue.pop_front() else {
                    break;
                };
                in_flight.push(async move {
                    let eff_nb = sg.notebook_id.as_deref().or(Some(nb_id.as_str()));
                    let res = self.list_child_section_groups(scope, &sg.id, eff_nb).await;
                    (nb_id, res)
                });
            }
            let Some((nb_id, res)) = in_flight.next().await else {
                break;
            };
            match res {
                Ok(children) => {
                    for child in children {
                        if !admit(child, &nb_id, &mut queue, &mut complete) {
                            break;
                        }
                    }
                }
                Err(_) => complete = false,
            }
        }

        complete
    }

    pub(super) async fn traverse_section_groups(
        &self,
        scope: &OnenoteScope,
        initial_groups: Vec<OnenoteSectionGroup>,
        fallback_notebook_id: Option<&str>,
        visited_sg_ids: &mut HashSet<String>,
    ) -> (Vec<OnenoteSectionGroup>, Vec<OnenoteSection>, bool) {
        let mut queue: VecDeque<OnenoteSectionGroup> = VecDeque::new();
        let mut collected_groups: Vec<OnenoteSectionGroup> = Vec::new();
        let mut collected_sections: Vec<OnenoteSection> = Vec::new();
        let mut seen_sections: HashSet<String> = HashSet::new();
        // `false` as soon as any listing fails or the traversal cap stops the
        // walk: the caller must then not prune cached sections.
        let mut complete = true;

        for g in initial_groups {
            if visited_sg_ids.contains(&g.id) {
                continue;
            }
            if visited_sg_ids.len() >= MAX_SECTION_GROUP_TRAVERSAL {
                complete = false;
                break;
            }
            if visited_sg_ids.insert(g.id.clone()) {
                collected_groups.push(g.clone());
                queue.push_back(g);
            }
        }

        while let Some(sg) = queue.pop_front() {
            let eff_nb_id = sg.notebook_id.as_deref().or(fallback_notebook_id);
            let (secs_res, child_groups_res) = tokio::join!(
                self.list_section_group_sections(scope, &sg.id, eff_nb_id),
                self.list_child_section_groups(scope, &sg.id, eff_nb_id)
            );

            match secs_res {
                Ok(secs) => {
                    for mut sec in secs {
                        if sec.parent_section_group_name.is_none() {
                            sec.parent_section_group_name = Some(sg.display_name.clone());
                        }
                        if seen_sections.insert(sec.section_key.clone()) {
                            collected_sections.push(sec);
                        }
                    }
                }
                Err(_) => complete = false,
            }

            match child_groups_res {
                Ok(children) => {
                    for child in children {
                        if visited_sg_ids.contains(&child.id) {
                            continue;
                        }
                        if visited_sg_ids.len() >= MAX_SECTION_GROUP_TRAVERSAL {
                            complete = false;
                            break;
                        }
                        if visited_sg_ids.insert(child.id.clone()) {
                            collected_groups.push(child.clone());
                            queue.push_back(child);
                        }
                    }
                }
                Err(_) => complete = false,
            }
        }

        (collected_groups, collected_sections, complete)
    }

    pub(super) async fn collect_notebook_section_groups_and_sections(
        &self,
        scope: &OnenoteScope,
        nb_id: &str,
        visited_sg_ids: &mut HashSet<String>,
    ) -> Result<(Vec<OnenoteSectionGroup>, Vec<OnenoteSection>, bool)> {
        let (direct_secs_res, direct_groups_res) = tokio::join!(
            self.list_onenote_sections_direct(scope, Some(nb_id)),
            self.list_onenote_section_groups(scope, Some(nb_id))
        );

        let mut sections: Vec<OnenoteSection> = Vec::new();
        let mut seen_sections: HashSet<String> = HashSet::new();
        let mut direct_err = None;

        match direct_secs_res {
            Ok(direct_secs) => {
                for sec in direct_secs {
                    if seen_sections.insert(sec.section_key.clone()) {
                        sections.push(sec);
                    }
                }
            }
            Err(err) => {
                direct_err = Some(err);
            }
        }

        let (groups, grouped_secs, groups_complete) = match direct_groups_res {
            Ok(top_groups) => {
                self.traverse_section_groups(scope, top_groups, Some(nb_id), visited_sg_ids)
                    .await
            }
            Err(_) => (Vec::new(), Vec::new(), false),
        };
        // Partial when the direct section list failed (but grouped sections
        // were found) or any part of the section-group walk failed.
        let complete = direct_err.is_none() && groups_complete;

        for sec in grouped_secs {
            if seen_sections.insert(sec.section_key.clone()) {
                sections.push(sec);
            }
        }

        if let Some(err) = direct_err {
            if sections.is_empty() {
                return Err(err);
            }
        }

        Ok((groups, sections, complete))
    }
}
