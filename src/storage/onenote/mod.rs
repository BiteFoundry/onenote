//! SQLite persistence and FTS5 (`trigram` + `LIKE` hybrid) search for Microsoft OneNote.

mod hierarchy;
mod mappers;
mod page_detail;
mod pages;
mod reconcile;
mod search;

#[cfg(test)]
mod tests;

use crate::models::{OnenoteNotebook, OnenotePageSummary, OnenoteSection, OnenoteSectionGroup};

pub use hierarchy::{
    list_onenote_notebooks, list_onenote_section_groups, list_onenote_sections,
    upsert_onenote_notebooks, upsert_onenote_section_groups, upsert_onenote_sections,
};
pub use page_detail::{
    count_onenote_pages, delete_onenote_page, get_onenote_page_detail, get_onenote_page_summary,
    upsert_onenote_page_detail,
};
pub use pages::{
    list_onenote_page_keys, list_onenote_pages, preserve_cached_page_hierarchy,
    upsert_onenote_pages,
};
pub use reconcile::{
    prune_onenote_section_pages, prune_onenote_section_pages_preserving_set,
    reconcile_onenote_hierarchy, reconcile_onenote_hierarchy_for_scopes,
    reconcile_onenote_notebook_sections, reconcile_onenote_notebooks_for_scopes,
    reconcile_onenote_section_pages, reconcile_onenote_section_pages_preserving,
    reconcile_onenote_section_pages_preserving_set,
    reconcile_onenote_section_pages_returning_invalidated, reconcile_onenote_sections_for_scopes,
};
pub use search::{
    list_onenote_page_lookup_candidates, list_onenote_page_section_refs, search_onenote_pages,
    search_onenote_pages_in_sections,
};

pub(super) fn normalized_notebook_key(nb: &OnenoteNotebook) -> String {
    if nb.notebook_key.trim().is_empty() {
        nb.scope.make_entity_key(&nb.id)
    } else {
        nb.notebook_key.clone()
    }
}

pub(super) fn normalized_section_group_key(sg: &OnenoteSectionGroup) -> String {
    if sg.section_group_key.trim().is_empty() {
        sg.scope.make_entity_key(&sg.id)
    } else {
        sg.section_group_key.clone()
    }
}

pub(super) fn normalized_section_key(sec: &OnenoteSection) -> String {
    if sec.section_key.trim().is_empty() {
        sec.scope.make_entity_key(&sec.id)
    } else {
        sec.section_key.clone()
    }
}

pub(super) fn normalized_page_key(item: &OnenotePageSummary) -> String {
    if item.page_key.trim().is_empty() {
        item.scope.make_entity_key(&item.id)
    } else {
        item.page_key.clone()
    }
}
