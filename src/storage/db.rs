//! Standalone OneNote SQLite schema initialization, WAL pragmas, and FTS5 setup
//! backed by [`bitefoundry_sqlite`].

use anyhow::{Context, Result};
use bitefoundry_sqlite::{
    apply_reader_pragmas, apply_writer_pragmas, ensure_fts5_table, set_user_version, table_exists,
    user_version, FtsTokenizer, SqlitePoolConfig,
};
use rusqlite::Connection;

const SCHEMA_USER_VERSION_UNICODE61: i64 = 72;
const SCHEMA_USER_VERSION_TRIGRAM: i64 = 73;

const ONENOTE_FTS_COLUMNS: &[&str] = &[
    "page_key UNINDEXED",
    "section_key UNINDEXED",
    "title",
    "notebook_name",
    "section_name",
    "body_plain",
];

/// Initializes SQLite PRAGMAs, OneNote tables, indexes, and FTS5 virtual table.
/// Returns `true` if `onenote_fts` uses the `trigram` tokenizer, `false` if using `unicode61`.
pub fn init_connection(conn: &Connection, is_memory: bool) -> Result<bool> {
    let cfg = SqlitePoolConfig::default();
    if is_memory {
        conn.set_prepared_statement_cache_capacity(cfg.stmt_cache_capacity);
        conn.execute_batch(
            "
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -8000;
            ",
        )
        .context("Failed to configure SQLite PRAGMAs")?;
    } else {
        apply_writer_pragmas(conn, &cfg).context("Failed to configure SQLite PRAGMAs")?;
    }

    init_schema(conn, is_memory)
}

pub(super) fn init_schema(conn: &Connection, is_memory: bool) -> Result<bool> {
    let mut prev_user_version: i64 = 0;
    if !is_memory {
        prev_user_version = user_version(conn).unwrap_or(0);
        if prev_user_version == SCHEMA_USER_VERSION_TRIGRAM
            || prev_user_version == SCHEMA_USER_VERSION_UNICODE61
        {
            let intact = table_exists(conn, "onenote_fts").unwrap_or(false)
                && table_exists(conn, "onenote_pages").unwrap_or(false)
                && table_exists(conn, "onenote_notebooks").unwrap_or(false)
                && conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_onenote_pages_section_order')",
                        [],
                        |row| row.get::<_, bool>(0),
                    )
                    .unwrap_or(false);
            if intact {
                return Ok(prev_user_version == SCHEMA_USER_VERSION_TRIGRAM);
            }
        }
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS onenote_notebooks (
            notebook_key TEXT PRIMARY KEY,
            id TEXT NOT NULL,
            scope_json TEXT NOT NULL,
            scope_key TEXT NOT NULL,
            display_name TEXT NOT NULL,
            color TEXT,
            is_default INTEGER NOT NULL DEFAULT 0,
            is_shared INTEGER NOT NULL DEFAULT 0,
            user_role TEXT,
            created_at TEXT,
            last_modified_at TEXT,
            created_by TEXT,
            web_url TEXT
        );

        CREATE TABLE IF NOT EXISTS onenote_section_groups (
            section_group_key TEXT PRIMARY KEY,
            id TEXT NOT NULL,
            scope_json TEXT NOT NULL,
            scope_key TEXT NOT NULL,
            notebook_id TEXT,
            parent_section_group_id TEXT,
            display_name TEXT NOT NULL,
            created_at TEXT,
            last_modified_at TEXT
        );

        CREATE TABLE IF NOT EXISTS onenote_sections (
            section_key TEXT PRIMARY KEY,
            id TEXT NOT NULL,
            scope_json TEXT NOT NULL,
            scope_key TEXT NOT NULL,
            notebook_id TEXT,
            notebook_name TEXT,
            parent_section_group_id TEXT,
            parent_section_group_name TEXT,
            display_name TEXT NOT NULL,
            color TEXT,
            is_default INTEGER NOT NULL DEFAULT 0,
            pages_url TEXT,
            created_at TEXT,
            last_modified_at TEXT,
            web_url TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_onenote_sections_scope_notebook
            ON onenote_sections(scope_key, notebook_id);

        CREATE TABLE IF NOT EXISTS onenote_pages (
            page_key TEXT PRIMARY KEY,
            id TEXT NOT NULL,
            scope_json TEXT NOT NULL,
            scope_key TEXT NOT NULL,
            section_key TEXT NOT NULL,
            section_id TEXT NOT NULL,
            section_name TEXT,
            notebook_id TEXT,
            notebook_name TEXT,
            title TEXT NOT NULL,
            level INTEGER NOT NULL DEFAULT 0,
            page_order INTEGER NOT NULL DEFAULT 0,
            created_at TEXT,
            last_modified_at TEXT,
            content_url TEXT,
            web_url TEXT,
            preview_text TEXT,
            has_todo INTEGER NOT NULL DEFAULT 0,
            detail_json TEXT,
            body_plain TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_onenote_pages_section_order
            ON onenote_pages(section_key, page_order ASC, last_modified_at DESC);

        CREATE INDEX IF NOT EXISTS idx_onenote_pages_id
            ON onenote_pages(id);

        CREATE TABLE IF NOT EXISTS sync_cursors (
            scope_key TEXT PRIMARY KEY,
            delta_link TEXT,
            history_next_link TEXT,
            last_synced_at TEXT NOT NULL
        );
        ",
    )
    .context("Failed to create OneNote SQLite schema")?;

    let tokenizer = ensure_fts5_table(conn, "onenote_fts", ONENOTE_FTS_COLUMNS, None, None)
        .context("Failed to create OneNote FTS5 virtual table")?;
    let onenote_trigram = tokenizer == FtsTokenizer::Trigram;

    if !is_memory {
        // Safely migrate pre-v72 databases so `onenote_fts.rowid` matches `onenote_pages.rowid`
        // for O(log N) rowid-indexed FTS5 deletes and primary-key joins.
        let needs_fts_rowid_migration = prev_user_version < SCHEMA_USER_VERSION_UNICODE61
            && (conn
                .query_row("SELECT EXISTS(SELECT 1 FROM onenote_pages)", [], |r| {
                    r.get::<_, bool>(0)
                })
                .unwrap_or(false)
                || conn
                    .query_row("SELECT EXISTS(SELECT 1 FROM onenote_fts)", [], |r| {
                        r.get::<_, bool>(0)
                    })
                    .unwrap_or(false));
        if needs_fts_rowid_migration {
            conn.execute_batch(
                "
                BEGIN IMMEDIATE;
                DELETE FROM onenote_fts;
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
                FROM onenote_pages;
                COMMIT;
                ",
            )
            .context("Failed to migrate onenote_fts to rowid-indexed mapping")?;
        }

        let version = if onenote_trigram {
            SCHEMA_USER_VERSION_TRIGRAM
        } else {
            SCHEMA_USER_VERSION_UNICODE61
        };
        set_user_version(conn, version).context("Failed to set SQLite user_version")?;
    }

    Ok(onenote_trigram)
}

/// Configures a read-only WAL reader connection for concurrent UI reads.
pub fn init_reader_connection(conn: &Connection) -> Result<()> {
    let reader_cfg = SqlitePoolConfig {
        cache_size_kib: -4000,
        ..SqlitePoolConfig::default()
    };
    apply_reader_pragmas(conn, &reader_cfg).context("Failed to configure SQLite reader PRAGMAs")
}

/// Releases unused SQLite page-cache memory back to the OS (`PRAGMA shrink_memory`).
pub fn shrink_connection_memory(conn: &Connection) {
    let _ = conn.execute_batch("PRAGMA shrink_memory;");
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn schema_initialization_preserves_rollback_journal_mode() {
        let dir = tempdir().unwrap();
        let conn = Connection::open(dir.path().join("cache.db")).unwrap();
        conn.execute_batch("PRAGMA journal_mode = DELETE").unwrap();

        init_schema(&conn, false).unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "delete");
        assert!(table_exists(&conn, "onenote_pages").unwrap());
    }

    #[test]
    fn test_pure_onenote_schema_and_user_version_fast_path() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("onenote_fastpath.db");

        let first_trigram = {
            let conn = Connection::open(&db_path).unwrap();
            let trigram = init_connection(&conn, false).unwrap();
            let ver = user_version(&conn).unwrap();
            assert_eq!(
                ver,
                if trigram {
                    SCHEMA_USER_VERSION_TRIGRAM
                } else {
                    SCHEMA_USER_VERSION_UNICODE61
                }
            );
            for required in [
                "onenote_notebooks",
                "onenote_section_groups",
                "onenote_sections",
                "onenote_pages",
                "onenote_fts",
                "sync_cursors",
            ] {
                assert!(
                    table_exists(&conn, required).unwrap(),
                    "{required} should exist"
                );
            }
            trigram
        };

        let conn2 = Connection::open(&db_path).unwrap();
        assert_eq!(init_connection(&conn2, false).unwrap(), first_trigram);

        let reader = Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        init_reader_connection(&reader).unwrap();
        let reader_cache: i32 = reader
            .query_row("PRAGMA cache_size;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(reader_cache, -4000);
    }

    #[test]
    fn test_fts5_rowid_migration_realigns_legacy_v71_db() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_v71.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            let _ = init_connection(&conn, false).unwrap();
            conn.execute(
                "INSERT INTO onenote_pages (
                    rowid, page_key, id, scope_json, scope_key, section_key, section_id,
                    title, body_plain
                ) VALUES (42, 'me|p1', 'p1', '\"Me\"', 'me', 'me|s1', 's1', 'Alpha Note', 'Migration target')",
                [],
            )
            .unwrap();
            // Simulate legacy v71 DB where onenote_fts.rowid != onenote_pages.rowid
            conn.execute(
                "INSERT INTO onenote_fts (
                    rowid, page_key, section_key, title, notebook_name, section_name, body_plain
                ) VALUES (1, 'me|p1', 'me|s1', 'Alpha Note', '', '', 'Migration target')",
                [],
            )
            .unwrap();
            set_user_version(&conn, 71).unwrap();
        }

        let conn2 = Connection::open(&db_path).unwrap();
        let trigram = init_connection(&conn2, false).unwrap();
        let ver = user_version(&conn2).unwrap();
        assert_eq!(
            ver,
            if trigram {
                SCHEMA_USER_VERSION_TRIGRAM
            } else {
                SCHEMA_USER_VERSION_UNICODE61
            }
        );
        let fts_rowid: i64 = conn2
            .query_row(
                "SELECT rowid FROM onenote_fts WHERE page_key = 'me|p1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_rowid, 42);
    }
}
