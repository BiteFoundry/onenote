use anyhow::{bail, Context, Result};

use crate::{
    graph::GraphClient,
    models::{OnenoteBlock, OnenotePageDetail, OnenoteTagKind},
    parser, resolver,
    storage::Storage,
};

use super::super::read::fetch_onenote_page_detail_remote;

/// Result of a conflict-guarded OneNote page or block write.
#[derive(Debug, Clone)]
pub enum GuardedUpdateResult {
    Updated(OnenotePageDetail),
    Conflict {
        latest: OnenotePageDetail,
        message: String,
    },
}

/// Result of a conflict-guarded OneNote to-do checkbox toggle.
#[derive(Debug, Clone)]
pub enum GuardedTodoResult {
    Updated {
        detail: OnenotePageDetail,
        block_id: String,
        completed: bool,
    },
    Conflict {
        latest: OnenotePageDetail,
        message: String,
    },
}

fn load_cached_detail_for_query(
    storage: &Storage,
    page_query: &str,
) -> Result<Option<OnenotePageDetail>> {
    let q = page_query.trim();
    if q.is_empty() {
        return Ok(None);
    }
    if let Some(d) = storage.get_onenote_page_detail(q)? {
        return Ok(Some(d));
    }
    match resolver::resolve_page_cached(storage, q, None)?.into_option()? {
        Some(s) => storage.get_onenote_page_detail(&s.page_key),
        None => Ok(None),
    }
}

fn normalize_text_for_compare(input: &str) -> String {
    input.replace("\r\n", "\n").trim().to_string()
}

pub async fn update_onenote_page_helper(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    title: Option<&str>,
    body_markdown: Option<&str>,
    block_id: Option<&str>,
) -> Result<OnenotePageDetail> {
    update_onenote_page_helper_with_guard(
        storage,
        graph,
        page_query,
        title,
        body_markdown,
        block_id,
        None,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_onenote_page_helper_with_guard(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    title: Option<&str>,
    body_markdown: Option<&str>,
    block_id: Option<&str>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<OnenotePageDetail> {
    update_onenote_content_helper_with_guard(
        storage,
        graph,
        page_query,
        title,
        body_markdown,
        block_id,
        None,
        expected_content,
        force,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_onenote_content_helper_with_guard(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    title: Option<&str>,
    body_markdown: Option<&str>,
    block_id: Option<&str>,
    replace_text: Option<(&str, &str)>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<OnenotePageDetail> {
    match update_onenote_content_guarded(
        storage,
        graph,
        page_query,
        title,
        body_markdown,
        block_id,
        replace_text,
        expected_content,
        force,
    )
    .await?
    {
        GuardedUpdateResult::Updated(detail) => Ok(detail),
        GuardedUpdateResult::Conflict { message, .. } => bail!("{message}"),
    }
}

/// Preflight read-compare conflict guard for OneNote page/block updates.
/// Note: Microsoft Graph v1.0 OneNote `PATCH /onenote/pages/{id}/content` does not provide
/// a verified atomic server precondition (`If-Match` / `412`), so this performs a live preflight
/// read and target-block content comparison before sending `PATCH`.
#[allow(clippy::too_many_arguments)]
pub async fn update_onenote_page_guarded(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    title: Option<&str>,
    body_markdown: Option<&str>,
    block_id: Option<&str>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<GuardedUpdateResult> {
    update_onenote_content_guarded(
        storage,
        graph,
        page_query,
        title,
        body_markdown,
        block_id,
        None,
        expected_content,
        force,
    )
    .await
}

fn check_content_update_conflict(
    detail: &OnenotePageDetail,
    cached_before: Option<&OnenotePageDetail>,
    trimmed_bid: Option<&str>,
    trimmed_title: Option<&str>,
    body_markdown: Option<&str>,
    expected_content: Option<&str>,
) -> Option<String> {
    if let Some(bid) = trimmed_bid {
        let live_block = parser::find_block_by_element_id(detail, bid);
        if let Some(exp) = expected_content {
            match live_block {
                None => Some(format!(
                    "Conflict: target block '{bid}' no longer exists on remote page '{}'. Remote content preserved.",
                    detail.summary.title
                )),
                Some(blk) if !parser::block_matches_expected(blk, exp) => Some(format!(
                    "Conflict: target block '{bid}' changed remotely since your baseline read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                    detail.summary.title
                )),
                Some(_) => None,
            }
        } else if let Some(cached_blk) =
            cached_before.and_then(|c| parser::find_block_by_element_id(c, bid))
        {
            let unchanged = live_block
                .is_some_and(|live_blk| parser::blocks_have_same_content(cached_blk, live_blk));
            (!unchanged).then(|| {
                format!(
                    "Conflict: target block '{bid}' changed remotely since your last read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                    detail.summary.title
                )
            })
        } else {
            None
        }
    } else if body_markdown.is_some() {
        if let Some(exp) = expected_content {
            let exp_norm = normalize_text_for_compare(exp);
            let matches = normalize_text_for_compare(&detail.body_markdown) == exp_norm
                || normalize_text_for_compare(&detail.body_plain) == exp_norm
                || normalize_text_for_compare(&detail.raw_xhtml) == exp_norm;
            (!matches).then(|| {
                format!(
                    "Conflict: page body changed remotely since your baseline read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                    detail.summary.title
                )
            })
        } else if let Some(cached) = cached_before {
            (normalize_text_for_compare(&cached.body_markdown)
                != normalize_text_for_compare(&detail.body_markdown))
            .then(|| {
                format!(
                    "Conflict: page body changed remotely since your last read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                    detail.summary.title
                )
            })
        } else {
            None
        }
    } else if trimmed_title.is_some() {
        expected_content
            .filter(|exp| detail.summary.title.trim() != exp.trim())
            .map(|_| {
                format!(
                    "Conflict: page title changed remotely since your baseline read ('{}'). Remote content preserved; re-read or pass --force to overwrite.",
                    detail.summary.title
                )
            })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
async fn update_onenote_content_guarded(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    title: Option<&str>,
    body_markdown: Option<&str>,
    block_id: Option<&str>,
    replace_text: Option<(&str, &str)>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<GuardedUpdateResult> {
    let trimmed_bid = block_id.map(str::trim).filter(|s| !s.is_empty());
    let trimmed_title = title.map(str::trim).filter(|s| !s.is_empty());
    if replace_text.is_some() && (trimmed_bid.is_none() || body_markdown.is_some()) {
        bail!("Provide a block ID and either Markdown or a text replacement.");
    }
    if trimmed_bid.is_some() && body_markdown.is_none() && replace_text.is_none() {
        bail!("A block update requires Markdown or a text replacement.");
    }
    if trimmed_title.is_none() && body_markdown.is_none() && replace_text.is_none() {
        bail!(
            "Specify --title, --body, --file, or --block-id with --replace-text and --with-text."
        );
    }
    let cached_before = load_cached_detail_for_query(storage, page_query)?;
    let detail = fetch_onenote_page_detail_remote(storage, graph, page_query).await?;
    let implicit_baseline = !force && expected_content.is_none() && cached_before.is_some();
    if !implicit_baseline {
        storage.upsert_onenote_page_detail(&detail)?;
    }

    if !force {
        if let Some(message) = check_content_update_conflict(
            &detail,
            cached_before.as_ref(),
            trimmed_bid,
            trimmed_title,
            body_markdown,
            expected_content,
        ) {
            return Ok(GuardedUpdateResult::Conflict {
                latest: detail,
                message,
            });
        }
    }
    if implicit_baseline {
        storage.upsert_onenote_page_detail(&detail)?;
    }

    let commands = if let Some(bid) = trimmed_bid {
        let mut commands: Vec<_> = trimmed_title
            .and_then(|title| parser::onenote::build_replace_title_patch(&detail, title))
            .into_iter()
            .collect();
        if let Some((from, to)) = replace_text {
            commands.extend(parser::onenote::build_replace_block_text_patch(
                &detail, bid, from, to,
            )?);
        } else if let Some(md) = body_markdown {
            commands.push(parser::onenote::build_checked_block_replacement(
                &detail, bid, md,
            )?);
        }
        commands
    } else if let Some(md) = body_markdown {
        parser::build_replace_page_body_commands(&detail, trimmed_title, md)?
    } else {
        trimmed_title
            .and_then(|title| parser::onenote::build_replace_title_patch(&detail, title))
            .into_iter()
            .collect()
    };

    if commands.is_empty() {
        return Ok(GuardedUpdateResult::Updated(detail));
    }

    graph
        .patch_onenote_page_commands(&detail.summary.scope, &detail.summary.id, &commands)
        .await?;
    let updated = graph
        .get_onenote_page_detail(
            &detail.summary.scope,
            &detail.summary.id,
            Some(detail.summary.clone()),
        )
        .await?;
    storage.upsert_onenote_page_detail(&updated)?;
    Ok(GuardedUpdateResult::Updated(updated))
}

pub async fn toggle_onenote_todo_helper(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    block_id: Option<&str>,
    todo_index: Option<usize>,
) -> Result<(OnenotePageDetail, String, bool)> {
    toggle_onenote_todo_helper_with_guard(
        storage, graph, page_query, block_id, todo_index, None, false,
    )
    .await
}

pub async fn toggle_onenote_todo_helper_with_guard(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    block_id: Option<&str>,
    todo_index: Option<usize>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<(OnenotePageDetail, String, bool)> {
    change_onenote_todo_helper_with_guard(
        storage,
        graph,
        page_query,
        block_id,
        todo_index,
        None,
        expected_content,
        force,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn change_onenote_todo_helper_with_guard(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    block_id: Option<&str>,
    todo_index: Option<usize>,
    completed: Option<bool>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<(OnenotePageDetail, String, bool)> {
    match change_onenote_todo_guarded(
        storage,
        graph,
        page_query,
        block_id,
        todo_index,
        completed,
        expected_content,
        force,
    )
    .await?
    {
        GuardedTodoResult::Updated {
            detail,
            block_id,
            completed,
        } => Ok((detail, block_id, completed)),
        GuardedTodoResult::Conflict { message, .. } => bail!("{message}"),
    }
}

pub async fn toggle_onenote_todo_guarded(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    block_id: Option<&str>,
    todo_index: Option<usize>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<GuardedTodoResult> {
    change_onenote_todo_guarded(
        storage,
        graph,
        page_query,
        block_id,
        todo_index,
        None,
        expected_content,
        force,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn change_onenote_todo_guarded(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    block_id: Option<&str>,
    todo_index: Option<usize>,
    requested_completed: Option<bool>,
    expected_content: Option<&str>,
    force: bool,
) -> Result<GuardedTodoResult> {
    let cached_before = load_cached_detail_for_query(storage, page_query)?;
    let detail = fetch_onenote_page_detail_remote(storage, graph, page_query).await?;
    let implicit_baseline = !force && expected_content.is_none() && cached_before.is_some();
    if !implicit_baseline {
        storage.upsert_onenote_page_detail(&detail)?;
    }
    let target_block: &OnenoteBlock = if let Some(bid) =
        block_id.map(str::trim).filter(|s| !s.is_empty())
    {
        match parser::onenote::find_todo_block_by_element_id(&detail, bid) {
            Some(blk) => blk,
            None if expected_content.is_some() && !force => {
                return Ok(GuardedTodoResult::Conflict {
                    message: format!(
                        "Conflict: to-do block '{bid}' no longer exists on remote page '{}'. Remote content preserved.",
                        detail.summary.title
                    ),
                    latest: detail,
                });
            }
            None => bail!("Block '{bid}' not found on page."),
        }
    } else {
        let idx = todo_index.unwrap_or(0);
        let todos: Vec<&OnenoteBlock> = detail
            .blocks
            .iter()
            .filter(|b| b.tag.as_ref().is_some_and(OnenoteTagKind::is_todo))
            .collect();
        if todos.is_empty() {
            bail!("This page has no OneNote to-do checkbox blocks to toggle.");
        }
        todos.get(idx).copied().with_context(|| {
            format!(
                "To-do checkbox index {idx} out of range (total {}).",
                todos.len()
            )
        })?
    };

    if !force {
        if let Some(exp) = expected_content {
            if !parser::block_matches_expected(target_block, exp) {
                let bid = target_block.element_id.as_deref().unwrap_or("to-do");
                return Ok(GuardedTodoResult::Conflict {
                    message: format!(
                        "Conflict: to-do block '{bid}' changed remotely since your last read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                        detail.summary.title
                    ),
                    latest: detail,
                });
            }
        } else if let Some(eid) = target_block.element_id.as_deref() {
            if let Some(cached_blk) = cached_before
                .as_ref()
                .and_then(|c| parser::find_block_by_element_id(c, eid))
            {
                if !parser::blocks_have_same_content(cached_blk, target_block) {
                    return Ok(GuardedTodoResult::Conflict {
                        message: format!(
                            "Conflict: to-do block '{eid}' changed remotely since your last read on '{}'. Remote content preserved; re-read or pass --force to overwrite.",
                            detail.summary.title
                        ),
                        latest: detail,
                    });
                }
            }
        }
    }
    if implicit_baseline {
        storage.upsert_onenote_page_detail(&detail)?;
    }

    let Some(OnenoteTagKind::Todo { completed: current }) = target_block.tag else {
        bail!("Selected block is not a OneNote to-do item.");
    };
    let completed = requested_completed.unwrap_or(!current);
    if completed == current {
        let block_id = target_block
            .element_id
            .clone()
            .context("Selected to-do item lacks an element_id.")?;
        return Ok(GuardedTodoResult::Updated {
            detail,
            block_id,
            completed,
        });
    }
    let cmd = parser::onenote::build_todo_state_patch(target_block, completed)
        .context("Selected to-do item lacks an element_id.")?;
    let target_id = cmd.target.clone();
    graph
        .patch_onenote_page_commands(&detail.summary.scope, &detail.summary.id, &[cmd])
        .await?;
    let updated = graph
        .get_onenote_page_detail(
            &detail.summary.scope,
            &detail.summary.id,
            Some(detail.summary.clone()),
        )
        .await?;
    storage.upsert_onenote_page_detail(&updated)?;
    Ok(GuardedTodoResult::Updated {
        detail: updated,
        block_id: target_id,
        completed,
    })
}
