use serde::{Deserialize, Serialize};

use crate::graph::client::GraphIdentitySet;
use crate::models::{
    split_onenote_entity_key, OnenoteNotebook, OnenotePageSummary, OnenoteScope, OnenoteSection,
    OnenoteSectionGroup,
};

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenoteLink {
    #[serde(default)]
    href: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenoteLinks {
    #[serde(rename = "oneNoteWebUrl", default)]
    onenote_web_url: Option<GraphOnenoteLink>,
}

impl GraphOnenoteLinks {
    fn web_url(self) -> Option<String> {
        self.onenote_web_url
            .and_then(|l| l.href)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphParentEntity {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
}

impl GraphParentEntity {
    fn into_id_and_name(self) -> (Option<String>, Option<String>) {
        let id = self
            .id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let name = self
            .display_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (id, name)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphJoinedTeamLite {
    #[serde(default)]
    pub(super) id: String,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenoteNotebook {
    #[serde(default)]
    pub(super) id: String,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(rename = "isDefault", default)]
    is_default: bool,
    #[serde(rename = "isShared", default)]
    is_shared: bool,
    #[serde(rename = "userRole", default)]
    user_role: Option<String>,
    #[serde(rename = "createdDateTime", default)]
    created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    last_modified_date_time: Option<String>,
    #[serde(rename = "createdBy", default)]
    created_by: Option<GraphIdentitySet>,
    #[serde(default)]
    links: Option<GraphOnenoteLinks>,
}

impl GraphOnenoteNotebook {
    pub(super) fn into_notebook(self, scope: &OnenoteScope) -> OnenoteNotebook {
        let id = self.id;
        let notebook_key = scope.make_entity_key(&id);
        let display_name = self
            .display_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        let created_by = self
            .created_by
            .as_ref()
            .and_then(|c| c.primary_name())
            .map(str::to_string);

        OnenoteNotebook {
            notebook_key,
            id,
            scope: scope.clone(),
            display_name,
            color: self
                .color
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            is_default: self.is_default,
            is_shared: self.is_shared,
            user_role: self
                .user_role
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            created_at: self.created_date_time.filter(|s| !s.trim().is_empty()),
            last_modified_at: self
                .last_modified_date_time
                .filter(|s| !s.trim().is_empty()),
            created_by,
            web_url: self.links.and_then(GraphOnenoteLinks::web_url),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenoteSectionGroup {
    #[serde(default)]
    pub(super) id: String,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
    #[serde(rename = "createdDateTime", default)]
    created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    last_modified_date_time: Option<String>,
    #[serde(rename = "parentNotebook", default)]
    parent_notebook: Option<GraphParentEntity>,
    #[serde(rename = "parentSectionGroup", default)]
    parent_section_group: Option<GraphParentEntity>,
}

impl GraphOnenoteSectionGroup {
    pub(super) fn into_section_group(
        self,
        scope: &OnenoteScope,
        fallback_notebook_id: Option<&str>,
    ) -> OnenoteSectionGroup {
        let id = self.id;
        let section_group_key = scope.make_entity_key(&id);
        let notebook_id = self
            .parent_notebook
            .and_then(|p| p.into_id_and_name().0)
            .or_else(|| fallback_notebook_id.map(str::to_string));
        let parent_section_group_id = self
            .parent_section_group
            .and_then(|p| p.into_id_and_name().0);
        let display_name = self
            .display_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());

        OnenoteSectionGroup {
            section_group_key,
            id,
            scope: scope.clone(),
            notebook_id,
            parent_section_group_id,
            display_name,
            created_at: self.created_date_time.filter(|s| !s.trim().is_empty()),
            last_modified_at: self
                .last_modified_date_time
                .filter(|s| !s.trim().is_empty()),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenoteSection {
    #[serde(default)]
    pub(super) id: String,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(rename = "isDefault", default)]
    is_default: bool,
    #[serde(rename = "pagesUrl", default)]
    pages_url: Option<String>,
    #[serde(rename = "createdDateTime", default)]
    created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    last_modified_date_time: Option<String>,
    #[serde(rename = "parentNotebook", default)]
    parent_notebook: Option<GraphParentEntity>,
    #[serde(rename = "parentSectionGroup", default)]
    parent_section_group: Option<GraphParentEntity>,
    #[serde(default)]
    links: Option<GraphOnenoteLinks>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NotebookDriveItem {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "eTag")]
    pub(super) etag: Option<String>,
    pub(super) package: Option<DriveItemPackage>,
    pub(super) parent_reference: Option<DriveItemParent>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DriveItemPackage {
    #[serde(rename = "type")]
    pub(super) kind: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct DriveItemParent {
    pub(super) drive_id: String,
    pub(super) id: String,
}

#[derive(Debug, Serialize)]
pub struct RenamedNotebookStorage {
    pub drive_id: String,
    pub item_id: String,
    pub parent_id: String,
    pub name: String,
    pub changed: bool,
}

impl GraphOnenoteSection {
    pub(super) fn into_section(
        self,
        scope: &OnenoteScope,
        fallback_notebook_id: Option<&str>,
    ) -> OnenoteSection {
        let id = self.id;
        let section_key = scope.make_entity_key(&id);
        let (nb_id, notebook_name) = self
            .parent_notebook
            .map(GraphParentEntity::into_id_and_name)
            .unwrap_or((None, None));
        let notebook_id = nb_id.or_else(|| fallback_notebook_id.map(str::to_string));
        let (parent_section_group_id, parent_section_group_name) = self
            .parent_section_group
            .map(GraphParentEntity::into_id_and_name)
            .unwrap_or((None, None));
        let display_name = self
            .display_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());

        OnenoteSection {
            section_key,
            id,
            scope: scope.clone(),
            notebook_id,
            notebook_name,
            parent_section_group_id,
            parent_section_group_name,
            display_name,
            color: self
                .color
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            is_default: self.is_default,
            pages_url: self
                .pages_url
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            created_at: self.created_date_time.filter(|s| !s.trim().is_empty()),
            last_modified_at: self
                .last_modified_date_time
                .filter(|s| !s.trim().is_empty()),
            web_url: self.links.and_then(GraphOnenoteLinks::web_url),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GraphOnenotePage {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    level: Option<i32>,
    #[serde(default)]
    order: Option<i32>,
    #[serde(rename = "createdDateTime", default)]
    created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    last_modified_date_time: Option<String>,
    #[serde(rename = "contentUrl", default)]
    content_url: Option<String>,
    #[serde(default)]
    links: Option<GraphOnenoteLinks>,
    #[serde(rename = "parentSection", default)]
    pub(super) parent_section: Option<GraphParentEntity>,
    #[serde(rename = "parentNotebook", default)]
    parent_notebook: Option<GraphParentEntity>,
}

impl GraphOnenotePage {
    pub(super) fn into_page_summary(
        self,
        scope: &OnenoteScope,
        fallback_section_id: Option<&str>,
        fallback_order: i32,
    ) -> OnenotePageSummary {
        let id = self.id;
        let page_key = scope.make_entity_key(&id);
        let (sec_id, section_name) = self
            .parent_section
            .map(GraphParentEntity::into_id_and_name)
            .unwrap_or((None, None));
        let section_id = sec_id
            .or_else(|| fallback_section_id.map(str::to_string))
            .unwrap_or_default();
        let (notebook_id, notebook_name) = self
            .parent_notebook
            .map(GraphParentEntity::into_id_and_name)
            .unwrap_or((None, None));
        let title = self
            .title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(Untitled)".to_string());

        OnenotePageSummary {
            page_key,
            id,
            scope: scope.clone(),
            section_id,
            section_name,
            notebook_id,
            notebook_name,
            title,
            level: self.level.unwrap_or(0).max(0),
            order: self.order.unwrap_or(fallback_order),
            created_at: self.created_date_time.filter(|s| !s.trim().is_empty()),
            last_modified_at: self
                .last_modified_date_time
                .filter(|s| !s.trim().is_empty()),
            content_url: self
                .content_url
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            web_url: self.links.and_then(GraphOnenoteLinks::web_url),
            preview_text: None,
            has_todo: false,
        }
    }
}

pub(super) fn clean_raw_onenote_id(id_or_composite: &str) -> String {
    let trimmed = id_or_composite.trim();
    if trimmed.contains('|') {
        split_onenote_entity_key(trimmed).1
    } else {
        trimmed.to_string()
    }
}

pub(super) fn merge_fetched_page_summary(
    raw_meta: GraphOnenotePage,
    scope: &OnenoteScope,
    cached_summary: Option<OnenotePageSummary>,
) -> OnenotePageSummary {
    let fallback_sec = cached_summary
        .as_ref()
        .map(|s| s.section_id.as_str())
        .filter(|s| !s.is_empty());
    let fallback_order = cached_summary.as_ref().map(|s| s.order).unwrap_or(0);
    // Without `pagelevel=true` Graph omits `level`; a placeholder 0 must not
    // flatten a cached subpage.
    let level_omitted = raw_meta.level.is_none();
    let mut fresh = raw_meta.into_page_summary(scope, fallback_sec, fallback_order);
    if let Some(cached) = cached_summary {
        let same_section = !fresh.section_id.is_empty()
            && !cached.section_id.is_empty()
            && fresh.section_id == cached.section_id;
        if same_section {
            if level_omitted {
                fresh.level = cached.level;
            }
            if fresh.section_name.is_none() {
                fresh.section_name = cached.section_name;
            }
            if fresh.notebook_id.is_none() {
                fresh.notebook_id = cached.notebook_id;
            }
            if fresh.notebook_name.is_none() {
                fresh.notebook_name = cached.notebook_name;
            }
        }
        if fresh.web_url.is_none() {
            fresh.web_url = cached.web_url;
        }
    }
    fresh
}

pub(super) fn is_pagelevel_bad_request(err: &anyhow::Error) -> bool {
    let full = err.to_string();
    let detail = full
        .split_once("): ")
        .map(|(_, d)| d)
        .unwrap_or(full.as_str())
        .to_ascii_lowercase();
    if !detail.contains("400") || detail.contains("10008") {
        return false;
    }
    detail.contains("pagelevel")
        || detail.contains("20152")
        || detail.contains("unsupported query parameter")
        || detail.contains("query parameter is not supported")
}

pub(super) fn is_unauthorized_error(err: &anyhow::Error) -> bool {
    let full = err.to_string();
    let detail = full
        .split_once("): ")
        .map(|(_, d)| d)
        .unwrap_or(full.as_str())
        .to_ascii_lowercase();
    detail.contains("401")
        || detail.contains("unauthorized")
        || detail.contains("invalidauthenticationtoken")
}

/// Returns `true` ONLY when Microsoft Graph returned an authoritative HTTP 404 or 410 status.
/// Non-404/410 statuses (e.g. 500/503 whose body mentions "404" or "not found") return `false`
/// so transient backend failures never evict cached local pages.
pub fn is_not_found_error(err: &anyhow::Error) -> bool {
    matches!(
        crate::graph::client::graph_http_status(err),
        Some(404 | 410)
    )
}
