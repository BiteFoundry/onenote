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

use super::args::{required_str, string_array, Args};

pub(super) async fn create_notebook(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let nb_name = required_str(args, "name")?;
    let scope_arg = |key| -> Result<Option<&str>> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(id)) => Ok(Some(id.as_str())),
            _ => bail!("'{key}' must be a string"),
        }
    };
    let scope = cli::build_onenote_scope_from_args(scope_arg("group_id")?, scope_arg("site_id")?)?;
    let created = graph.create_onenote_notebook(&scope, &nb_name).await?;
    let mut out = json!({ "ok": true, "notebook": created });
    if let Err(err) = storage.upsert_onenote_notebooks(std::slice::from_ref(&created)) {
        out["warnings"] = json!([cli::created_but_not_cached(&err)]);
    }
    Ok(out)
}

pub(super) async fn rename_notebook(graph: &GraphClient, args: &Args<'_>) -> Result<Value> {
    let drive = required_str(args, "drive_id")?;
    let item = required_str(args, "item_id")?;
    let name = required_str(args, "name")?;
    let updated = graph.rename_notebook_storage(&drive, &item, &name).await?;
    Ok(json!({ "ok": true, "drive_item": updated }))
}

pub(super) async fn create_section(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let notebook = required_str(args, "notebook")?;
    let sec_name = required_str(args, "name")?;
    let nb = resolver::resolve_notebook(graph, storage, &notebook, false).await?;
    let created = graph
        .create_onenote_section(&nb.scope, &nb.id, &sec_name)
        .await?;
    let mut out = json!({ "ok": true, "notebook": nb, "section": created });
    if let Err(err) = storage.upsert_onenote_sections(std::slice::from_ref(&created)) {
        out["warnings"] = json!([cli::created_but_not_cached(&err)]);
    }
    Ok(out)
}

pub(super) async fn rename_section(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let section_id = required_str(args, "section")?;
    let name = required_str(args, "name")?;
    let section = cli::rename_onenote_section_helper(storage, graph, &section_id, &name).await?;
    cli::nudge_live_daemon(config, graph, crate::sync::SyncCommand::RefreshHierarchy).await;
    Ok(json!({ "ok": true, "section": section }))
}

#[cfg(windows)]
pub(super) async fn desktop_set_page_level(args: &Args<'_>) -> Result<Value> {
    let page_id = required_str(args, "page_id")?;
    let level = args
        .optional_i64("level")?
        .context("level must be an integer")?;
    crate::desktop::set_page_level(&page_id, level).await
}

#[cfg(windows)]
pub(super) async fn desktop_rename_section(args: &Args<'_>) -> Result<Value> {
    let section_id = required_str(args, "section_id")?;
    let name = required_str(args, "name")?;
    crate::desktop::rename_section(&section_id, &name).await
}

pub(super) async fn create_page(
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let section = required_str(args, "section")?;
    let title = required_str(args, "title")?;
    let markdown = args.optional_text("markdown")?.unwrap_or_default();
    let level = args
        .get("level")
        .filter(|v| !v.is_null())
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
        &section,
        &title,
        &markdown,
        inline_images,
        level,
    )
    .await?;
    Ok(json!({ "ok": true, "section": sec, "page": page }))
}

pub(super) async fn copy_page(
    config: &AppConfig,
    graph: &GraphClient,
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = required_str(args, "section")?;
    let operation_url = args
        .get("operation_url")
        .filter(|v| !v.is_null())
        .map(|value| value.as_str().context("operation_url must be a string"))
        .transpose()?;
    let wait = args
        .get("wait_seconds")
        .filter(|v| !v.is_null())
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .context("wait_seconds must be a non-negative integer")
        })
        .transpose()?
        .unwrap_or(DEFAULT_COPY_WAIT_SECONDS);
    let outcome = graph
        .copy_onenote_page(&page, &section, operation_url, wait)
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
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.optional_str("section")?;
    let markdown = args.required_text("markdown")?;
    let compact = args.optional_bool("compact")?.unwrap_or(true);
    let paths = string_array(args, "image_paths")
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let inline_images = cli::load_inline_images_from_paths(&paths)?;
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, &page, section.as_deref(), false)
            .await?;
    let updated =
        cli::append_onenote_page_helper(storage, graph, &resolved_page, &markdown, &inline_images)
            .await?;
    Ok(cli::write_result_json(&updated, None, None, !compact))
}

pub(super) async fn update_page(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.optional_str("section")?;
    let block_id = args.optional_str("block_id")?;
    let title = args.optional_str("title")?;
    let markdown = match args.optional_text("markdown")? {
        Some(m) => Some(m),
        None => args.optional_text("body")?,
    };
    let text_edit = match (args.get("replace_text"), args.get("with_text")) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((
            from.as_str().context("replace_text must be a string")?,
            to.as_str().context("with_text must be a string")?,
        )),
        _ => bail!("Provide both replace_text and with_text."),
    };
    let expected_content = match args.optional_text("expected_content")? {
        Some(c) => Some(c),
        None => args.optional_text("base_content")?,
    };
    let force = args.optional_bool("force")?.unwrap_or(false);
    let compact = args.optional_bool("compact")?.unwrap_or(true);
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, &page, section.as_deref(), false)
            .await?;
    let updated = cli::update_onenote_content_helper_with_guard(
        storage,
        graph,
        &resolved_page,
        title.as_deref(),
        markdown.as_deref(),
        block_id.as_deref(),
        text_edit,
        expected_content.as_deref(),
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
        block_id.as_deref(),
        None,
        !compact,
    ))
}

pub(super) async fn toggle_todo(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.optional_str("section")?;
    let block_id = args.optional_str("block_id")?;
    let todo_index = match args.optional_usize("todo_index")? {
        Some(idx) => Some(idx),
        None => args.optional_usize("index")?,
    };
    let expected_content = match args.optional_text("expected_content")? {
        Some(c) => Some(c),
        None => args.optional_text("base_content")?,
    };
    let force = args.optional_bool("force")?.unwrap_or(false);
    let compact = args.optional_bool("compact")?.unwrap_or(true);
    let requested_completed = args.optional_bool("completed")?;
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, &page, section.as_deref(), false)
            .await?;
    let (updated, target_id, completed) = cli::change_onenote_todo_helper_with_guard(
        storage,
        graph,
        &resolved_page,
        block_id.as_deref(),
        todo_index,
        requested_completed,
        expected_content.as_deref(),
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
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.optional_str("section")?;
    if args.required_true("confirm").is_err() {
        bail!("Refusing to delete OneNote page without `confirm: true`.");
    }
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, &page, section.as_deref(), false)
            .await?;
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
