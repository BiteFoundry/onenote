use anyhow::Result;
use bitefoundry_sqlite::{build_fts5_query, escape_like, should_use_like_fallback, FtsTokenizer};
use rusqlite::{params, Connection};

use crate::models::{OnenotePageSummary, OnenoteSearchHit};

use super::mappers::{map_onenote_search_hit_row, map_page_summary_row};

/// Section restriction for the page search.
#[derive(Clone, Copy)]
enum SearchSectionFilter<'a> {
    All,
    /// One scoped section key or raw section ID.
    KeyOrId(&'a str),
    /// Any of these scoped section keys.
    Keys(&'a [String]),
}

pub fn search_onenote_pages(
    conn: &Connection,
    query: &str,
    section_key_filter: Option<&str>,
    limit: usize,
    trigram_enabled: bool,
) -> Result<Vec<OnenoteSearchHit>> {
    let filter = match section_key_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sec) => SearchSectionFilter::KeyOrId(sec),
        None => SearchSectionFilter::All,
    };
    search_onenote_pages_filtered(conn, query, filter, limit, trigram_enabled)
}

/// Searches only pages whose scoped section key is one of `section_keys`.
/// An empty slice matches nothing.
pub fn search_onenote_pages_in_sections(
    conn: &Connection,
    query: &str,
    section_keys: &[String],
    limit: usize,
    trigram_enabled: bool,
) -> Result<Vec<OnenoteSearchHit>> {
    if section_keys.is_empty() {
        return Ok(Vec::new());
    }
    search_onenote_pages_filtered(
        conn,
        query,
        SearchSectionFilter::Keys(section_keys),
        limit,
        trigram_enabled,
    )
}

fn search_onenote_pages_filtered(
    conn: &Connection,
    query: &str,
    filter: SearchSectionFilter<'_>,
    limit: usize,
    trigram_enabled: bool,
) -> Result<Vec<OnenoteSearchHit>> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    let tokenizer = if trigram_enabled {
        FtsTokenizer::Trigram
    } else {
        FtsTokenizer::Unicode61
    };
    if !should_use_like_fallback(trimmed, tokenizer) {
        if let Some(fts_query) = build_fts5_query(trimmed) {
            if let Ok(hits) = run_onenote_fts_search(conn, &fts_query, trimmed, filter, limit) {
                if !hits.is_empty() {
                    return Ok(hits);
                }
            }
        }
    }

    run_onenote_like_search(conn, trimmed, filter, limit)
}

fn run_onenote_fts_search(
    conn: &Connection,
    fts_query: &str,
    raw_query: &str,
    filter: SearchSectionFilter<'_>,
    limit: usize,
) -> Result<Vec<OnenoteSearchHit>> {
    match filter {
        SearchSectionFilter::All => {
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_fts f
                JOIN onenote_pages p ON p.rowid = f.rowid
                WHERE onenote_fts MATCH ?1
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?2
                ",
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        SearchSectionFilter::KeyOrId(sec) => {
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_fts f
                JOIN onenote_pages p ON p.rowid = f.rowid
                WHERE onenote_fts MATCH ?1
                  AND (p.section_key = ?2 OR p.section_id = ?2)
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?3
                ",
            )?;
            let rows = stmt.query_map(params![fts_query, sec, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        SearchSectionFilter::Keys(keys) => {
            let keys_json = serde_json::to_string(keys)?;
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_fts f
                JOIN onenote_pages p ON p.rowid = f.rowid
                WHERE onenote_fts MATCH ?1
                  AND p.section_key IN (SELECT value FROM json_each(?2))
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?3
                ",
            )?;
            let rows = stmt.query_map(params![fts_query, keys_json, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    }
}

fn run_onenote_like_search(
    conn: &Connection,
    raw_query: &str,
    filter: SearchSectionFilter<'_>,
    limit: usize,
) -> Result<Vec<OnenoteSearchHit>> {
    let pattern = format!("%{}%", escape_like(&raw_query.to_lowercase()));
    match filter {
        SearchSectionFilter::All => {
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_pages p
                WHERE (
                    LOWER(p.title) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.body_plain, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.preview_text, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.notebook_name, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.section_name, '')) LIKE ?1 ESCAPE '\\'
                )
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?2
                ",
            )?;
            let rows = stmt.query_map(params![pattern, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        SearchSectionFilter::KeyOrId(sec) => {
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_pages p
                WHERE (
                    LOWER(p.title) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.body_plain, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.preview_text, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.notebook_name, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.section_name, '')) LIKE ?1 ESCAPE '\\'
                )
                  AND (p.section_key = ?2 OR p.section_id = ?2)
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?3
                ",
            )?;
            let rows = stmt.query_map(params![pattern, sec, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
        SearchSectionFilter::Keys(keys) => {
            let keys_json = serde_json::to_string(keys)?;
            let mut stmt = conn.prepare_cached(
                "
                SELECT
                    p.page_key, p.id, p.scope_json, p.scope_key, p.notebook_name,
                    p.section_id, p.section_name, p.title, p.last_modified_at,
                    COALESCE(p.body_plain, ''), COALESCE(p.preview_text, ''), p.web_url
                FROM onenote_pages p
                WHERE (
                    LOWER(p.title) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.body_plain, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.preview_text, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.notebook_name, '')) LIKE ?1 ESCAPE '\\'
                    OR LOWER(COALESCE(p.section_name, '')) LIKE ?1 ESCAPE '\\'
                )
                  AND p.section_key IN (SELECT value FROM json_each(?2))
                ORDER BY COALESCE(p.last_modified_at, '') DESC, p.page_order ASC, p.id DESC
                LIMIT ?3
                ",
            )?;
            let rows = stmt.query_map(params![pattern, keys_json, limit as i64], |row| {
                map_onenote_search_hit_row(row, raw_query)
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }
    }
}

/// Cached pages that `resolver::resolve_page_in_slice` can match for `query`:
/// an ID or page-key prefix, or a title containing the query. Every cached page
/// is scanned (no row window) and titles are compared in Rust because SQLite's
/// `LOWER` only folds ASCII. Order matches `Storage::list_all_onenote_pages`.
pub fn list_onenote_page_lookup_candidates(
    conn: &Connection,
    query: &str,
) -> Result<Vec<OnenotePageSummary>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let q_lower = q.to_lowercase();
    let mut stmt = conn.prepare_cached(
        "
        SELECT
            page_key, id, scope_json, scope_key, section_id, section_name,
            notebook_id, notebook_name, title, level, page_order,
            created_at, last_modified_at, content_url, web_url, preview_text, has_todo
        FROM onenote_pages
        ORDER BY last_modified_at DESC, page_order ASC, title COLLATE NOCASE ASC
        ",
    )?;
    let rows = stmt.query_map([], |row| {
        let page_key: String = row.get(0)?;
        let id: String = row.get(1)?;
        let title: String = row.get(8)?;
        if id.starts_with(q) || page_key.starts_with(q) || title.to_lowercase().contains(&q_lower) {
            map_page_summary_row(row).map(Some)
        } else {
            Ok(None)
        }
    })?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(page) = row? {
            out.push(page);
        }
    }
    Ok(out)
}

/// Distinct `(section_key, section_id, section_name)` carried by cached pages.
pub fn list_onenote_page_section_refs(
    conn: &Connection,
) -> Result<Vec<(String, String, Option<String>)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT section_key, section_id, section_name FROM onenote_pages",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}
