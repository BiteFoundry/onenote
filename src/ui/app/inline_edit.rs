//! Direct in-place Note Canvas inline editor open & conflict-guarded flush logic.

use crate::{
    config::NoteDraftEntry,
    models::{OnenotePageDetail, OutgoingOnenotePage},
    ui::inline_editor::{InlineEditTarget, InlineSaveStatus, OnenoteInlineEditor},
};

use super::state::{AppState, Focus, NarrowPane, UiMsg, UiState};

fn is_inline_edit_unchanged(target: &InlineEditTarget, edited_md: &str) -> bool {
    match target {
        InlineEditTarget::PageBody { base_markdown } => {
            edited_md.replace("\r\n", "\n").trim() == base_markdown.replace("\r\n", "\n").trim()
        }
        InlineEditTarget::Block { base_content, .. } => {
            edited_md.replace("\r\n", "\n").trim() == base_content.replace("\r\n", "\n").trim()
        }
        InlineEditTarget::Append => edited_md.trim().is_empty(),
    }
}

fn build_optimistic_inline_preview(
    current: &OnenotePageDetail,
    target: &InlineEditTarget,
    edited_md: &str,
) -> OnenotePageDetail {
    match target {
        InlineEditTarget::PageBody { .. } => {
            let outgoing = OutgoingOnenotePage {
                title: current.summary.title.clone(),
                markdown_body: edited_md.to_string(),
                inline_images: Vec::new(),
                level: None,
            };
            let xhtml = crate::parser::onenote::compile_new_page_xhtml(&outgoing);
            crate::parser::onenote::parse_onenote_page_xhtml(current.summary.clone(), &xhtml)
        }
        InlineEditTarget::Append => {
            let md = if current.body_markdown.trim().is_empty() {
                edited_md.to_string()
            } else {
                format!("{}\n\n{}", current.body_markdown.trim_end(), edited_md)
            };
            let outgoing = OutgoingOnenotePage {
                title: current.summary.title.clone(),
                markdown_body: md,
                inline_images: Vec::new(),
                level: None,
            };
            let xhtml = crate::parser::onenote::compile_new_page_xhtml(&outgoing);
            crate::parser::onenote::parse_onenote_page_xhtml(current.summary.clone(), &xhtml)
        }
        InlineEditTarget::Block { block_index, .. } => {
            let mut preview = current.clone();
            if let Some(blk) = preview.blocks.get_mut(*block_index) {
                let new_spans = vec![crate::models::RichSpan::plain(edited_md.to_string())];
                match &mut blk.kind {
                    crate::models::OnenoteBlockKind::Heading { spans, .. }
                    | crate::models::OnenoteBlockKind::Paragraph { spans }
                    | crate::models::OnenoteBlockKind::ListItem { spans, .. }
                    | crate::models::OnenoteBlockKind::Quote { spans } => {
                        *spans = new_spans;
                    }
                    crate::models::OnenoteBlockKind::CodeBlock { code, .. } => {
                        *code = edited_md.to_string();
                    }
                    _ => {}
                }
            }
            preview
        }
    }
}

fn restore_selection_after_inline_close(
    detail: &OnenotePageDetail,
    target: &InlineEditTarget,
    cursor_line_1based: usize,
    total_editor_lines: usize,
    ui: &mut UiState,
) {
    if detail.blocks.is_empty() {
        return;
    }
    let target_blk = match target {
        InlineEditTarget::Block { block_index, .. } => (*block_index).min(detail.blocks.len() - 1),
        InlineEditTarget::Append => detail.blocks.len() - 1,
        InlineEditTarget::PageBody { .. } => {
            let ratio_idx = cursor_line_1based
                .saturating_sub(1)
                .saturating_mul(detail.blocks.len())
                / total_editor_lines;
            ratio_idx.min(detail.blocks.len() - 1)
        }
    };
    ui.onenote_selected_block = target_blk;
    ui.onenote_follow_selection = true;
}

struct InlineSyncContext {
    task_id: u64,
    page_key: String,
    page_title: String,
    edited_md: String,
    draft_key: String,
    rollback_detail: Option<OnenotePageDetail>,
}

fn handle_guarded_inline_result(
    res: anyhow::Result<crate::ops::GuardedUpdateResult>,
    storage: &crate::storage::Storage,
    tx: &tokio::sync::mpsc::UnboundedSender<UiMsg>,
    ctx: InlineSyncContext,
    base_content: String,
    err_prefix: &str,
) {
    match res {
        Ok(crate::ops::GuardedUpdateResult::Updated(detail)) => {
            storage.record_page_mutated(&detail.summary.page_key);
            let _ = tx.send(UiMsg::InlineSaved {
                task_id: ctx.task_id,
                detail: Box::new(detail),
                draft_key: ctx.draft_key,
                submitted: ctx.edited_md,
            });
        }
        Ok(crate::ops::GuardedUpdateResult::Conflict { latest, message }) => {
            let _ = tx.send(UiMsg::InlineConflict {
                task_id: ctx.task_id,
                detail: Box::new(latest),
                draft_to_preserve: Some((
                    ctx.draft_key,
                    NoteDraftEntry {
                        title: ctx.page_title,
                        body: ctx.edited_md,
                        base_content: Some(base_content),
                        ..Default::default()
                    },
                )),
                message: format!("{message} Local draft preserved."),
            });
        }
        Err(err) => {
            let _ = tx.send(UiMsg::MutationFailed {
                task_id: ctx.task_id,
                page_key: ctx.page_key,
                error: format!("{err_prefix}: {err}"),
                rollback_detail: ctx.rollback_detail.map(Box::new),
            });
        }
    }
}

fn handle_append_inline_result(
    res: anyhow::Result<OnenotePageDetail>,
    storage: &crate::storage::Storage,
    tx: &tokio::sync::mpsc::UnboundedSender<UiMsg>,
    ctx: InlineSyncContext,
    err_prefix: &str,
) {
    match res {
        Ok(detail) => {
            storage.record_page_mutated(&detail.summary.page_key);
            let _ = tx.send(UiMsg::InlineSaved {
                task_id: ctx.task_id,
                detail: Box::new(detail),
                draft_key: ctx.draft_key,
                submitted: ctx.edited_md,
            });
        }
        Err(err) => {
            let _ = tx.send(UiMsg::MutationFailed {
                task_id: ctx.task_id,
                page_key: ctx.page_key,
                error: format!("{err_prefix}: {err}"),
                rollback_detail: ctx.rollback_detail.map(Box::new),
            });
        }
    }
}

impl AppState {
    /// Opens the direct in-place Note Canvas editor for the active page (no modal popup).
    pub fn open_inline_editor(&mut self, ui: &mut UiState, preferred_block: Option<usize>) {
        let Some(detail) = self.active_page_detail().cloned() else {
            ui.warn("Open a OneNote page first");
            return;
        };
        if ui
            .inline_editor
            .as_ref()
            .is_some_and(|ed| ed.page_key == detail.summary.page_key)
        {
            ui.focus = Focus::Canvas;
            ui.narrow_pane = NarrowPane::Canvas;
            return;
        }
        let mut editor = OnenoteInlineEditor::open_for_page(&detail, preferred_block);
        let draft_key = editor.draft_key();
        // Reopening while this target's edits wait on an in-flight save resumes that editor,
        // so the queued flush sends them once instead of a new editor sending them again.
        let waiting = self
            .queued_inline_flushes
            .values_mut()
            .find_map(|queued| queued.take_if(|ed| ed.draft_key() == draft_key));
        if let Some(waiting) = waiting {
            editor = waiting;
        } else if let Some(draft) = self.drafts.get_note(&draft_key) {
            if !draft.body.is_empty() && draft.body != editor.composer.text() {
                editor.composer.load_text(&draft.body);
                editor.mark_dirty();
            }
        }
        ui.focus = Focus::Canvas;
        ui.narrow_pane = NarrowPane::Canvas;
        ui.inline_editor = Some(editor);
    }

    fn spawn_inline_sync_task(&mut self, target: InlineEditTarget, ctx: InlineSyncContext) {
        let graph = self.graph.clone();
        let storage = self.storage.clone();
        let tx = self.ui_tx.clone();
        self.spawn_write(async move {
            match target {
                InlineEditTarget::PageBody { base_markdown } => {
                    if base_markdown.trim().is_empty() {
                        let res = crate::ops::append_onenote_page_helper(
                            &storage,
                            &graph,
                            &ctx.page_key,
                            &ctx.edited_md,
                            &[],
                        )
                        .await;
                        handle_append_inline_result(res, &storage, &tx, ctx, "Failed to save note");
                    } else {
                        let res = crate::ops::update_onenote_page_guarded(
                            &storage,
                            &graph,
                            &ctx.page_key,
                            None,
                            Some(&ctx.edited_md),
                            None,
                            Some(&base_markdown),
                            false,
                        )
                        .await;
                        handle_guarded_inline_result(
                            res,
                            &storage,
                            &tx,
                            ctx,
                            base_markdown,
                            "Failed to save note",
                        );
                    }
                }
                InlineEditTarget::Block {
                    element_id,
                    base_content,
                    ..
                } => {
                    let res = crate::ops::update_onenote_page_guarded(
                        &storage,
                        &graph,
                        &ctx.page_key,
                        None,
                        Some(&ctx.edited_md),
                        Some(&element_id),
                        Some(&base_content),
                        false,
                    )
                    .await;
                    handle_guarded_inline_result(
                        res,
                        &storage,
                        &tx,
                        ctx,
                        base_content,
                        "Failed to save block",
                    );
                }
                InlineEditTarget::Append => {
                    let res = crate::ops::append_onenote_page_helper(
                        &storage,
                        &graph,
                        &ctx.page_key,
                        &ctx.edited_md,
                        &[],
                    )
                    .await;
                    handle_append_inline_result(
                        res,
                        &storage,
                        &tx,
                        ctx,
                        "Failed to append content",
                    );
                }
            }
        });
    }

    /// Flushes any dirty inline canvas edits optimistically in 0ms and syncs to Graph in the background.
    pub fn flush_inline_editor(&mut self, ui: &mut UiState, close_after: bool) {
        let Some(ed) = ui.inline_editor.as_mut() else {
            return;
        };
        if !ed.dirty {
            if close_after {
                if let Some(ed) = ui.inline_editor.take().filter(|ed| ed.saving) {
                    self.save_draft(
                        ed.draft_key(),
                        ed.page_title,
                        ed.composer.text().to_string(),
                    );
                }
            }
            return;
        }
        if ed.saving {
            // One Graph write per target at a time: these edits wait for the in-flight save.
            let in_flight = ed.save_task.unwrap_or_default();
            let closed = if close_after {
                ui.inline_editor.take()
            } else {
                None
            };
            if let Some(ed) = &closed {
                self.save_draft(
                    ed.draft_key(),
                    ed.page_title.clone(),
                    ed.composer.text().to_string(),
                );
            }
            self.queued_inline_flushes.insert(in_flight, closed);
            return;
        }

        let page_key = ed.page_key.clone();
        let page_title = ed.page_title.clone();
        let edited_md = ed.composer.text().to_string();
        let target = ed.target.clone();
        let draft_key = ed.draft_key();

        if is_inline_edit_unchanged(&target, &edited_md) {
            ed.dirty = false;
            ed.dirty_since = None;
            ed.save_status = InlineSaveStatus::Saved;
            self.clear_draft(&draft_key);
            if close_after {
                ui.inline_editor = None;
            }
            return;
        }

        let cursor_line_1based = ed.composer.cursor_line_col_1based().0;
        let total_editor_lines = ed.composer.text().lines().count().max(1);
        ed.mark_syncing();
        if close_after {
            ui.inline_editor = None;
        }
        if close_after || self.drafts.get_note(&draft_key).is_some() {
            self.save_draft(draft_key.clone(), page_title.clone(), edited_md.clone());
        }

        let task_id = self.start_inline_sync(
            ui,
            target.clone(),
            page_key.clone(),
            page_title,
            edited_md,
            draft_key,
        );
        if let Some(ed) = ui.inline_editor.as_mut() {
            ed.save_task = Some(task_id);
        }
        if close_after {
            if let Some(detail) = self.page_details.get(&page_key) {
                restore_selection_after_inline_close(
                    detail,
                    &target,
                    cursor_line_1based,
                    total_editor_lines,
                    ui,
                );
            }
        }
    }

    /// Sends the edits of an editor that closed while its previous save was in flight.
    pub(super) fn flush_closed_inline_editor(&mut self, ui: &mut UiState, ed: OnenoteInlineEditor) {
        let draft_key = ed.draft_key();
        let edited_md = ed.composer.text().to_string();
        if is_inline_edit_unchanged(&ed.target, &edited_md) {
            self.clear_draft(&draft_key);
            return;
        }
        self.save_draft(draft_key.clone(), ed.page_title.clone(), edited_md.clone());
        self.start_inline_sync(
            ui,
            ed.target,
            ed.page_key,
            ed.page_title,
            edited_md,
            draft_key,
        );
    }

    /// Applies the 0ms optimistic preview and starts the background Graph write.
    fn start_inline_sync(
        &mut self,
        ui: &mut UiState,
        target: InlineEditTarget,
        page_key: String,
        page_title: String,
        edited_md: String,
        draft_key: String,
    ) -> u64 {
        let rollback_detail = self.page_details.get(&page_key).cloned();
        if let Some(current) = rollback_detail.as_ref() {
            let preview = build_optimistic_inline_preview(current, &target, &edited_md);
            self.page_details.insert(page_key.clone(), preview);
        }
        let task_id = ui.tasks.start("Syncing note");
        self.spawn_inline_sync_task(
            target,
            InlineSyncContext {
                task_id,
                page_key,
                page_title,
                edited_md,
                draft_key,
                rollback_detail,
            },
        );
        task_id
    }
}
