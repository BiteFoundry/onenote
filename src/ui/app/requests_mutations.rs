//! Background OneNote mutation tasks (create/append/edit/todo/delete/download/update).

use crate::{
    config::NoteDraftEntry,
    graph::{
        copy::{CopyPageOutcome, CopyPageStatus, DEFAULT_COPY_WAIT_SECONDS},
        GraphClient,
    },
    models::{split_onenote_entity_key, InlineImageUpload, OnenoteScope, OutgoingOnenotePage},
    parser,
    storage::Storage,
};

use super::state::{AppState, UiMsg, UiState};

/// Outcome of a verified copy-or-move page background operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyOrMoveOutcome {
    Succeeded {
        new_page_key: String,
        source_deleted: bool,
    },
    Failed(String),
}

/// STRICT DATA-SAFETY INVARIANT:
/// Source page deletion is authorized ONLY when moving (`!copy_only`) AND Graph confirmed
/// `outcome.ok`, `CopyPageStatus::Completed`, and a concrete `new_page_key`.
pub fn should_delete_source_after_copy(copy_only: bool, outcome: &CopyPageOutcome) -> bool {
    !copy_only
        && outcome.ok
        && matches!(outcome.status, CopyPageStatus::Completed)
        && outcome.new_page_key.is_some()
}

/// Copies a page into `dest_section_key` via Graph `copyToSection`, verifies completion,
/// refreshes the local SQLite cache, and ONLY deletes the source page when
/// [`should_delete_source_after_copy`] returns `true`.
pub async fn execute_copy_or_move_page(
    storage: &Storage,
    graph: &GraphClient,
    page_key: &str,
    dest_section_key: &str,
    copy_only: bool,
    wait_seconds: u32,
) -> CopyOrMoveOutcome {
    let outcome = match graph
        .copy_onenote_page(page_key, dest_section_key, None, wait_seconds)
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return CopyOrMoveOutcome::Failed(format!("{err:#}")),
    };

    if !outcome.ok
        || !matches!(outcome.status, CopyPageStatus::Completed)
        || outcome.new_page_key.is_none()
    {
        let detail = match outcome.status {
            CopyPageStatus::Pending => {
                "Copy timed out before verification (source page preserved)".to_string()
            }
            _ => outcome.error.clone().unwrap_or_else(|| {
                format!(
                    "Copy did not complete ({:?}; source page preserved)",
                    outcome.status
                )
            }),
        };
        return CopyOrMoveOutcome::Failed(detail);
    }

    let Some(new_page_key) = outcome.new_page_key.clone() else {
        return CopyOrMoveOutcome::Failed(
            "Copy completed without a verified destination page key (source page preserved)"
                .to_string(),
        );
    };

    // Best-effort local cache hydration for the newly created destination page.
    if let (Some(new_id), Ok((dest_scope, _))) = (
        &outcome.new_page_id,
        split_onenote_entity_key(dest_section_key),
    ) {
        if let Ok(summary) = graph
            .get_onenote_page_summary(&dest_scope, new_id, None)
            .await
        {
            let _ = storage.upsert_onenote_pages(std::slice::from_ref(&summary));
            storage.record_page_created(&summary.page_key);
        }
    }

    if should_delete_source_after_copy(copy_only, &outcome) {
        match crate::ops::delete_onenote_page_helper(storage, graph, page_key).await {
            Ok(deleted_key) => {
                storage.record_page_deleted(&deleted_key);
                CopyOrMoveOutcome::Succeeded {
                    new_page_key,
                    source_deleted: true,
                }
            }
            Err(err) => CopyOrMoveOutcome::Failed(format!(
                "Copied to destination as {new_page_key}, but failed to delete source page: {err:#}"
            )),
        }
    } else {
        CopyOrMoveOutcome::Succeeded {
            new_page_key,
            source_deleted: false,
        }
    }
}

impl AppState {
    pub(super) fn spawn_write(
        &mut self,
        write: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        self.in_flight_writes.push(tokio::spawn(write));
    }

    pub fn spawn_create_notebook(&mut self, name: String, ui: &mut UiState) {
        let task_id = ui.tasks.start(format!("Creating notebook '{name}'"));
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            match graph
                .create_onenote_notebook(&OnenoteScope::Me, &name)
                .await
            {
                Ok(nb) => {
                    let _ = storage.upsert_onenote_notebooks(std::slice::from_ref(&nb));
                    storage.record_notebook_created(&nb.notebook_key);
                    let _ = tx.send(UiMsg::NotebookCreated {
                        task_id,
                        notebook: nb,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskFailed {
                        task_id,
                        error: format!("Failed to create notebook: {err}"),
                    });
                }
            }
        });
    }

    pub fn spawn_create_section(&mut self, notebook_key: String, name: String, ui: &mut UiState) {
        let Ok((scope, nb_id)) = split_onenote_entity_key(&notebook_key) else {
            ui.error("Invalid OneNote scope ID");
            return;
        };
        let task_id = ui.tasks.start(format!("Creating section '{name}'"));
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();

        self.spawn_write(async move {
            match graph.create_onenote_section(&scope, &nb_id, &name).await {
                Ok(sec) => {
                    let _ = storage.upsert_onenote_sections(std::slice::from_ref(&sec));
                    storage.record_section_created(&sec.section_key);
                    let _ = tx.send(UiMsg::SectionCreated {
                        task_id,
                        section: sec,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskFailed {
                        task_id,
                        error: format!("Failed to create section: {err}"),
                    });
                }
            }
        });
    }

    pub fn spawn_create_page(
        &mut self,
        section_key: String,
        title: String,
        markdown_body: String,
        inline_images: Vec<InlineImageUpload>,
        level: i32,
        ui: &mut UiState,
    ) {
        let task_id = ui.tasks.start(format!("Creating page '{title}'"));
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();

        let outgoing = OutgoingOnenotePage {
            title,
            markdown_body,
            inline_images,
            level: (level > 0).then_some(level),
        };
        self.spawn_write(async move {
            let result = match split_onenote_entity_key(&section_key) {
                Ok((scope, sec_id)) => graph.create_onenote_page(&scope, &sec_id, &outgoing).await,
                Err(err) => Err(err),
            };
            match result {
                Ok(page) => {
                    let _ = storage.upsert_onenote_pages(std::slice::from_ref(&page));
                    storage.record_page_created(&page.page_key);
                    let preview_xhtml = crate::parser::onenote::compile_new_page_xhtml(&outgoing);
                    let preview_detail = crate::parser::onenote::parse_onenote_page_xhtml(
                        page.clone(),
                        &preview_xhtml,
                    );
                    let _ = tx.send(UiMsg::PageCreated {
                        submitted: NoteDraftEntry {
                            title: outgoing.title,
                            body: outgoing.markdown_body,
                            inline_images: outgoing.inline_images,
                            ..Default::default()
                        },
                        task_id,
                        section_key,
                        page,
                        preview_detail: Box::new(preview_detail),
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::FormWriteFailed {
                        task_id,
                        draft_key: format!("create:{section_key}"),
                        draft: NoteDraftEntry {
                            title: outgoing.title,
                            body: outgoing.markdown_body,
                            inline_images: outgoing.inline_images,
                            ..Default::default()
                        },
                        error: format!("Failed to create page: {err}"),
                        rollback_detail: None,
                    });
                }
            }
        });
    }

    pub fn spawn_append_markdown(
        &mut self,
        page_key: String,
        markdown: String,
        inline_images: Vec<InlineImageUpload>,
        ui: &mut UiState,
    ) {
        // Optimistic 0ms preview on canvas while Graph PATCH runs in the background.
        let rollback_detail = self.page_details.get(&page_key).cloned();
        if let Some(current) = rollback_detail.as_ref() {
            if inline_images.is_empty() && !markdown.trim().is_empty() {
                let merged_md = if current.body_markdown.trim().is_empty() {
                    markdown.clone()
                } else {
                    format!("{}\n\n{}", current.body_markdown.trim_end(), markdown)
                };
                let outgoing = OutgoingOnenotePage {
                    title: current.summary.title.clone(),
                    markdown_body: merged_md,
                    inline_images: Vec::new(),
                    level: None,
                };
                let xhtml = crate::parser::onenote::compile_new_page_xhtml(&outgoing);
                let preview = crate::parser::onenote::parse_onenote_page_xhtml(
                    current.summary.clone(),
                    &xhtml,
                );
                self.page_details.insert(page_key.clone(), preview);
            }
        }
        let task_id = ui.tasks.start("Appending to page");
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            let result = crate::ops::append_onenote_page_helper(
                &storage,
                &graph,
                &page_key,
                &markdown,
                &inline_images,
            )
            .await;
            let draft = NoteDraftEntry {
                body: markdown,
                inline_images,
                ..Default::default()
            };
            match result {
                Ok(detail) => {
                    let pk = detail.summary.page_key.clone();
                    storage.record_page_mutated(&pk);
                    let _ = tx.send(UiMsg::PageMutated {
                        task_id,
                        detail: Box::new(detail),
                        message: "Appended content to OneNote page".to_string(),
                        submitted: Some((format!("append:{page_key}"), draft)),
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::FormWriteFailed {
                        task_id,
                        draft_key: format!("append:{page_key}"),
                        draft,
                        error: format!("Failed to append content: {err}"),
                        rollback_detail: rollback_detail.map(Box::new),
                    });
                }
            }
        });
    }

    pub fn spawn_edit_block(
        &mut self,
        page_key: String,
        element_id: String,
        markdown: String,
        base_content: String,
        ui: &mut UiState,
    ) {
        let task_id = ui.tasks.start("Updating block");
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        let draft_key = format!("edit:{page_key}:{element_id}");
        self.spawn_write(async move {
            let result = crate::ops::update_onenote_page_guarded(
                &storage,
                &graph,
                &page_key,
                None,
                Some(&markdown),
                Some(&element_id),
                Some(&base_content),
                false,
            )
            .await;
            let draft = NoteDraftEntry {
                body: markdown,
                base_content: Some(base_content),
                ..Default::default()
            };
            match result {
                Ok(crate::ops::GuardedUpdateResult::Updated(detail)) => {
                    storage.record_page_mutated(&detail.summary.page_key);
                    let _ = tx.send(UiMsg::PageMutated {
                        task_id,
                        detail: Box::new(detail),
                        message: "Updated OneNote block".to_string(),
                        submitted: Some((draft_key, draft)),
                    });
                }
                Ok(crate::ops::GuardedUpdateResult::Conflict { latest, message }) => {
                    let _ = tx.send(UiMsg::EditConflict {
                        task_id,
                        detail: Box::new(latest),
                        draft_to_preserve: Some((draft_key, draft)),
                        message: format!("{message} Local draft preserved."),
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::FormWriteFailed {
                        task_id,
                        draft_key,
                        draft,
                        error: format!("Failed to update block: {err}"),
                        rollback_detail: None,
                    });
                }
            }
        });
    }

    pub fn spawn_toggle_todo(&mut self, block_index: usize, ui: &mut UiState) {
        let Some(detail) = self.active_page_detail().cloned() else {
            ui.warn("No OneNote page loaded");
            return;
        };
        let Some(block) = detail.blocks.get(block_index) else {
            ui.warn("Select a to-do block first");
            return;
        };
        if parser::build_toggle_todo_patch(block).is_none() {
            ui.warn("Selected block is not a OneNote to-do checkbox");
            return;
        }
        let Some(element_id) = block.element_id.clone() else {
            ui.warn("Selected block does not have an editable Graph element ID");
            return;
        };
        let base_content = parser::block_baseline_content(block);
        let page_key = detail.summary.page_key.clone();
        // Optimistic 0ms checkbox flip so toggling feels instantaneous; reverts on conflict/error.
        let rollback_detail = Some(detail.clone());
        if let Some(cached) = self.page_details.get_mut(&page_key) {
            if let Some(blk) = cached.blocks.get_mut(block_index) {
                if let Some(crate::models::OnenoteTagKind::Todo { completed }) = blk.tag.as_mut() {
                    *completed = !*completed;
                }
            }
        }
        let task_id = ui.tasks.start("Toggling to-do");
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            match crate::ops::toggle_onenote_todo_guarded(
                &storage,
                &graph,
                &page_key,
                Some(&element_id),
                None,
                Some(&base_content),
                false,
            )
            .await
            {
                Ok(crate::ops::GuardedTodoResult::Updated {
                    detail: updated,
                    completed,
                    ..
                }) => {
                    storage.record_page_mutated(&updated.summary.page_key);
                    let state = if completed { "completed" } else { "reopened" };
                    let _ = tx.send(UiMsg::PageMutated {
                        task_id,
                        detail: Box::new(updated),
                        message: format!("Marked to-do {state}"),
                        submitted: None,
                    });
                }
                Ok(crate::ops::GuardedTodoResult::Conflict { latest, message }) => {
                    let _ = tx.send(UiMsg::EditConflict {
                        task_id,
                        detail: Box::new(latest),
                        draft_to_preserve: None,
                        message,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::MutationFailed {
                        task_id,
                        page_key,
                        error: format!("Failed to toggle to-do: {err}"),
                        rollback_detail: rollback_detail.map(Box::new),
                    });
                }
            }
        });
    }

    /// Deletes the page the user confirmed, even if another page became active since.
    pub fn spawn_delete_page(&mut self, ui: &mut UiState, page_key: &str) {
        let page_key = page_key.to_string();
        let task_id = ui.tasks.start("Deleting page");
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            match crate::ops::delete_onenote_page_helper(&storage, &graph, &page_key).await {
                Ok(deleted_key) => {
                    storage.record_page_deleted(&deleted_key);
                    let _ = tx.send(UiMsg::PageDeleted {
                        task_id,
                        page_key: deleted_key,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskFailed {
                        task_id,
                        error: format!("Failed to delete page: {err}"),
                    });
                }
            }
        });
    }

    pub fn spawn_copy_or_move_page(
        &mut self,
        page_key: String,
        dest_section_key: String,
        copy_only: bool,
        ui: &mut UiState,
    ) {
        let cached_summary = self
            .pages
            .iter()
            .find(|p| p.page_key == page_key)
            .cloned()
            .or_else(|| {
                self.storage
                    .get_onenote_page_summary(&page_key)
                    .ok()
                    .flatten()
            });
        let title = cached_summary
            .as_ref()
            .map(|p| p.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or("(Untitled page)")
            .to_string();
        let source_section_key = cached_summary
            .as_ref()
            .filter(|p| !p.section_id.trim().is_empty())
            .map(|p| p.scope.make_entity_key(&p.section_id))
            .or_else(|| self.active_section_key.clone())
            .unwrap_or_default();

        if !source_section_key.is_empty() && source_section_key == dest_section_key {
            ui.warn("Already in section");
            return;
        }
        let Ok((src_scope, _)) = split_onenote_entity_key(&page_key) else {
            ui.error("Invalid OneNote scope ID");
            return;
        };
        let Ok((dest_scope, _)) = split_onenote_entity_key(&dest_section_key) else {
            ui.error("Invalid OneNote scope ID");
            return;
        };
        if matches!(src_scope, OnenoteScope::Site { .. })
            || matches!(dest_scope, OnenoteScope::Site { .. })
        {
            ui.warn("Site scope copy unsupported by Graph");
            return;
        }

        let dest_section_name = self
            .sections
            .iter()
            .find(|s| s.section_key == dest_section_key)
            .map(|s| s.display_name.clone())
            .unwrap_or_else(|| dest_section_key.clone());

        let verb = if copy_only { "Copying" } else { "Moving" };
        let task_id = ui
            .tasks
            .start(format!("{verb} \"{title}\" → {dest_section_name}"));
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            match execute_copy_or_move_page(
                &storage,
                &graph,
                &page_key,
                &dest_section_key,
                copy_only,
                DEFAULT_COPY_WAIT_SECONDS,
            )
            .await
            {
                CopyOrMoveOutcome::Succeeded { new_page_key, .. } => {
                    let _ = tx.send(UiMsg::PageCopiedOrMoved {
                        task_id,
                        source_page_key: page_key,
                        source_section_key,
                        dest_section_key,
                        dest_section_name,
                        new_page_key,
                        title,
                        copy_only,
                    });
                }
                CopyOrMoveOutcome::Failed(error) => {
                    let _ = tx.send(UiMsg::PageCopyOrMoveFailed {
                        task_id,
                        copy_only,
                        title,
                        dest_section_name,
                        error,
                    });
                }
            }
        });
    }

    pub fn spawn_download_resource(&mut self, resource_idx: usize, ui: &mut UiState) {
        let Some(detail) = self.active_page_detail() else {
            ui.warn("No page loaded");
            return;
        };
        let Some(res) = detail.resources.get(resource_idx).cloned() else {
            ui.warn("Resource not found");
            return;
        };
        let dest_dir = self.download_dir.clone();
        let task_id = ui.tasks.start("Downloading resource");
        let graph = self.graph.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            match graph.download_onenote_resource(&res, &dest_dir).await {
                Ok(dl) => {
                    let _ = tx.send(UiMsg::ResourceDownloaded {
                        task_id,
                        file_name: dl.file_name,
                        path: dl.path,
                        size_bytes: dl.size_bytes,
                    });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskFailed {
                        task_id,
                        error: format!("Failed to download resource: {err}"),
                    });
                }
            }
        });
    }

    pub fn spawn_update_check(&mut self, apply: bool, ui: &mut UiState) {
        let label = if apply {
            "Installing self-update"
        } else {
            "Checking for updates"
        };
        let task_id = ui.tasks.start(label);
        let repo = self.config.github_repo.clone();
        let tx = self.ui_tx.clone();
        tokio::spawn(async move {
            match crate::updater::check_or_apply_update(&repo, !apply, false).await {
                Ok(result) => {
                    let _ = tx.send(UiMsg::UpdateResult { task_id, result });
                }
                Err(err) => {
                    let _ = tx.send(UiMsg::TaskFailed {
                        task_id,
                        error: format!("Update check failed: {err}"),
                    });
                }
            }
        });
    }
}
