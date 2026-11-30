use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{params, Connection, Transaction};

use crate::models::{
    OnenoteNotebook, OnenotePageSummary, OnenoteScope, OnenoteSection, OnenoteSectionGroup,
};

use super::{
    hierarchy::{
        upsert_onenote_notebooks_in_tx, upsert_onenote_section_groups_in_tx,
        upsert_onenote_sections, upsert_onenote_sections_in_tx,
    },
    normalized_notebook_key, normalized_page_key, normalized_section_group_key,
    normalized_section_key,
    pages::upsert_onenote_pages_in_tx,
};

/// Atomically upserts the current hierarchy snapshot and prunes stale notebooks,
/// section groups, sections, and orphaned pages + `onenote_fts` entries.
pub fn reconcile_onenote_hierarchy(
    conn: &mut Connection,
    notebooks: &[OnenoteNotebook],
    section_groups: &[OnenoteSectionGroup],
    sections: &[OnenoteSection],
    synced_all_scopes: bool,
) -> Result<()> {
    if synced_all_scopes {
        reconcile_onenote_hierarchy_inner(conn, notebooks, section_groups, sections, None)
    } else {
        let mut scopes = HashSet::new();
        for nb in notebooks {
            scopes.insert(nb.scope.scope_key());
        }
        for sg in section_groups {
            scopes.insert(sg.scope.scope_key());
        }
        for sec in sections {
            scopes.insert(sec.scope.scope_key());
        }
        reconcile_onenote_hierarchy_for_scopes(conn, notebooks, section_groups, sections, &scopes)
    }
}

/// Atomically upserts the current hierarchy snapshot and prunes stale notebooks,
/// section groups, sections, cursors, and orphaned pages ONLY within `complete_scopes`.
/// Any scope absent from `complete_scopes` (e.g. a failed group or unenumerated `site:*` scope)
/// is preserved intact.
pub fn reconcile_onenote_hierarchy_for_scopes(
    conn: &mut Connection,
    notebooks: &[OnenoteNotebook],
    section_groups: &[OnenoteSectionGroup],
    sections: &[OnenoteSection],
    complete_scopes: &HashSet<String>,
) -> Result<()> {
    reconcile_onenote_hierarchy_inner(
        conn,
        notebooks,
        section_groups,
        sections,
        Some(complete_scopes),
    )
}

fn reconcile_onenote_hierarchy_inner(
    conn: &mut Connection,
    notebooks: &[OnenoteNotebook],
    section_groups: &[OnenoteSectionGroup],
    sections: &[OnenoteSection],
    reconciled_scopes: Option<&HashSet<String>>,
) -> Result<()> {
    let tx = conn.transaction()?;

    upsert_onenote_notebooks_in_tx(&tx, notebooks)?;
    upsert_onenote_section_groups_in_tx(&tx, section_groups)?;
    upsert_onenote_sections_in_tx(&tx, sections, true)?;

    let keep_nb_keys: HashSet<String> = notebooks.iter().map(normalized_notebook_key).collect();
    let keep_sg_keys: HashSet<String> = section_groups
        .iter()
        .map(normalized_section_group_key)
        .collect();
    let keep_sec_keys: HashSet<String> = sections.iter().map(normalized_section_key).collect();

    let should_prune = reconciled_scopes.is_none_or(|scopes| !scopes.is_empty());

    if should_prune {
        let scope_in_reconciled = |scope_key: &str| -> bool {
            match reconciled_scopes {
                None => true,
                Some(scopes) => scopes.contains(scope_key),
            }
        };

        // Prune stale notebooks
        let stale_nbs: Vec<String> = {
            let mut stmt =
                tx.prepare_cached("SELECT notebook_key, scope_key FROM onenote_notebooks")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, scope)| scope_in_reconciled(scope) && !keep_nb_keys.contains(k))
                .map(|(k, _)| k)
                .collect()
        };
        if !stale_nbs.is_empty() {
            let mut del =
                tx.prepare_cached("DELETE FROM onenote_notebooks WHERE notebook_key = ?1")?;
            for k in stale_nbs {
                del.execute(params![k])?;
            }
        }

        // Prune stale section groups
        let stale_sgs: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT section_group_key, scope_key FROM onenote_section_groups",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, scope)| scope_in_reconciled(scope) && !keep_sg_keys.contains(k))
                .map(|(k, _)| k)
                .collect()
        };
        if !stale_sgs.is_empty() {
            let mut del = tx.prepare_cached(
                "DELETE FROM onenote_section_groups WHERE section_group_key = ?1",
            )?;
            for k in stale_sgs {
                del.execute(params![k])?;
            }
        }

        // Prune stale sections and their per-section sync cursors
        let stale_secs: Vec<String> = {
            let mut stmt =
                tx.prepare_cached("SELECT section_key, scope_key FROM onenote_sections")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, scope)| scope_in_reconciled(scope) && !keep_sec_keys.contains(k))
                .map(|(k, _)| k)
                .collect()
        };
        if !stale_secs.is_empty() {
            let mut del_sec =
                tx.prepare_cached("DELETE FROM onenote_sections WHERE section_key = ?1")?;
            let mut del_cur = tx.prepare_cached("DELETE FROM sync_cursors WHERE scope_key = ?1")?;
            for k in stale_secs {
                del_sec.execute(params![k])?;
                let cursor_key = format!("onenote:pages:{k}");
                del_cur.execute(params![cursor_key])?;
            }
        }

        // Prune orphaned pages (belonging to removed sections) and their FTS5 entries
        let orphan_rowids: Vec<i64> = {
            let mut stmt =
                tx.prepare_cached("SELECT rowid, section_key, scope_key FROM onenote_pages")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(_, sec_key, scope)| {
                    scope_in_reconciled(scope) && !keep_sec_keys.contains(sec_key)
                })
                .map(|(rid, _, _)| rid)
                .collect()
        };
        if !orphan_rowids.is_empty() {
            let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
            let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
            for rid in orphan_rowids {
                del_page.execute(params![rid])?;
                del_fts.execute(params![rid])?;
            }
        }
    }

    tx.commit()?;
    Ok(())
}

/// Atomically upserts notebooks and prunes deleted notebooks (plus their sections,
/// section groups, pages, FTS5 entries, and cursors) strictly within `complete_scopes`.
pub fn reconcile_onenote_notebooks_for_scopes(
    conn: &mut Connection,
    notebooks: &[OnenoteNotebook],
    complete_scopes: &HashSet<String>,
) -> Result<()> {
    let tx = conn.transaction()?;
    upsert_onenote_notebooks_in_tx(&tx, notebooks)?;

    if !complete_scopes.is_empty() {
        let keep_nb_keys: HashSet<String> = notebooks.iter().map(normalized_notebook_key).collect();
        let stale_nbs: Vec<(String, String, String)> = {
            let mut stmt =
                tx.prepare_cached("SELECT notebook_key, id, scope_key FROM onenote_notebooks")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, _, scope)| {
                    complete_scopes.contains(scope) && !keep_nb_keys.contains(k)
                })
                .collect()
        };
        if !stale_nbs.is_empty() {
            let mut del_nb =
                tx.prepare_cached("DELETE FROM onenote_notebooks WHERE notebook_key = ?1")?;
            let mut del_sg = tx.prepare_cached(
                "DELETE FROM onenote_section_groups WHERE scope_key = ?1 AND notebook_id = ?2",
            )?;
            let mut del_sec =
                tx.prepare_cached("DELETE FROM onenote_sections WHERE section_key = ?1")?;
            let mut del_cur = tx.prepare_cached("DELETE FROM sync_cursors WHERE scope_key = ?1")?;
            let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
            let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;

            for (nb_key, nb_id, scope_key) in stale_nbs {
                let sec_keys: Vec<String> = {
                    let mut stmt = tx.prepare_cached(
                        "SELECT section_key FROM onenote_sections WHERE scope_key = ?1 AND notebook_id = ?2",
                    )?;
                    let rows = stmt.query_map(params![&scope_key, &nb_id], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for sec_key in sec_keys {
                    let page_rowids: Vec<i64> = {
                        let mut stmt = tx.prepare_cached(
                            "SELECT rowid FROM onenote_pages WHERE section_key = ?1",
                        )?;
                        let rows = stmt.query_map(params![&sec_key], |r| r.get(0))?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for rid in page_rowids {
                        del_page.execute(params![rid])?;
                        del_fts.execute(params![rid])?;
                    }
                    del_sec.execute(params![&sec_key])?;
                    del_cur.execute(params![format!("onenote:pages:{sec_key}")])?;
                }
                let direct_rowids: Vec<i64> = {
                    let mut stmt = tx.prepare_cached(
                        "SELECT rowid FROM onenote_pages WHERE scope_key = ?1 AND notebook_id = ?2",
                    )?;
                    let rows = stmt.query_map(params![&scope_key, &nb_id], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for rid in direct_rowids {
                    del_page.execute(params![rid])?;
                    del_fts.execute(params![rid])?;
                }
                del_sg.execute(params![&scope_key, &nb_id])?;
                del_cur.execute(params![format!("onenote:sections:{nb_key}")])?;
                del_nb.execute(params![&nb_key])?;
            }
        }
    }

    tx.commit()?;
    Ok(())
}

/// Atomically upserts section groups & sections and prunes removed sections/groups
/// and orphaned pages/FTS strictly within `complete_scopes`.
pub fn reconcile_onenote_sections_for_scopes(
    conn: &mut Connection,
    section_groups: &[OnenoteSectionGroup],
    sections: &[OnenoteSection],
    complete_scopes: &HashSet<String>,
) -> Result<()> {
    let tx = conn.transaction()?;
    upsert_onenote_section_groups_in_tx(&tx, section_groups)?;
    upsert_onenote_sections_in_tx(&tx, sections, true)?;

    if !complete_scopes.is_empty() {
        let keep_sg_keys: HashSet<String> = section_groups
            .iter()
            .map(normalized_section_group_key)
            .collect();
        let keep_sec_keys: HashSet<String> = sections.iter().map(normalized_section_key).collect();

        let stale_sgs: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT section_group_key, scope_key FROM onenote_section_groups",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, scope)| complete_scopes.contains(scope) && !keep_sg_keys.contains(k))
                .map(|(k, _)| k)
                .collect()
        };
        if !stale_sgs.is_empty() {
            let mut del = tx.prepare_cached(
                "DELETE FROM onenote_section_groups WHERE section_group_key = ?1",
            )?;
            for k in stale_sgs {
                del.execute(params![k])?;
            }
        }

        let stale_secs: Vec<String> = {
            let mut stmt =
                tx.prepare_cached("SELECT section_key, scope_key FROM onenote_sections")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(k, scope)| complete_scopes.contains(scope) && !keep_sec_keys.contains(k))
                .map(|(k, _)| k)
                .collect()
        };
        if !stale_secs.is_empty() {
            let mut del_sec =
                tx.prepare_cached("DELETE FROM onenote_sections WHERE section_key = ?1")?;
            let mut del_cur = tx.prepare_cached("DELETE FROM sync_cursors WHERE scope_key = ?1")?;
            let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
            let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
            for k in stale_secs {
                let page_rowids: Vec<i64> = {
                    let mut stmt = tx
                        .prepare_cached("SELECT rowid FROM onenote_pages WHERE section_key = ?1")?;
                    let rows = stmt.query_map(params![&k], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for rid in page_rowids {
                    del_page.execute(params![rid])?;
                    del_fts.execute(params![rid])?;
                }
                del_sec.execute(params![&k])?;
                del_cur.execute(params![format!("onenote:pages:{k}")])?;
            }
        }
    }

    tx.commit()?;
    Ok(())
}

/// Atomically upserts sections for a single notebook and, when `is_complete` is true,
/// prunes sections belonging to that notebook that are absent from `sections`, along with
/// their cursors, pages, and FTS5 entries.
pub fn reconcile_onenote_notebook_sections(
    conn: &mut Connection,
    notebook_key: &str,
    sections: &[OnenoteSection],
    is_complete: bool,
) -> Result<()> {
    let trimmed = notebook_key.trim();
    if trimmed.is_empty() {
        return upsert_onenote_sections(conn, sections);
    }
    let tx = conn.transaction()?;
    upsert_onenote_sections_in_tx(&tx, sections, is_complete)?;

    if is_complete {
        let keep_sec_keys: HashSet<String> = sections.iter().map(normalized_section_key).collect();
        let stale_secs: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT section_key FROM onenote_sections WHERE (scope_key || '|' || COALESCE(notebook_id, '')) = ?1",
            )?;
            let rows = stmt.query_map(params![trimmed], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|k| !keep_sec_keys.contains(k))
                .collect()
        };
        if !stale_secs.is_empty() {
            let mut del_sec =
                tx.prepare_cached("DELETE FROM onenote_sections WHERE section_key = ?1")?;
            let mut del_cur = tx.prepare_cached("DELETE FROM sync_cursors WHERE scope_key = ?1")?;
            let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
            let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
            for k in stale_secs {
                let page_rowids: Vec<i64> = {
                    let mut stmt = tx
                        .prepare_cached("SELECT rowid FROM onenote_pages WHERE section_key = ?1")?;
                    let rows = stmt.query_map(params![&k], |r| r.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for rid in page_rowids {
                    del_page.execute(params![rid])?;
                    del_fts.execute(params![rid])?;
                }
                del_sec.execute(params![&k])?;
                del_cur.execute(params![format!("onenote:pages:{k}")])?;
            }
        }
    }

    tx.commit()?;
    Ok(())
}

/// Atomically upserts pages for a section and, when `is_complete_section_list` is true,
/// deletes removed/moved pages (and their `onenote_fts` entries) for that section.
pub fn reconcile_onenote_section_pages(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
    is_complete_section_list: bool,
) -> Result<()> {
    let _ = reconcile_onenote_section_pages_returning_invalidated(
        conn,
        section_key,
        pages,
        is_complete_section_list,
    )?;
    Ok(())
}

/// Same as `reconcile_onenote_section_pages`, returning `page_key`s whose previously-hydrated
/// `detail_json` was invalidated by a `last_modified_at` change.
pub fn reconcile_onenote_section_pages_returning_invalidated(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
    is_complete_section_list: bool,
) -> Result<Vec<String>> {
    reconcile_onenote_section_pages_preserving(
        conn,
        section_key,
        pages,
        is_complete_section_list,
        None,
        None,
    )
}

/// Same as `reconcile_onenote_section_pages_returning_invalidated`, optionally preserving
/// `preserve_page_key` from pruning, and the last good body of `preserve_detail_key` from
/// invalidation while a replacement body is still pending.
pub fn reconcile_onenote_section_pages_preserving(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
    is_complete_section_list: bool,
    preserve_page_key: Option<&str>,
    preserve_detail_key: Option<&str>,
) -> Result<Vec<String>> {
    let mut preserve_set = HashSet::new();
    if let Some(pk) = preserve_page_key {
        preserve_set.insert(pk.to_string());
    }
    reconcile_onenote_section_pages_preserving_set(
        conn,
        section_key,
        pages,
        is_complete_section_list,
        &preserve_set,
        preserve_detail_key,
    )
}

pub fn reconcile_onenote_section_pages_preserving_set(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
    is_complete_section_list: bool,
    preserve_page_keys: &HashSet<String>,
    preserve_detail_key: Option<&str>,
) -> Result<Vec<String>> {
    let trimmed = section_key.trim();
    if trimmed.is_empty() {
        let tx = conn.transaction()?;
        let invalidated = upsert_onenote_pages_in_tx(&tx, pages, preserve_detail_key)?;
        tx.commit()?;
        return Ok(invalidated);
    }

    let canonical_section_key = if trimmed.contains('|') {
        trimmed.to_string()
    } else {
        OnenoteScope::Me.make_entity_key(trimmed)
    };

    let tx = conn.transaction()?;
    let invalidated = upsert_onenote_pages_in_tx(&tx, pages, preserve_detail_key)?;

    if is_complete_section_list {
        prune_onenote_section_pages_in_tx(&tx, &canonical_section_key, pages, preserve_page_keys)?;
    }

    tx.commit()?;
    Ok(invalidated)
}

fn prune_onenote_section_pages_in_tx(
    tx: &Transaction<'_>,
    canonical_section_key: &str,
    pages: &[OnenotePageSummary],
    preserve_page_keys: &HashSet<String>,
) -> Result<()> {
    let keep_page_keys: HashSet<String> = pages.iter().map(normalized_page_key).collect();
    let stale_rowids: Vec<i64> = {
        let mut stmt =
            tx.prepare_cached("SELECT rowid, page_key FROM onenote_pages WHERE section_key = ?1")?;
        let rows = stmt.query_map(params![canonical_section_key], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, pk)| !keep_page_keys.contains(pk) && !preserve_page_keys.contains(pk))
            .map(|(rid, _)| rid)
            .collect()
    };
    if !stale_rowids.is_empty() {
        let mut del_page = tx.prepare_cached("DELETE FROM onenote_pages WHERE rowid = ?1")?;
        let mut del_fts = tx.prepare_cached("DELETE FROM onenote_fts WHERE rowid = ?1")?;
        for rid in stale_rowids {
            del_page.execute(params![rid])?;
            del_fts.execute(params![rid])?;
        }
    }
    Ok(())
}

/// Prunes cached pages (and FTS5 entries) still pointing at `section_key` that are absent from `pages`.
pub fn prune_onenote_section_pages(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
) -> Result<()> {
    prune_onenote_section_pages_preserving_set(conn, section_key, pages, &HashSet::new())
}

pub fn prune_onenote_section_pages_preserving_set(
    conn: &mut Connection,
    section_key: &str,
    pages: &[OnenotePageSummary],
    preserve_page_keys: &HashSet<String>,
) -> Result<()> {
    let trimmed = section_key.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let canonical_section_key = if trimmed.contains('|') {
        trimmed.to_string()
    } else {
        OnenoteScope::Me.make_entity_key(trimmed)
    };
    let tx = conn.transaction()?;
    prune_onenote_section_pages_in_tx(&tx, &canonical_section_key, pages, preserve_page_keys)?;
    tx.commit()?;
    Ok(())
}
