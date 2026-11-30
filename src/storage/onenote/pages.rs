use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::models::{OnenotePageSummary, OnenoteScope};

use super::{
    mappers::{bool_to_i32, map_page_summary_row},
    normalized_page_key,
};

#[derive(PartialEq)]
struct PageSearchFields {
    section_key: String,
    title: String,
    notebook_name: String,
    section_name: String,
    // None represents a retained body. A list upsert can only retain or clear body_plain.
    preview: Option<String>,
}

fn map_page_search_fields(row: &rusqlite::Row<'_>) -> rusqlite::Result<PageSearchFields> {
    Ok(PageSearchFields {
        section_key: row.get(0)?,
        title: row.get(1)?,
        notebook_name: row.get(2)?,
        section_name: row.get(3)?,
        preview: row.get(4)?,
    })
}

pub(super) fn upsert_onenote_pages_in_tx(
    tx: &Transaction<'_>,
    items: &[OnenotePageSummary],
    preserve_detail_key: Option<&str>,
) -> Result<Vec<String>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let page_keys: Vec<String> = items.iter().map(normalized_page_key).collect();
    let mut existing_stmt = tx.prepare_cached(
        "SELECT section_key, title, COALESCE(notebook_name, ''), COALESCE(section_name, ''),
                CASE
                    WHEN body_plain IS NULL THEN COALESCE(preview_text, '')
                    WHEN ?2 IS NOT NULL AND ?2 IS NOT last_modified_at THEN
                        CASE WHEN body_plain = COALESCE(?3, '') THEN COALESCE(?3, '') END
                END,
                last_modified_at, detail_json IS NOT NULL,
                EXISTS(SELECT 1 FROM onenote_fts WHERE rowid = onenote_pages.rowid)
         FROM onenote_pages WHERE page_key = ?1",
    )?;
    let mut page_stmt = tx.prepare_cached(
        "
        INSERT INTO onenote_pages (
            page_key, id, scope_json, scope_key, section_key, section_id,
            section_name, notebook_id, notebook_name, title, level, page_order,
            created_at, last_modified_at, content_url, web_url,
            preview_text, has_todo, detail_json, body_plain
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            COALESCE(?7, (SELECT display_name FROM onenote_sections WHERE section_key = ?5)),
            COALESCE(?8, (SELECT notebook_id FROM onenote_sections WHERE section_key = ?5)),
            COALESCE(?9, (SELECT notebook_name FROM onenote_sections WHERE section_key = ?5)),
            ?10, ?11, ?12,
            ?13, ?14, ?15, ?16,
            ?17, ?18, NULL, NULL
        )
        ON CONFLICT(page_key) DO UPDATE SET
            id = excluded.id,
            scope_json = excluded.scope_json,
            scope_key = excluded.scope_key,
            section_key = excluded.section_key,
            section_id = excluded.section_id,
            section_name = CASE
                WHEN excluded.section_key != onenote_pages.section_key THEN
                    COALESCE(
                        excluded.section_name,
                        (SELECT display_name FROM onenote_sections WHERE section_key = excluded.section_key)
                    )
                ELSE COALESCE(excluded.section_name, onenote_pages.section_name)
            END,
            notebook_id = CASE
                WHEN excluded.section_key != onenote_pages.section_key THEN
                    COALESCE(
                        excluded.notebook_id,
                        (SELECT notebook_id FROM onenote_sections WHERE section_key = excluded.section_key)
                    )
                ELSE COALESCE(excluded.notebook_id, onenote_pages.notebook_id)
            END,
            notebook_name = CASE
                WHEN excluded.section_key != onenote_pages.section_key THEN
                    COALESCE(
                        excluded.notebook_name,
                        (SELECT notebook_name FROM onenote_sections WHERE section_key = excluded.section_key)
                    )
                ELSE COALESCE(excluded.notebook_name, onenote_pages.notebook_name)
            END,
            title = excluded.title,
            level = excluded.level,
            page_order = excluded.page_order,
            created_at = COALESCE(excluded.created_at, onenote_pages.created_at),
            last_modified_at = COALESCE(excluded.last_modified_at, onenote_pages.last_modified_at),
            content_url = COALESCE(excluded.content_url, onenote_pages.content_url),
            web_url = COALESCE(excluded.web_url, onenote_pages.web_url),
            preview_text = CASE
                WHEN ?19 = 0 AND excluded.last_modified_at IS NOT NULL
                     AND (
                         onenote_pages.last_modified_at IS NULL
                         OR excluded.last_modified_at != onenote_pages.last_modified_at
                     )
                THEN excluded.preview_text
                ELSE COALESCE(excluded.preview_text, onenote_pages.preview_text)
            END,
            has_todo = CASE
                WHEN excluded.has_todo != 0 THEN 1
                WHEN ?19 = 0 AND excluded.last_modified_at IS NOT NULL
                     AND (
                         onenote_pages.last_modified_at IS NULL
                         OR excluded.last_modified_at != onenote_pages.last_modified_at
                     )
                THEN 0
                WHEN onenote_pages.detail_json IS NOT NULL THEN onenote_pages.has_todo
                ELSE 0
            END,
            detail_json = CASE
                WHEN ?19 != 0 AND excluded.last_modified_at IS NOT NULL
                     AND json_valid(onenote_pages.detail_json)
                THEN json_set(
                    onenote_pages.detail_json,
                    '$.summary.last_modified_at',
                    excluded.last_modified_at
                )
                WHEN ?19 = 0 AND excluded.last_modified_at IS NOT NULL
                     AND (
                         onenote_pages.last_modified_at IS NULL
                         OR excluded.last_modified_at != onenote_pages.last_modified_at
                     )
                THEN excluded.detail_json
                ELSE COALESCE(excluded.detail_json, onenote_pages.detail_json)
            END,
            body_plain = CASE
                WHEN ?19 = 0 AND excluded.last_modified_at IS NOT NULL
                     AND (
                         onenote_pages.last_modified_at IS NULL
                         OR excluded.last_modified_at != onenote_pages.last_modified_at
                     )
                THEN excluded.body_plain
                ELSE COALESCE(excluded.body_plain, onenote_pages.body_plain)
            END
        RETURNING section_key, title, COALESCE(notebook_name, ''), COALESCE(section_name, ''),
                  CASE WHEN body_plain IS NULL THEN COALESCE(preview_text, '') END,
                  rowid
        ",
    )?;

    let mut fts_del_stmt = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
    let mut fts_ins_stmt = tx.prepare_cached(
        "
        INSERT INTO onenote_fts (
            rowid, page_key, section_key, title, notebook_name, section_name, body_plain
        )
        SELECT
            rowid,
            page_key,
            section_key,
            title,
            COALESCE(notebook_name, ''),
            COALESCE(section_name, ''),
            COALESCE(body_plain, preview_text, '')
        FROM onenote_pages
        WHERE rowid = ?1
        ",
    )?;

    let mut invalidated_keys = Vec::new();
    for (item, page_key) in items.iter().zip(page_keys) {
        let scope_key = item.scope.scope_key();
        let scope_json = serde_json::to_string(&item.scope)?;
        let section_key = item.scope.make_entity_key(&item.section_id);
        let preview_clean = item
            .preview_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let preserve_detail = preserve_detail_key == Some(page_key.as_str());
        let invalidating_mod = item
            .last_modified_at
            .as_deref()
            .filter(|_| !preserve_detail);
        let existing = existing_stmt
            .query_row(params![page_key, invalidating_mod, preview_clean], |r| {
                Ok((
                    map_page_search_fields(r)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, bool>(7)?,
                ))
            })
            .optional()?;
        if existing
            .as_ref()
            .is_some_and(|(_, existing_mod, had_detail, _)| {
                *had_detail
                    && invalidating_mod.is_some()
                    && invalidating_mod != existing_mod.as_deref()
            })
        {
            invalidated_keys.push(page_key.clone());
        }

        let (search_fields, page_rowid) = page_stmt.query_row(
            params![
                page_key,
                item.id,
                scope_json,
                scope_key,
                section_key,
                item.section_id,
                item.section_name,
                item.notebook_id,
                item.notebook_name,
                item.title,
                item.level,
                item.order,
                item.created_at,
                item.last_modified_at,
                item.content_url,
                item.web_url,
                preview_clean,
                bool_to_i32(item.has_todo),
                bool_to_i32(preserve_detail),
            ],
            |r| Ok((map_page_search_fields(r)?, r.get::<_, i64>(5)?)),
        )?;

        let was_indexed = existing.as_ref().is_some_and(|(_, _, _, indexed)| *indexed);
        if !was_indexed || existing.as_ref().map(|(fields, _, _, _)| fields) != Some(&search_fields)
        {
            if was_indexed {
                fts_del_stmt.execute(params![page_rowid])?;
            }
            fts_ins_stmt.execute(params![page_rowid])?;
        }
    }
    Ok(invalidated_keys)
}

pub fn upsert_onenote_pages(conn: &mut Connection, items: &[OnenotePageSummary]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    let _ = upsert_onenote_pages_in_tx(&tx, items, None)?;
    tx.commit()?;
    Ok(())
}

pub fn list_onenote_page_keys(conn: &Connection, section_key: &str) -> Result<Vec<String>> {
    let trimmed = section_key.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let (sql, args) = if trimmed.contains('|') {
        (
            "SELECT page_key FROM onenote_pages WHERE section_key = ?1",
            vec![trimmed.to_owned()],
        )
    } else {
        (
            "SELECT page_key FROM onenote_pages WHERE section_key = ?1 OR section_id = ?2",
            vec![
                OnenoteScope::Me.make_entity_key(trimmed),
                trimmed.to_owned(),
            ],
        )
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get(0))?;
    rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

pub fn list_onenote_pages(conn: &Connection, section_key: &str) -> Result<Vec<OnenotePageSummary>> {
    let trimmed = section_key.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if trimmed.contains('|') {
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                page_key, id, scope_json, scope_key, section_id, section_name,
                notebook_id, notebook_name, title, level, page_order,
                created_at, last_modified_at, content_url, web_url, preview_text, has_todo
            FROM onenote_pages
            WHERE section_key = ?1
            ORDER BY page_order ASC, COALESCE(last_modified_at, '') DESC, id ASC
            ",
        )?;
        let rows = stmt.query_map(params![trimmed], map_page_summary_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let me_key = OnenoteScope::Me.make_entity_key(trimmed);
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                page_key, id, scope_json, scope_key, section_id, section_name,
                notebook_id, notebook_name, title, level, page_order,
                created_at, last_modified_at, content_url, web_url, preview_text, has_todo
            FROM onenote_pages
            WHERE section_key = ?1 OR section_id = ?2
            ORDER BY page_order ASC, COALESCE(last_modified_at, '') DESC, id ASC
            ",
        )?;
        let rows = stmt.query_map(params![me_key, trimmed], map_page_summary_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

/// Keeps the cached `level` / `page_order` of `pages` already stored in
/// `section_key`, for page lists fetched without `pagelevel=true` (Graph then
/// returns no hierarchy, only placeholder `0` levels and list positions).
/// Pages not cached in the section yet become root pages placed after the
/// cached ones, so they never split a cached parent from its subpages.
pub fn preserve_cached_page_hierarchy(
    conn: &Connection,
    section_key: &str,
    pages: &mut [OnenotePageSummary],
) -> Result<()> {
    let trimmed = section_key.trim();
    if trimmed.is_empty() || pages.is_empty() {
        return Ok(());
    }
    let canonical = if trimmed.contains('|') {
        trimmed.to_string()
    } else {
        OnenoteScope::Me.make_entity_key(trimmed)
    };
    let mut stmt = conn.prepare_cached(
        "SELECT page_key, level, page_order FROM onenote_pages WHERE section_key = ?1",
    )?;
    let cached: std::collections::HashMap<String, (i32, i32)> = stmt
        .query_map(params![canonical], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if cached.is_empty() {
        return Ok(());
    }
    let mut next_order = cached
        .values()
        .map(|&(_, order)| order)
        .max()
        .unwrap_or(-1)
        .saturating_add(1);
    for page in pages.iter_mut() {
        match cached.get(&page.page_key) {
            Some(&(level, order)) => {
                page.level = level;
                page.order = order;
            }
            None => {
                page.level = 0;
                page.order = next_order;
                next_order = next_order.saturating_add(1);
            }
        }
    }
    Ok(())
}
