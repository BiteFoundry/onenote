//! OneNote create/append/edit/todo/delete mutations, file attachments, and inline editor commands.

use crate::{
    parser,
    ui::{
        app::{AppState, UiState},
        overlays::{onenote_form::OnenoteFormOverlay, Overlay},
    },
};

use super::Action;

pub(super) fn try_dispatch(
    action: Action,
    app: &mut AppState,
    ui: &mut UiState,
) -> Result<bool, Action> {
    match action {
        Action::OpenOnenoteCreateNotebook => {
            ui.overlays
                .push(Overlay::onenote_form(OnenoteFormOverlay::create_notebook()));
            Ok(false)
        }
        Action::OpenOnenoteCreateSection => {
            if let Some(nb) = app.active_onenote_notebook() {
                ui.overlays
                    .push(Overlay::onenote_form(OnenoteFormOverlay::create_section(
                        nb.notebook_key.clone(),
                        nb.display_name.clone(),
                    )));
            } else {
                ui.warn("Select or create a notebook first");
            }
            Ok(false)
        }
        Action::OpenOnenoteCreatePage { level } => {
            if let Some(sec) = app.active_onenote_section() {
                let mut form = OnenoteFormOverlay::create_page(
                    sec.section_key.clone(),
                    sec.display_name.clone(),
                    level,
                );
                let draft = app
                    .drafts
                    .get_note(&format!("create:{}", sec.section_key))
                    .or_else(|| {
                        app.drafts
                            .get_note(&format!("new_page:{}", sec.section_key))
                    });
                if let Some(draft) = draft {
                    form.title = draft.title.clone();
                    form.body = draft.body.clone();
                }
                ui.overlays.push(Overlay::onenote_form(form));
            } else {
                ui.warn("Select a section first");
            }
            Ok(false)
        }
        Action::OpenOnenoteAppend => {
            if let Some(summary) = app.active_page_summary() {
                let mut form = OnenoteFormOverlay::append_markdown(
                    summary.page_key.clone(),
                    summary.title.clone(),
                );
                if let Some(draft) = app.drafts.get_note(&format!("append:{}", summary.page_key)) {
                    form.body = draft.body.clone();
                }
                ui.overlays.push(Overlay::onenote_form(form));
            } else {
                ui.warn("Select a OneNote page first");
            }
            Ok(false)
        }
        Action::OpenOnenoteEditBlock => {
            if let Some(detail) = app.active_page_detail() {
                let idx = ui
                    .onenote_selected_block
                    .min(detail.blocks.len().saturating_sub(1));
                if let Some(blk) = detail.blocks.get(idx) {
                    if let Some(eid) = blk.element_id.clone() {
                        let initial_md = parser::block_baseline_content(blk);
                        let mut form = OnenoteFormOverlay::edit_block(
                            detail.summary.page_key.clone(),
                            detail.summary.title.clone(),
                            eid.clone(),
                            idx,
                            initial_md.clone(),
                        );
                        let draft_key = format!("edit:{}:{eid}", detail.summary.page_key);
                        if let Some(draft) = app.drafts.get_note(&draft_key) {
                            form.body = draft.body.clone();
                            if let Some(saved_base) = draft.base_content.as_deref() {
                                if let crate::ui::overlays::onenote_form::OnenoteFormMode::EditBlock {
                                    ref mut base_content,
                                    ..
                                } = form.mode
                                {
                                    *base_content = saved_base.to_string();
                                }
                                if !parser::block_matches_expected(blk, saved_base) {
                                    form.error = Some(
                                        "Remote block changed since this draft was saved; review before saving."
                                            .to_string(),
                                    );
                                }
                            }
                        }
                        ui.overlays.push(Overlay::onenote_form(form));
                        return Ok(false);
                    }
                }
                ui.warn("Selected block does not have an editable Graph element ID");
            } else {
                ui.warn("Open a OneNote page first");
            }
            Ok(false)
        }
        Action::OnenoteCreateNotebook { name } => {
            app.spawn_create_notebook(name, ui);
            Ok(false)
        }
        Action::OnenoteCreateSection { notebook_key, name } => {
            app.spawn_create_section(notebook_key, name, ui);
            Ok(false)
        }
        Action::OnenoteCreatePage {
            section_key,
            title,
            markdown_body,
            inline_images,
            level,
        } => {
            app.spawn_create_page(section_key, title, markdown_body, inline_images, level, ui);
            Ok(false)
        }
        Action::OnenoteAppendMarkdown {
            page_key,
            markdown,
            inline_images,
        } => {
            app.spawn_append_markdown(page_key, markdown, inline_images, ui);
            Ok(false)
        }
        Action::OnenoteEditBlockSubmit {
            page_key,
            element_id,
            markdown,
            base_content,
        } => {
            app.spawn_edit_block(page_key, element_id, markdown, base_content, ui);
            Ok(false)
        }
        Action::OnenoteToggleTodo(opt_idx) => {
            let idx = opt_idx.unwrap_or(ui.onenote_selected_block);
            app.spawn_toggle_todo(idx, ui);
            Ok(false)
        }
        Action::ConfirmDeleteOnenotePage => {
            if let Some(page) = app.active_page_summary() {
                let page_title = if page.title.trim().is_empty() {
                    "(Untitled page)".to_string()
                } else {
                    page.title.clone()
                };
                let section_name = page
                    .section_name
                    .clone()
                    .or_else(|| app.active_onenote_section().map(|s| s.display_name.clone()))
                    .unwrap_or_else(|| "Unknown section".to_string());
                let notebook_name = page
                    .notebook_name
                    .clone()
                    .or_else(|| {
                        app.active_onenote_notebook()
                            .map(|n| n.display_name.clone())
                    })
                    .unwrap_or_else(|| "Unknown notebook".to_string());
                ui.overlays.push(Overlay::confirm_destructive(
                    "Delete OneNote Page",
                    "Permanently delete this page from Microsoft OneNote. This cannot be undone.",
                    vec![
                        ("Page".to_string(), page_title),
                        ("Section".to_string(), section_name),
                        ("Notebook".to_string(), notebook_name),
                        (
                            "Action".to_string(),
                            "Delete page permanently from OneNote".to_string(),
                        ),
                    ],
                    Some(Action::DeleteOnenotePage),
                ));
            }
            Ok(false)
        }
        Action::DeleteOnenotePage => {
            app.spawn_delete_active_page(ui);
            Ok(false)
        }
        Action::AttachFormFile(path) => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let is_image = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp");
            if let Some(Overlay::OnenoteForm(ref mut form)) = ui.overlays.last_mut() {
                if is_image {
                    match crate::ops::load_inline_images_from_paths(std::slice::from_ref(&path)) {
                        Ok(mut imgs) => {
                            if let Some(img) = imgs.pop() {
                                let name = img
                                    .file_name
                                    .clone()
                                    .unwrap_or_else(|| "image.png".to_string());
                                form.attach_inline_image(img);
                                ui.success(format!("Attached image '{name}'"));
                            }
                        }
                        Err(err) => ui.error(format!("Failed to attach image: {err}")),
                    }
                } else {
                    match std::fs::read_to_string(&path) {
                        Ok(content) => {
                            if !form.body.is_empty() && !form.body.ends_with('\n') {
                                form.body.push('\n');
                            }
                            form.body.push_str(&content);
                            ui.success(format!("Imported text from {}", path.display()));
                        }
                        Err(err) => ui.error(format!("Failed to read file: {err}")),
                    }
                }
            } else {
                ui.info(format!(
                    "Selected file: {} (open a note form with `n` or `a` first to attach)",
                    path.display()
                ));
            }
            Ok(false)
        }
        Action::RequestExternalEditor => {
            ui.info("Press Ctrl+E inside a OneNote editor modal to open $EDITOR");
            Ok(false)
        }
        Action::StartInlineEdit => {
            app.open_inline_editor(ui, Some(ui.onenote_selected_block));
            Ok(false)
        }
        Action::InlineToggleMode => {
            if let Some(ref mut ed) = ui.inline_editor {
                ed.toggle_mode();
            }
            Ok(false)
        }
        Action::InlineSave => {
            app.flush_inline_editor(ui, false);
            Ok(false)
        }
        Action::InlineClose => {
            app.flush_inline_editor(ui, true);
            Ok(false)
        }
        Action::Tab
        | Action::Input(_)
        | Action::Newline
        | Action::InsertNewline
        | Action::Backspace
        | Action::Delete
        | Action::Undo
        | Action::Redo
        | Action::Paste(_)
        | Action::PasteClipboard
        | Action::ClearPendingImages
        | Action::OverlaySubmit
        | Action::CursorLeft
        | Action::CursorRight
        | Action::CursorHome
        | Action::CursorEnd => Ok(false),
        other => Err(other),
    }
}
