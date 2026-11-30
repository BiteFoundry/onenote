use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{OnenotePageDetail, OnenotePageSummary};

use super::mappers::{bool_to_i32, derive_plain_preview, map_page_summary_row};

pub fn upsert_onenote_page_detail(conn: &mut Connection, detail: &OnenotePageDetail) -> Result<()> {
    let mut normalized = detail.clone();
    if normalized.summary.page_key.trim().is_empty() {
        normalized.summary.page_key = normalized
            .summary
            .scope
            .make_entity_key(&normalized.summary.id);
    }

    let page_key = normalized.summary.page_key.clone();
    let scope_key = normalized.summary.scope.scope_key();
    let scope_json = serde_json::to_string(&normalized.summary.scope)?;
    let section_key = normalized
        .summary
        .scope
        .make_entity_key(&normalized.summary.section_id);
    let preview_text = normalized
        .summary
        .preview_text
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| derive_plain_preview(&normalized.body_plain, 140));
    let has_todo = normalized.summary.has_todo
        || normalized
            .blocks
            .iter()
            .any(|b| b.tag.as_ref().map(|t| t.is_todo()).unwrap_or(false));
    let detail_json = serde_json::to_string(&normalized)?;

    let tx = conn.transaction()?;
    {
        let mut upsert_stmt = tx.prepare_cached(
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
                ?17, ?18, ?19, ?20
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
                preview_text = excluded.preview_text,
                has_todo = excluded.has_todo,
                detail_json = excluded.detail_json,
                body_plain = excluded.body_plain
            RETURNING rowid
            ",
        )?;
        let page_rowid: i64 = upsert_stmt.query_row(
            params![
                page_key,
                normalized.summary.id,
                scope_json,
                scope_key,
                section_key,
                normalized.summary.section_id,
                normalized.summary.section_name,
                normalized.summary.notebook_id,
                normalized.summary.notebook_name,
                normalized.summary.title,
                normalized.summary.level,
                normalized.summary.order,
                normalized.summary.created_at,
                normalized.summary.last_modified_at,
                normalized.summary.content_url,
                normalized.summary.web_url,
                preview_text,
                bool_to_i32(has_todo),
                detail_json,
                normalized.body_plain,
            ],
            |r| r.get(0),
        )?;

        let mut fts_del_stmt = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
        fts_del_stmt.execute(params![page_rowid])?;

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
        fts_ins_stmt.execute(params![page_rowid])?;
    }
    tx.commit()?;
    Ok(())
}

pub fn get_onenote_page_detail(
    conn: &Connection,
    page_key_or_id: &str,
) -> Result<Option<OnenotePageDetail>> {
    let key = page_key_or_id.trim();
    if key.is_empty() {
        return Ok(None);
    }

    type DetailRow = (
        Option<String>,
        String,
        i32,
        i32,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );

    let row_opt: Option<DetailRow> = {
        let mut stmt = conn.prepare_cached(
            "
            SELECT detail_json, title, level, page_order, last_modified_at,
                   section_id, section_name, notebook_id, notebook_name, preview_text
            FROM onenote_pages
            WHERE page_key = ?1
            ",
        )?;
        stmt.query_row(params![key], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })
        .optional()?
    };

    let row_data = match row_opt {
        Some(data) => Some(data),
        None => {
            let mut stmt = conn.prepare_cached(
                "
                SELECT detail_json, title, level, page_order, last_modified_at,
                       section_id, section_name, notebook_id, notebook_name, preview_text
                FROM onenote_pages
                WHERE id = ?1
                ORDER BY
                    CASE WHEN detail_json IS NOT NULL THEN 0 ELSE 1 END ASC,
                    COALESCE(last_modified_at, '') DESC
                LIMIT 1
                ",
            )?;
            stmt.query_row(params![key], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })
            .optional()?
        }
    };

    let Some((
        Some(detail_json),
        row_title,
        row_level,
        row_order,
        row_modified,
        row_section_id,
        row_section_name,
        row_notebook_id,
        row_notebook_name,
        row_preview_text,
    )) = row_data
    else {
        return Ok(None);
    };

    let mut detail: OnenotePageDetail = serde_json::from_str(&detail_json)?;
    if let Some(row_mod) = row_modified.as_deref() {
        if detail.summary.last_modified_at.as_deref() != Some(row_mod) {
            return Ok(None);
        }
    }
    detail.summary.title = row_title;
    detail.summary.level = row_level;
    detail.summary.order = row_order;
    if !row_section_id.trim().is_empty() {
        detail.summary.section_id = row_section_id;
    }
    detail.summary.section_name = row_section_name;
    detail.summary.notebook_id = row_notebook_id;
    detail.summary.notebook_name = row_notebook_name;
    if row_modified.is_some() {
        detail.summary.last_modified_at = row_modified;
    }
    if row_preview_text.is_some() {
        detail.summary.preview_text = row_preview_text;
    }
    Ok(Some(detail))
}

pub fn get_onenote_page_summary(
    conn: &Connection,
    page_key_or_id: &str,
) -> Result<Option<OnenotePageSummary>> {
    let key = page_key_or_id.trim();
    if key.is_empty() {
        return Ok(None);
    }

    {
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                page_key, id, scope_json, scope_key, section_id, section_name,
                notebook_id, notebook_name, title, level, page_order,
                created_at, last_modified_at, content_url, web_url, preview_text, has_todo
            FROM onenote_pages
            WHERE page_key = ?1
            ",
        )?;
        if let Some(found) = stmt
            .query_row(params![key], map_page_summary_row)
            .optional()?
        {
            return Ok(Some(found));
        }
    }

    let mut stmt = conn.prepare_cached(
        "
        SELECT
            page_key, id, scope_json, scope_key, section_id, section_name,
            notebook_id, notebook_name, title, level, page_order,
            created_at, last_modified_at, content_url, web_url, preview_text, has_todo
        FROM onenote_pages
        WHERE id = ?1
        ORDER BY COALESCE(last_modified_at, '') DESC, page_key ASC
        LIMIT 1
        ",
    )?;
    stmt.query_row(params![key], map_page_summary_row)
        .optional()
        .map_err(Into::into)
}

pub fn delete_onenote_page(conn: &mut Connection, page_key_or_id: &str) -> Result<()> {
    let key = page_key_or_id.trim();
    if key.is_empty() {
        return Ok(());
    }

    let tx = conn.transaction()?;
    {
        let rowids: Vec<i64> = {
            let mut stmt = tx
                .prepare_cached("SELECT rowid FROM onenote_pages WHERE page_key = ?1 OR id = ?1")?;
            let rows = stmt.query_map(params![key], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !rowids.is_empty() {
            let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
            let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
            for rid in rowids {
                del_page.execute(params![rid])?;
                del_fts.execute(params![rid])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn count_onenote_pages(conn: &Connection) -> Result<(u64, u64)> {
    let mut stmt = conn.prepare_cached(
        "SELECT COUNT(*), COALESCE(SUM(detail_json IS NOT NULL), 0) FROM onenote_pages",
    )?;
    let (pages, pages_with_body): (i64, i64) =
        stmt.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok((pages.max(0) as u64, pages_with_body.max(0) as u64))
}
