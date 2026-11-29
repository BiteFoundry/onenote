//! Mutation and desktop MCP tool handlers.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::{
    cli,
    config::AppConfig,
    graph::{copy::DEFAULT_COPY_WAIT_SECONDS, GraphClient},
    resolver,
    storage::Storage,
};

use super::args::{required_str, string_array};

pub(super) async fn create_notebook(
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let nb_name = required_str(args, "name")?;
    let group_id = args.get("group_id").and_then(Value::as_str);
    let site_id = args.get("site_id").and_then(Value::as_str);
    let scope = cli::build_onenote_scope_from_args(group_id, site_id)?;
    let created = graph.create_onenote_notebook(&scope, nb_name).await?;
    storage.upsert_onenote_notebooks(std::slice::from_ref(&created))?;
    Ok(json!({ "ok": true, "notebook": created }))
}

pub(super) async fn rename_notebook(graph: &GraphClient, args: &Value) -> Result<Value> {
    let drive = required_str(args, "drive_id")?;
    let item = required_str(args, "item_id")?;
    let name = required_str(args, "name")?;
    let updated = graph.rename_notebook_storage(drive, item, name).await?;
    Ok(json!({ "ok": true, "drive_item": updated }))
}

pub(super) async fn create_section(
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let notebook = required_str(args, "notebook")?;
    let sec_name = required_str(args, "name")?;
    let nb = resolver::resolve_notebook(graph, storage, notebook, false).await?;
    let created = graph
        .create_onenote_section(&nb.scope, &nb.id, sec_name)
        .await?;
    storage.upsert_onenote_sections(std::slice::from_ref(&created))?;
    Ok(json!({ "ok": true, "notebook": nb, "section": created }))
}

pub(super) async fn rename_section(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let section_id = required_str(args, "section")?;
    let name = required_str(args, "name")?;
    let section = cli::rename_onenote_section_helper(storage, graph, section_id, name).await?;
    cli::nudge_live_daemon(config, graph, crate::sync::SyncCommand::RefreshHierarchy).await;
    Ok(json!({ "ok": true, "section": section }))
}

#[cfg(windows)]
pub(super) async fn desktop_set_page_level(args: &Value) -> Result<Value> {
    let page_id = required_str(args, "page_id")?;
    let level = args
        .get("level")
        .and_then(Value::as_i64)
        .context("level must be an integer")?;
    crate::desktop::set_page_level(page_id, level).await
}

#[cfg(windows)]
pub(super) async fn desktop_rename_section(args: &Value) -> Result<Value> {
    let section_id = required_str(args, "section_id")?;
    let name = required_str(args, "name")?;
    crate::desktop::rename_section(section_id, name).await
}

pub(super) async fn create_page(
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let section = required_str(args, "section")?;
    let title = required_str(args, "title")?;
    let markdown = args.get("markdown").and_then(Value::as_str).unwrap_or("");
    let level = args
        .get("level")
        .map(|value| {
            value
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .context("level must be the integer 0 when supplied")
        })
        .transpose()?;
    crate::graph::onenote::validate_page_creation_level(level)?;
    let paths = string_array(args, "image_paths")
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let inline_images = cli::load_inline_images_from_paths(&paths)?;
    let (sec, page) = cli::create_onenote_page_helper(
        storage,
        graph,
        section,
        title,
        markdown,
        inline_images,
        level,
    )
    .await?;
    Ok(json!({ "ok": true, "section": sec, "page": page }))
}

pub(super) async fn copy_page(
    config: &AppConfig,
    graph: &GraphClient,
    args: &Value,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = required_str(args, "section")?;
    let operation_url = args
        .get("operation_url")
        .map(|value| value.as_str().context("operation_url must be a string"))
        .transpose()?;
    let wait = args
        .get("wait_seconds")
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .context("wait_seconds must be a non-negative integer")
        })
        .transpose()?
        .unwrap_or(DEFAULT_COPY_WAIT_SECONDS);
    let outcome = graph
        .copy_onenote_page(page, section, operation_url, wait)
        .await?;
    if outcome.ok {
        cli::nudge_live_daemon(
            config,
            graph,
            crate::sync::SyncCommand::RefreshSectionPages {
                section_key: outcome.destination_section_key.clone(),
            },
        )
        .await;
        if let Some(ref new_page_key) = outcome.new_page_key {
            cli::nudge_live_daemon(
                config,
                graph,
                crate::sync::SyncCommand::HydratePage {
                    page_key: new_page_key.clone(),
                },
            )
            .await;
        }
    }
    Ok(serde_json::to_value(outcome)?)
}

pub(super) async fn append_page(
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.get("section").and_then(Value::as_str);
    let markdown = required_str(args, "markdown")?;
    let compact = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let paths = string_array(args, "image_paths")
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let inline_images = cli::load_inline_images_from_paths(&paths)?;
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, page, section, false).await?;
    let updated = cli::append_onenote_page_helper(
        storage,
        graph,
        &resolved_page,
        markdown,
        &inline_images,
    )
    .await?;
    Ok(cli::write_result_json(&updated, None, None, !compact))
}

pub(super) async fn update_page(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.get("section").and_then(Value::as_str);
    let block_id = args.get("block_id").and_then(Value::as_str);
    let title = args.get("title").and_then(Value::as_str);
    let markdown = args
        .get("markdown")
        .or_else(|| args.get("body"))
        .and_then(Value::as_str);
    let text_edit = match (args.get("replace_text"), args.get("with_text")) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((
            from.as_str().context("replace_text must be a string")?,
            to.as_str().context("with_text must be a string")?,
        )),
        _ => bail!("Provide both replace_text and with_text."),
    };
    let expected_content = args
        .get("expected_content")
        .or_else(|| args.get("base_content"))
        .and_then(Value::as_str);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let compact = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, page, section, false).await?;
    let updated = cli::update_onenote_content_helper_with_guard(
        storage,
        graph,
        &resolved_page,
        title,
        markdown,
        block_id,
        text_edit,
        expected_content,
        force,
    )
    .await?;
    cli::nudge_live_daemon(
        config,
        graph,
        crate::sync::SyncCommand::HydratePage {
            page_key: updated.summary.page_key.clone(),
        },
    )
    .await;
    Ok(cli::write_result_json(&updated, block_id, None, !compact))
}

pub(super) async fn toggle_todo(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.get("section").and_then(Value::as_str);
    let block_id = args.get("block_id").and_then(Value::as_str);
    let todo_index = args
        .get("todo_index")
        .or_else(|| args.get("index"))
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let expected_content = args
        .get("expected_content")
        .or_else(|| args.get("base_content"))
        .and_then(Value::as_str);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let compact = args
        .get("compact")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let requested_completed = args
        .get("completed")
        .map(|value| value.as_bool().context("completed must be a boolean"))
        .transpose()?;
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, page, section, false).await?;
    let (updated, target_id, completed) = cli::change_onenote_todo_helper_with_guard(
        storage,
        graph,
        &resolved_page,
        block_id,
        todo_index,
        requested_completed,
        expected_content,
        force,
    )
    .await?;
    cli::nudge_live_daemon(
        config,
        graph,
        crate::sync::SyncCommand::HydratePage {
            page_key: updated.summary.page_key.clone(),
        },
    )
    .await;
    Ok(cli::write_result_json(
        &updated,
        Some(&target_id),
        Some(completed),
        !compact,
    ))
}

pub(super) async fn delete_page(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Value,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.get("section").and_then(Value::as_str);
    let confirm = args
        .get("confirm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !confirm {
        bail!("Refusing to delete OneNote page without `confirm: true`.");
    }
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, page, section, false).await?;
    let section_key = resolver::resolve_page_cached(storage, &resolved_page, None)?
        .into_option()?
        .map(|s| s.scope.make_entity_key(&s.section_id));
    let deleted = cli::delete_onenote_page_helper(storage, graph, &resolved_page).await?;
    let nudge_cmd = match section_key {
        Some(sec_key) => crate::sync::SyncCommand::RefreshSectionPages {
            section_key: sec_key,
        },
        None => crate::sync::SyncCommand::RefreshAll,
    };
    cli::nudge_live_daemon(config, graph, nudge_cmd).await;
    Ok(json!({ "ok": true, "deleted": deleted }))
}
