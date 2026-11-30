use bitefoundry_sqlite::build_contextual_snippet;
use rusqlite::Row;

use crate::models::{
    OnenoteNotebook, OnenotePageSummary, OnenoteScope, OnenoteSearchHit, OnenoteSection,
    OnenoteSectionGroup,
};

pub(super) fn parse_scope_from_row(scope_json: &str, scope_key: &str) -> OnenoteScope {
    serde_json::from_str::<OnenoteScope>(scope_json)
        .ok()
        .or_else(|| OnenoteScope::from_scope_key(scope_key, None))
        .unwrap_or(OnenoteScope::Me)
}

pub(super) fn map_notebook_row(row: &Row<'_>) -> rusqlite::Result<OnenoteNotebook> {
    let scope_json: String = row.get(2)?;
    let scope_key: String = row.get(3)?;
    let is_default_int: i32 = row.get(6)?;
    let is_shared_int: i32 = row.get(7)?;
    Ok(OnenoteNotebook {
        notebook_key: row.get(0)?,
        id: row.get(1)?,
        scope: parse_scope_from_row(&scope_json, &scope_key),
        display_name: row.get(4)?,
        color: row.get(5)?,
        is_default: is_default_int != 0,
        is_shared: is_shared_int != 0,
        user_role: row.get(8)?,
        created_at: row.get(9)?,
        last_modified_at: row.get(10)?,
        created_by: row.get(11)?,
        web_url: row.get(12)?,
    })
}

pub(super) fn map_section_group_row(row: &Row<'_>) -> rusqlite::Result<OnenoteSectionGroup> {
    let scope_json: String = row.get(2)?;
    let scope_key: String = row.get(3)?;
    Ok(OnenoteSectionGroup {
        section_group_key: row.get(0)?,
        id: row.get(1)?,
        scope: parse_scope_from_row(&scope_json, &scope_key),
        notebook_id: row.get(4)?,
        parent_section_group_id: row.get(5)?,
        display_name: row.get(6)?,
        created_at: row.get(7)?,
        last_modified_at: row.get(8)?,
    })
}

pub(super) fn map_section_row(row: &Row<'_>) -> rusqlite::Result<OnenoteSection> {
    let scope_json: String = row.get(2)?;
    let scope_key: String = row.get(3)?;
    let is_default_int: i32 = row.get(10)?;
    Ok(OnenoteSection {
        section_key: row.get(0)?,
        id: row.get(1)?,
        scope: parse_scope_from_row(&scope_json, &scope_key),
        notebook_id: row.get(4)?,
        notebook_name: row.get(5)?,
        parent_section_group_id: row.get(6)?,
        parent_section_group_name: row.get(7)?,
        display_name: row.get(8)?,
        color: row.get(9)?,
        is_default: is_default_int != 0,
        pages_url: row.get(11)?,
        created_at: row.get(12)?,
        last_modified_at: row.get(13)?,
        web_url: row.get(14)?,
    })
}

pub(super) fn map_page_summary_row(row: &Row<'_>) -> rusqlite::Result<OnenotePageSummary> {
    let scope_json: String = row.get(2)?;
    let scope_key: String = row.get(3)?;
    let has_todo_int: i32 = row.get(16)?;
    Ok(OnenotePageSummary {
        page_key: row.get(0)?,
        id: row.get(1)?,
        scope: parse_scope_from_row(&scope_json, &scope_key),
        section_id: row.get(4)?,
        section_name: row.get(5)?,
        notebook_id: row.get(6)?,
        notebook_name: row.get(7)?,
        title: row.get(8)?,
        level: row.get(9)?,
        order: row.get(10)?,
        created_at: row.get(11)?,
        last_modified_at: row.get(12)?,
        content_url: row.get(13)?,
        web_url: row.get(14)?,
        preview_text: row.get(15)?,
        has_todo: has_todo_int != 0,
    })
}

pub(super) fn map_onenote_search_hit_row(
    row: &Row<'_>,
    raw_query: &str,
) -> rusqlite::Result<OnenoteSearchHit> {
    let page_key: String = row.get(0)?;
    let page_id: String = row.get(1)?;
    let scope_json: String = row.get(2)?;
    let scope_key: String = row.get(3)?;
    let notebook_name: Option<String> = row.get(4)?;
    let section_id: String = row.get(5)?;
    let section_name: Option<String> = row.get(6)?;
    let title: String = row.get(7)?;
    let last_modified_at: Option<String> = row.get(8)?;
    let body_plain: String = row.get(9)?;
    let preview_text: String = row.get(10)?;
    let web_url: Option<String> = row.get(11)?;

    let body_source = if body_plain.trim().is_empty() {
        preview_text.as_str()
    } else {
        body_plain.as_str()
    };
    let snippet = build_onenote_snippet(
        &title,
        body_source,
        section_name.as_deref(),
        notebook_name.as_deref(),
        raw_query,
        120,
    );

    Ok(OnenoteSearchHit {
        page_key,
        page_id,
        scope: parse_scope_from_row(&scope_json, &scope_key),
        notebook_name,
        section_id,
        section_name,
        title,
        last_modified_at,
        snippet,
        web_url,
    })
}

pub(super) fn build_onenote_snippet(
    title: &str,
    body_plain: &str,
    section_name: Option<&str>,
    notebook_name: Option<&str>,
    query: &str,
    max_chars: usize,
) -> String {
    let source = if !body_plain.trim().is_empty() {
        body_plain
    } else if !title.trim().is_empty() {
        title.trim()
    } else {
        section_name.or(notebook_name).unwrap_or("(No content)")
    };
    build_contextual_snippet(source, query, max_chars)
}

pub(super) fn derive_plain_preview(body_plain: &str, max_chars: usize) -> Option<String> {
    let single_line = body_plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        return None;
    }
    if single_line.chars().count() <= max_chars {
        Some(single_line)
    } else {
        let truncated: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        Some(format!("{truncated}…"))
    }
}

pub(super) fn bool_to_i32(v: bool) -> i32 {
    if v {
        1
    } else {
        0
    }
}
