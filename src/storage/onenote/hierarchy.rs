use anyhow::Result;
use rusqlite::{params, Connection, Transaction};

use crate::models::{OnenoteNotebook, OnenoteSection, OnenoteSectionGroup};

use super::{
    mappers::{bool_to_i32, map_notebook_row, map_section_group_row, map_section_row},
    normalized_notebook_key, normalized_section_group_key, normalized_section_key,
};

pub(super) fn upsert_onenote_notebooks_in_tx(
    tx: &Transaction<'_>,
    items: &[OnenoteNotebook],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO onenote_notebooks (
            notebook_key, id, scope_json, scope_key, display_name, color,
            is_default, is_shared, user_role, created_at, last_modified_at,
            created_by, web_url
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13
        )
        ON CONFLICT(notebook_key) DO UPDATE SET
            id = excluded.id,
            scope_json = excluded.scope_json,
            scope_key = excluded.scope_key,
            display_name = excluded.display_name,
            color = COALESCE(excluded.color, onenote_notebooks.color),
            is_default = excluded.is_default,
            is_shared = excluded.is_shared,
            user_role = COALESCE(excluded.user_role, onenote_notebooks.user_role),
            created_at = COALESCE(excluded.created_at, onenote_notebooks.created_at),
            last_modified_at = COALESCE(excluded.last_modified_at, onenote_notebooks.last_modified_at),
            created_by = COALESCE(excluded.created_by, onenote_notebooks.created_by),
            web_url = COALESCE(excluded.web_url, onenote_notebooks.web_url)
        ",
    )?;

    for nb in items {
        let scope_key = nb.scope.scope_key();
        let scope_json = serde_json::to_string(&nb.scope)?;
        let notebook_key = normalized_notebook_key(nb);
        stmt.execute(params![
            notebook_key,
            nb.id,
            scope_json,
            scope_key,
            nb.display_name,
            nb.color,
            bool_to_i32(nb.is_default),
            bool_to_i32(nb.is_shared),
            nb.user_role,
            nb.created_at,
            nb.last_modified_at,
            nb.created_by,
            nb.web_url,
        ])?;
    }
    Ok(())
}

pub fn upsert_onenote_notebooks(conn: &mut Connection, items: &[OnenoteNotebook]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_onenote_notebooks_in_tx(&tx, items)?;
    tx.commit()?;
    Ok(())
}

pub fn list_onenote_notebooks(conn: &Connection) -> Result<Vec<OnenoteNotebook>> {
    let mut stmt = conn.prepare_cached(
        "
        SELECT
            notebook_key, id, scope_json, scope_key, display_name, color,
            is_default, is_shared, user_role, created_at, last_modified_at,
            created_by, web_url
        FROM onenote_notebooks
        ORDER BY
            CASE WHEN scope_key = 'me' THEN 0 ELSE 1 END ASC,
            is_default DESC,
            display_name COLLATE NOCASE ASC,
            notebook_key ASC
        ",
    )?;
    let rows = stmt.query_map([], map_notebook_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub(super) fn upsert_onenote_section_groups_in_tx(
    tx: &Transaction<'_>,
    items: &[OnenoteSectionGroup],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO onenote_section_groups (
            section_group_key, id, scope_json, scope_key, notebook_id,
            parent_section_group_id, display_name, created_at, last_modified_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(section_group_key) DO UPDATE SET
            id = excluded.id,
            scope_json = excluded.scope_json,
            scope_key = excluded.scope_key,
            notebook_id = COALESCE(excluded.notebook_id, onenote_section_groups.notebook_id),
            parent_section_group_id = COALESCE(
                excluded.parent_section_group_id,
                onenote_section_groups.parent_section_group_id
            ),
            display_name = excluded.display_name,
            created_at = COALESCE(excluded.created_at, onenote_section_groups.created_at),
            last_modified_at = COALESCE(
                excluded.last_modified_at,
                onenote_section_groups.last_modified_at
            )
        ",
    )?;

    for sg in items {
        let scope_key = sg.scope.scope_key();
        let scope_json = serde_json::to_string(&sg.scope)?;
        let section_group_key = normalized_section_group_key(sg);
        stmt.execute(params![
            section_group_key,
            sg.id,
            scope_json,
            scope_key,
            sg.notebook_id,
            sg.parent_section_group_id,
            sg.display_name,
            sg.created_at,
            sg.last_modified_at,
        ])?;
    }
    Ok(())
}

pub fn upsert_onenote_section_groups(
    conn: &mut Connection,
    items: &[OnenoteSectionGroup],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_onenote_section_groups_in_tx(&tx, items)?;
    tx.commit()?;
    Ok(())
}

pub fn list_onenote_section_groups(conn: &Connection) -> Result<Vec<OnenoteSectionGroup>> {
    let mut stmt = conn.prepare_cached(
        "
        SELECT
            section_group_key, id, scope_json, scope_key, notebook_id,
            parent_section_group_id, display_name, created_at, last_modified_at
        FROM onenote_section_groups
        ORDER BY
            CASE WHEN scope_key = 'me' THEN 0 ELSE 1 END ASC,
            display_name COLLATE NOCASE ASC,
            section_group_key ASC
        ",
    )?;
    let rows = stmt.query_map([], map_section_group_row)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

pub(super) fn upsert_onenote_sections_in_tx(
    tx: &Transaction<'_>,
    items: &[OnenoteSection],
    clear_parent_section_group: bool,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let sql = if clear_parent_section_group {
        "
        INSERT INTO onenote_sections (
            section_key, id, scope_json, scope_key, notebook_id, notebook_name,
            parent_section_group_id, parent_section_group_name, display_name, color,
            is_default, pages_url, created_at, last_modified_at, web_url
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            COALESCE(
                ?6,
                (SELECT display_name FROM onenote_notebooks WHERE notebook_key = ?4 || '|' || COALESCE(?5, ''))
            ),
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15
        )
        ON CONFLICT(section_key) DO UPDATE SET
            id = excluded.id,
            scope_json = excluded.scope_json,
            scope_key = excluded.scope_key,
            notebook_id = COALESCE(excluded.notebook_id, onenote_sections.notebook_id),
            notebook_name = COALESCE(excluded.notebook_name, onenote_sections.notebook_name),
            parent_section_group_id = excluded.parent_section_group_id,
            parent_section_group_name = excluded.parent_section_group_name,
            display_name = excluded.display_name,
            color = COALESCE(excluded.color, onenote_sections.color),
            is_default = excluded.is_default,
            pages_url = COALESCE(excluded.pages_url, onenote_sections.pages_url),
            created_at = COALESCE(excluded.created_at, onenote_sections.created_at),
            last_modified_at = COALESCE(excluded.last_modified_at, onenote_sections.last_modified_at),
            web_url = COALESCE(excluded.web_url, onenote_sections.web_url)
        "
    } else {
        "
        INSERT INTO onenote_sections (
            section_key, id, scope_json, scope_key, notebook_id, notebook_name,
            parent_section_group_id, parent_section_group_name, display_name, color,
            is_default, pages_url, created_at, last_modified_at, web_url
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            COALESCE(
                ?6,
                (SELECT display_name FROM onenote_notebooks WHERE notebook_key = ?4 || '|' || COALESCE(?5, ''))
            ),
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15
        )
        ON CONFLICT(section_key) DO UPDATE SET
            id = excluded.id,
            scope_json = excluded.scope_json,
            scope_key = excluded.scope_key,
            notebook_id = COALESCE(excluded.notebook_id, onenote_sections.notebook_id),
            notebook_name = COALESCE(excluded.notebook_name, onenote_sections.notebook_name),
            parent_section_group_id = COALESCE(
                excluded.parent_section_group_id,
                onenote_sections.parent_section_group_id
            ),
            parent_section_group_name = COALESCE(
                excluded.parent_section_group_name,
                onenote_sections.parent_section_group_name
            ),
            display_name = excluded.display_name,
            color = COALESCE(excluded.color, onenote_sections.color),
            is_default = excluded.is_default,
            pages_url = COALESCE(excluded.pages_url, onenote_sections.pages_url),
            created_at = COALESCE(excluded.created_at, onenote_sections.created_at),
            last_modified_at = COALESCE(excluded.last_modified_at, onenote_sections.last_modified_at),
            web_url = COALESCE(excluded.web_url, onenote_sections.web_url)
        "
    };
    let mut stmt = tx.prepare_cached(sql)?;

    for sec in items {
        let scope_key = sec.scope.scope_key();
        let scope_json = serde_json::to_string(&sec.scope)?;
        let section_key = normalized_section_key(sec);
        stmt.execute(params![
            section_key,
            sec.id,
            scope_json,
            scope_key,
            sec.notebook_id,
            sec.notebook_name,
            sec.parent_section_group_id,
            sec.parent_section_group_name,
            sec.display_name,
            sec.color,
            bool_to_i32(sec.is_default),
            sec.pages_url,
            sec.created_at,
            sec.last_modified_at,
            sec.web_url,
        ])?;
    }
    Ok(())
}

pub fn upsert_onenote_sections(conn: &mut Connection, items: &[OnenoteSection]) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    upsert_onenote_sections_in_tx(&tx, items, false)?;
    tx.commit()?;
    Ok(())
}

pub fn list_onenote_sections(
    conn: &Connection,
    notebook_key_filter: Option<&str>,
) -> Result<Vec<OnenoteSection>> {
    let filter = notebook_key_filter.map(str::trim).filter(|s| !s.is_empty());

    if let Some(nb_filter) = filter {
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                section_key, id, scope_json, scope_key, notebook_id, notebook_name,
                parent_section_group_id, parent_section_group_name, display_name, color,
                is_default, pages_url, created_at, last_modified_at, web_url
            FROM onenote_sections
            WHERE (scope_key || '|' || COALESCE(notebook_id, '')) = ?1
               OR notebook_id = ?1
               OR LOWER(COALESCE(notebook_name, '')) = LOWER(?1)
            ORDER BY
                CASE WHEN scope_key = 'me' THEN 0 ELSE 1 END ASC,
                is_default DESC,
                display_name COLLATE NOCASE ASC,
                section_key ASC
            ",
        )?;
        let rows = stmt.query_map(params![nb_filter], map_section_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    } else {
        let mut stmt = conn.prepare_cached(
            "
            SELECT
                section_key, id, scope_json, scope_key, notebook_id, notebook_name,
                parent_section_group_id, parent_section_group_name, display_name, color,
                is_default, pages_url, created_at, last_modified_at, web_url
            FROM onenote_sections
            ORDER BY
                CASE WHEN scope_key = 'me' THEN 0 ELSE 1 END ASC,
                is_default DESC,
                display_name COLLATE NOCASE ASC,
                section_key ASC
            ",
        )?;
        let rows = stmt.query_map([], map_section_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}
