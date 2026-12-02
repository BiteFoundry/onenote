//! Local SQLite WAL persistence + 4-reader pool + FTS5 (`trigram` + `LIKE` hybrid) OneNote repository.

pub mod db;
pub mod onenote;

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use anyhow::Result;
use bitefoundry_sqlite::{
    is_corruption_error, quarantine_corrupt_db, ReadConnGuard, SqlitePool, SqlitePoolConfig,
};
use rusqlite::{params, OptionalExtension};

use crate::models::{
    OnenoteNotebook, OnenotePageDetail, OnenotePageSummary, OnenoteSearchHit, OnenoteSection,
    OnenoteSectionGroup, SyncCursor,
};

pub use bitefoundry_sqlite::escape_like;

#[derive(Debug, Default)]
struct MutationEpochs {
    hierarchy_epoch: u64,
    created_notebook_epochs: HashMap<String, u64>,
    created_section_epochs: HashMap<String, u64>,
    created_page_epochs: HashMap<String, u64>,
    page_epochs: HashMap<String, u64>,
    deleted_page_epochs: HashMap<String, u64>,
}

/// Shared monotonic mutation epoch tracker across cloned `Storage` handles.
/// Prevents in-flight sync fetches started before a local create/edit/toggle/delete
/// from pruning newly created items, resurrecting deleted pages, or reverting edits.
#[derive(Debug, Default)]
struct MutationTracker {
    next_epoch: AtomicU64,
    inner: Mutex<MutationEpochs>,
}

impl MutationTracker {
    fn current_epoch(&self) -> u64 {
        self.next_epoch.load(Ordering::Acquire)
    }

    fn bump_epoch(&self) -> u64 {
        self.next_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }
}

#[derive(Clone)]
pub struct Storage {
    pool: SqlitePool,
    trigram_enabled: bool,
    mutation_tracker: Arc<MutationTracker>,
}

impl Storage {
    pub fn open(path: &Path) -> Result<Self> {
        match Self::open_once(path) {
            Err(err) if path.exists() && is_corruption_error(&err) => {
                let backup = quarantine_corrupt_db(path).map_err(|_| err)?;
                eprintln!(
                    "Quarantined corrupt OneNote database at {}",
                    backup.display()
                );
                Self::open_once(path)
            }
            result => result,
        }
    }

    fn open_once(path: &Path) -> Result<Self> {
        let pool = SqlitePool::open(path)?;
        let trigram_enabled = {
            let conn = pool.write_conn();
            db::init_schema(&conn, false)?
        };
        Ok(Self {
            pool,
            trigram_enabled,
            mutation_tracker: Arc::new(MutationTracker::default()),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let pool = SqlitePool::open_in_memory()?;
        let trigram_enabled = {
            let conn = pool.write_conn();
            db::init_connection(&conn, true)?
        };
        Ok(Self {
            pool,
            trigram_enabled,
            mutation_tracker: Arc::new(MutationTracker::default()),
        })
    }

    /// Opens an existing database with a single read-only connection without creating an empty DB file.
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let cfg = SqlitePoolConfig {
            reader_pool_size: 0,
            cache_size_kib: -4000,
            ..SqlitePoolConfig::default()
        };
        let pool = SqlitePool::open_readonly_with_config(path, cfg)?;
        let trigram_enabled: bool = {
            let conn = pool.write_conn();
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'onenote_fts'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .is_some_and(|s| s.to_ascii_lowercase().contains("trigram"))
        };
        Ok(Self {
            pool,
            trigram_enabled,
            mutation_tracker: Arc::new(MutationTracker::default()),
        })
    }

    pub fn current_mutation_epoch(&self) -> u64 {
        self.mutation_tracker.current_epoch()
    }

    pub fn record_notebook_created(&self, notebook_key: &str) -> u64 {
        let epoch = self.mutation_tracker.bump_epoch();
        if let Ok(mut guard) = self.mutation_tracker.inner.lock() {
            guard.hierarchy_epoch = epoch;
            guard
                .created_notebook_epochs
                .insert(notebook_key.to_string(), epoch);
        }
        epoch
    }

    pub fn record_section_created(&self, section_key: &str) -> u64 {
        let epoch = self.mutation_tracker.bump_epoch();
        if let Ok(mut guard) = self.mutation_tracker.inner.lock() {
            guard.hierarchy_epoch = epoch;
            guard
                .created_section_epochs
                .insert(section_key.to_string(), epoch);
        }
        epoch
    }

    pub fn record_page_created(&self, page_key: &str) -> u64 {
        let epoch = self.mutation_tracker.bump_epoch();
        if let Ok(mut guard) = self.mutation_tracker.inner.lock() {
            guard
                .created_page_epochs
                .insert(page_key.to_string(), epoch);
            guard.page_epochs.insert(page_key.to_string(), epoch);
            guard.deleted_page_epochs.remove(page_key);
        }
        epoch
    }

    pub fn record_page_mutated(&self, page_key: &str) -> u64 {
        let epoch = self.mutation_tracker.bump_epoch();
        if let Ok(mut guard) = self.mutation_tracker.inner.lock() {
            guard.page_epochs.insert(page_key.to_string(), epoch);
            guard.deleted_page_epochs.remove(page_key);
        }
        epoch
    }

    pub fn record_page_deleted(&self, page_key: &str) -> u64 {
        let epoch = self.mutation_tracker.bump_epoch();
        if let Ok(mut guard) = self.mutation_tracker.inner.lock() {
            guard.page_epochs.insert(page_key.to_string(), epoch);
            guard
                .deleted_page_epochs
                .insert(page_key.to_string(), epoch);
            guard.created_page_epochs.remove(page_key);
        }
        epoch
    }

    pub fn hierarchy_mutated_since(&self, epoch: u64) -> bool {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| g.hierarchy_epoch > epoch)
            .unwrap_or(false)
    }

    pub fn notebooks_created_since(&self, epoch: u64) -> HashSet<String> {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| {
                g.created_notebook_epochs
                    .iter()
                    .filter(|&(_, &e)| e > epoch)
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn sections_created_since(&self, epoch: u64) -> HashSet<String> {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| {
                g.created_section_epochs
                    .iter()
                    .filter(|&(_, &e)| e > epoch)
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn page_mutated_since(&self, page_key: &str, epoch: u64) -> bool {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| g.page_epochs.get(page_key).is_some_and(|&e| e > epoch))
            .unwrap_or(false)
    }

    pub fn page_created_since(&self, page_key: &str, epoch: u64) -> bool {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| {
                g.created_page_epochs
                    .get(page_key)
                    .is_some_and(|&e| e > epoch)
            })
            .unwrap_or(false)
    }

    pub fn page_deleted_since(&self, page_key: &str, epoch: u64) -> bool {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| {
                g.deleted_page_epochs
                    .get(page_key)
                    .is_some_and(|&e| e > epoch)
            })
            .unwrap_or(false)
    }

    pub fn pages_protected_since(&self, epoch: u64) -> HashSet<String> {
        self.mutation_tracker
            .inner
            .lock()
            .map(|g| {
                g.page_epochs
                    .iter()
                    .filter(|&(k, &e)| {
                        e > epoch && !g.deleted_page_epochs.get(k).is_some_and(|&de| de >= e)
                    })
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn path(&self) -> &Path {
        self.pool.path()
    }

    pub fn conn(&self) -> &Arc<Mutex<rusqlite::Connection>> {
        self.pool.writer()
    }

    pub fn trigram_enabled(&self) -> bool {
        self.trigram_enabled
    }

    /// Runs a blocking SQLite operation on Tokio's blocking thread pool so async worker threads
    /// never stall on SQLite I/O or mutex waits.
    pub async fn blocking<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Storage) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let storage = self.clone();
        tokio::task::spawn_blocking(move || f(&storage))
            .await
            .map_err(|err| anyhow::anyhow!("SQLite worker task failed: {err}"))?
    }

    /// Releases unused SQLite page-cache memory back to the OS (`PRAGMA shrink_memory`) and runs `PRAGMA optimize`.
    pub fn shrink_memory(&self) {
        let _ = self.pool.shrink_memory();
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>> {
        self.pool.writer().lock().map_err(|_| {
            anyhow::anyhow!("Failed to acquire SQLite connection lock (poisoned mutex)")
        })
    }

    fn read_conn(&self) -> Result<ReadConnGuard<'_>> {
        self.pool.read_conn()
    }

    // --- OneNote Notebooks, Section Groups, Sections, Pages & Search ---

    pub fn upsert_onenote_notebooks(&self, items: &[OnenoteNotebook]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::upsert_onenote_notebooks(&mut conn, items)
    }

    pub fn list_onenote_notebooks(&self) -> Result<Vec<OnenoteNotebook>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_notebooks(&conn)
    }

    pub fn upsert_onenote_section_groups(&self, items: &[OnenoteSectionGroup]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::upsert_onenote_section_groups(&mut conn, items)
    }

    pub fn list_onenote_section_groups(&self) -> Result<Vec<OnenoteSectionGroup>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_section_groups(&conn)
    }

    pub fn upsert_onenote_sections(&self, items: &[OnenoteSection]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::upsert_onenote_sections(&mut conn, items)
    }

    pub fn list_onenote_sections(
        &self,
        notebook_key_or_id: Option<&str>,
    ) -> Result<Vec<OnenoteSection>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_sections(&conn, notebook_key_or_id)
    }

    pub fn upsert_onenote_pages(&self, items: &[OnenotePageSummary]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::upsert_onenote_pages(&mut conn, items)
    }

    /// See [`onenote::preserve_cached_page_hierarchy`].
    pub fn preserve_cached_page_hierarchy(
        &self,
        section_key: &str,
        pages: &mut [OnenotePageSummary],
    ) -> Result<()> {
        let conn = self.read_conn()?;
        onenote::preserve_cached_page_hierarchy(&conn, section_key, pages)
    }

    pub fn reconcile_onenote_hierarchy(
        &self,
        notebooks: &[OnenoteNotebook],
        section_groups: &[OnenoteSectionGroup],
        sections: &[OnenoteSection],
        synced_all_scopes: bool,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_hierarchy(
            &mut conn,
            notebooks,
            section_groups,
            sections,
            synced_all_scopes,
        )
    }

    pub fn reconcile_onenote_hierarchy_for_scopes(
        &self,
        notebooks: &[OnenoteNotebook],
        section_groups: &[OnenoteSectionGroup],
        sections: &[OnenoteSection],
        complete_scopes: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_hierarchy_for_scopes(
            &mut conn,
            notebooks,
            section_groups,
            sections,
            complete_scopes,
        )
    }

    pub fn reconcile_onenote_notebooks_for_scopes(
        &self,
        notebooks: &[OnenoteNotebook],
        complete_scopes: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_notebooks_for_scopes(&mut conn, notebooks, complete_scopes)
    }

    pub fn reconcile_onenote_sections_for_scopes(
        &self,
        section_groups: &[OnenoteSectionGroup],
        sections: &[OnenoteSection],
        complete_scopes: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_sections_for_scopes(
            &mut conn,
            section_groups,
            sections,
            complete_scopes,
        )
    }

    pub fn reconcile_onenote_notebook_sections(
        &self,
        notebook_key: &str,
        sections: &[OnenoteSection],
        is_complete: bool,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_notebook_sections(&mut conn, notebook_key, sections, is_complete)
    }

    pub fn reconcile_onenote_section_pages(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
        is_complete_section_list: bool,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_section_pages(
            &mut conn,
            section_key,
            pages,
            is_complete_section_list,
        )
    }

    pub fn reconcile_onenote_section_pages_returning_invalidated(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
        is_complete_section_list: bool,
    ) -> Result<Vec<String>> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_section_pages_returning_invalidated(
            &mut conn,
            section_key,
            pages,
            is_complete_section_list,
        )
    }

    pub fn reconcile_onenote_section_pages_preserving(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
        is_complete_section_list: bool,
        preserve_page_key: Option<&str>,
        preserve_detail_key: Option<&str>,
    ) -> Result<Vec<String>> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_section_pages_preserving(
            &mut conn,
            section_key,
            pages,
            is_complete_section_list,
            preserve_page_key,
            preserve_detail_key,
        )
    }

    pub fn reconcile_onenote_section_pages_preserving_set(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
        is_complete_section_list: bool,
        preserve_page_keys: &HashSet<String>,
        preserve_detail_key: Option<&str>,
    ) -> Result<Vec<String>> {
        let mut conn = self.lock_conn()?;
        onenote::reconcile_onenote_section_pages_preserving_set(
            &mut conn,
            section_key,
            pages,
            is_complete_section_list,
            preserve_page_keys,
            preserve_detail_key,
        )
    }

    pub fn prune_onenote_section_pages(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::prune_onenote_section_pages(&mut conn, section_key, pages)
    }

    pub fn prune_onenote_section_pages_preserving_set(
        &self,
        section_key: &str,
        pages: &[OnenotePageSummary],
        preserve_page_keys: &HashSet<String>,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::prune_onenote_section_pages_preserving_set(
            &mut conn,
            section_key,
            pages,
            preserve_page_keys,
        )
    }

    pub fn list_onenote_page_keys(&self, section_key: &str) -> Result<Vec<String>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_page_keys(&conn, section_key)
    }

    pub fn list_onenote_pages(&self, section_key: &str) -> Result<Vec<OnenotePageSummary>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_pages(&conn, section_key)
    }

    pub fn upsert_onenote_page_detail(&self, detail: &OnenotePageDetail) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::upsert_onenote_page_detail(&mut conn, detail)
    }

    pub fn get_onenote_page_detail(
        &self,
        page_key_or_id: &str,
    ) -> Result<Option<OnenotePageDetail>> {
        let conn = self.read_conn()?;
        onenote::get_onenote_page_detail(&conn, page_key_or_id)
    }

    pub fn get_onenote_page_summary(
        &self,
        page_key_or_id: &str,
    ) -> Result<Option<OnenotePageSummary>> {
        let conn = self.read_conn()?;
        onenote::get_onenote_page_summary(&conn, page_key_or_id)
    }

    pub fn delete_onenote_page(&self, page_key_or_id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        onenote::delete_onenote_page(&mut conn, page_key_or_id)
    }

    pub fn count_onenote_pages(&self) -> Result<(u64, u64)> {
        let conn = self.read_conn()?;
        onenote::count_onenote_pages(&conn)
    }

    pub fn search_onenote_pages(
        &self,
        query: &str,
        section_key_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OnenoteSearchHit>> {
        let conn = self.read_conn()?;
        onenote::search_onenote_pages(
            &conn,
            query,
            section_key_filter,
            limit,
            self.trigram_enabled,
        )
    }

    pub fn search_onenote_pages_in_sections(
        &self,
        query: &str,
        section_keys: &[String],
        limit: usize,
    ) -> Result<Vec<OnenoteSearchHit>> {
        let conn = self.read_conn()?;
        onenote::search_onenote_pages_in_sections(
            &conn,
            query,
            section_keys,
            limit,
            self.trigram_enabled,
        )
    }

    /// Cached pages that can match a page ID/title lookup for `query`.
    pub fn list_onenote_page_lookup_candidates(
        &self,
        query: &str,
    ) -> Result<Vec<OnenotePageSummary>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_page_lookup_candidates(&conn, query)
    }

    pub fn list_onenote_page_section_refs(&self) -> Result<Vec<(String, String, Option<String>)>> {
        let conn = self.read_conn()?;
        onenote::list_onenote_page_section_refs(&conn)
    }

    // --- Sync Cursors ---

    pub fn get_sync_cursor(&self, scope_key: &str) -> Result<Option<SyncCursor>> {
        let conn = self.read_conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT scope_key, delta_link, history_next_link, last_synced_at
             FROM sync_cursors WHERE scope_key = ?1",
        )?;
        stmt.query_row([scope_key], |row| {
            Ok(SyncCursor {
                scope_key: row.get(0)?,
                delta_link: row.get(1)?,
                history_next_link: row.get(2)?,
                last_synced_at: row.get(3)?,
            })
        })
        .optional()
        .map_err(Into::into)
    }

    pub fn upsert_sync_cursor(&self, cursor: &SyncCursor) -> Result<()> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO sync_cursors (scope_key, delta_link, history_next_link, last_synced_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(scope_key) DO UPDATE SET
                 delta_link = excluded.delta_link,
                 history_next_link = excluded.history_next_link,
                 last_synced_at = excluded.last_synced_at",
        )?;
        stmt.execute(params![
            cursor.scope_key,
            cursor.delta_link,
            cursor.history_next_link,
            cursor.last_synced_at,
        ])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{OnenoteBlock, OnenoteBlockKind, OnenoteScope, RichSpan};

    #[test]
    fn open_quarantines_corrupt_db_and_initializes_a_new_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache.db");
        let corrupt = [0; 4096];
        std::fs::write(&db, corrupt).unwrap();

        let storage = Storage::open(&db).unwrap();
        assert!(storage.list_onenote_notebooks().unwrap().is_empty());
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("cache.db.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), corrupt);
    }

    #[test]
    fn open_leaves_directory_in_place_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache.db");
        std::fs::create_dir(&db).unwrap();

        assert!(Storage::open(&db).is_err());
        assert!(db.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn test_file_backed_reader_pool_concurrent_with_writer() {
        let dir = tempfile::tempdir().unwrap();
        let db_file = dir.path().join("onenote-concurrent.db");
        let storage = Storage::open(&db_file).unwrap();

        let nb = OnenoteNotebook {
            notebook_key: "me|nb-1".to_string(),
            id: "nb-1".to_string(),
            scope: OnenoteScope::Me,
            display_name: "Engineering".to_string(),
            color: Some("#7719AA".to_string()),
            is_default: true,
            is_shared: false,
            user_role: Some("Owner".to_string()),
            created_at: None,
            last_modified_at: None,
            created_by: None,
            web_url: None,
        };
        storage.upsert_onenote_notebooks(&[nb]).unwrap();

        let sec = OnenoteSection {
            section_key: "me|sec-1".to_string(),
            id: "sec-1".to_string(),
            scope: OnenoteScope::Me,
            notebook_id: Some("nb-1".to_string()),
            notebook_name: Some("Engineering".to_string()),
            parent_section_group_id: None,
            parent_section_group_name: None,
            display_name: "Architecture".to_string(),
            color: Some("#0078D4".to_string()),
            is_default: true,
            pages_url: None,
            created_at: None,
            last_modified_at: None,
            web_url: None,
        };
        storage.upsert_onenote_sections(&[sec]).unwrap();

        let summary = OnenotePageSummary {
            page_key: "me|p-1".to_string(),
            id: "p-1".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-1".to_string(),
            section_name: Some("Architecture".to_string()),
            notebook_id: Some("nb-1".to_string()),
            notebook_name: Some("Engineering".to_string()),
            title: "WAL Concurrency Spec".to_string(),
            level: 0,
            order: 0,
            created_at: Some("2026-11-18T10:00:00Z".to_string()),
            last_modified_at: Some("2026-11-18T12:00:00Z".to_string()),
            content_url: None,
            web_url: None,
            preview_text: Some("Concurrent WAL reader verification".to_string()),
            has_todo: false,
        };
        let detail = OnenotePageDetail {
            summary,
            raw_xhtml: "<html><body><p>Concurrent WAL reader verification</p></body></html>"
                .to_string(),
            body_markdown: "Concurrent WAL reader verification".to_string(),
            body_plain: "Concurrent WAL reader verification".to_string(),
            blocks: vec![OnenoteBlock {
                element_id: Some("p:1".to_string()),
                tag: None,
                raw_html: None,
                kind: OnenoteBlockKind::Paragraph {
                    spans: vec![RichSpan::plain("Concurrent WAL reader verification")],
                },
            }],
            resources: Vec::new(),
            primary_div_id: None,
            synced_at: Some("2026-11-18T12:00:00Z".to_string()),
        };
        storage.upsert_onenote_page_detail(&detail).unwrap();

        {
            let _writer_guard = storage.conn().lock().unwrap();
            std::thread::scope(|s| {
                for _ in 0..6 {
                    s.spawn(|| {
                        let notebooks = storage.list_onenote_notebooks().unwrap();
                        assert_eq!(notebooks.len(), 1);
                        let pages = storage.list_onenote_pages("me|sec-1").unwrap();
                        assert_eq!(pages.len(), 1);
                        let hits = storage
                            .search_onenote_pages("verification", None, 10)
                            .unwrap();
                        assert_eq!(hits.len(), 1);
                        assert_eq!(hits[0].page_id, "p-1");
                    });
                }
            });
        }

        let pooled_count = storage.pool.idle_reader_count();
        assert!((1..=bitefoundry_sqlite::DEFAULT_READER_POOL_SIZE).contains(&pooled_count));

        let ro = Storage::open_readonly(&db_file).unwrap();
        assert_eq!(
            ro.get_onenote_page_detail("me|p-1")
                .unwrap()
                .unwrap()
                .summary
                .title,
            "WAL Concurrency Spec"
        );
        storage.shrink_memory();

        let cursor = SyncCursor {
            scope_key: "onenote:hierarchy".to_string(),
            delta_link: None,
            history_next_link: None,
            last_synced_at: "2026-11-18T12:00:00Z".to_string(),
        };
        storage.upsert_sync_cursor(&cursor).unwrap();
        assert_eq!(
            storage.get_sync_cursor("onenote:hierarchy").unwrap(),
            Some(cursor)
        );
    }
}
