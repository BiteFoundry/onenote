//! Read, search, and resource-download MCP tool handlers.

use std::path::PathBuf;

use anyhow::Result;
use serde_json::{json, Value};

use crate::{cli, config::AppConfig, graph::GraphClient, storage::Storage};

use super::args::{
    parse_bounded_limit, parse_optional_string_array, project_page_fields, required_str, Args,
};

pub(super) async fn whoami(graph: &GraphClient) -> Result<Value> {
    let me = graph.get_me().await?;
    let auth_mode = graph.auth().current_tokens().await.map(|t| t.auth_mode);
    Ok(json!({ "ok": true, "user": me, "auth_mode": auth_mode }))
}

pub(super) async fn list_notebooks(
    graph: &GraphClient,
    storage: &Storage,
    raw: &Value,
    args: &Args<'_>,
) -> Result<Value> {
    let include_teams = args.optional_bool("include_teams")?.unwrap_or(false);
    let refresh = args.optional_bool("refresh")?.unwrap_or(false);
    let offline = args.optional_bool("offline")?.unwrap_or(false);
    let limit = parse_bounded_limit(args, 50)?;
    let offset = cli::parse_mcp_cursor(raw)?;
    let (all_notebooks, warnings) = cli::load_onenote_notebooks_with_warnings(
        storage,
        graph,
        include_teams,
        refresh,
        offline,
        false,
    )
    .await?;
    let (notebooks, has_more) = cli::page_slice(all_notebooks, offset, limit);
    let next = cli::next_cursor(offset, limit, Some(has_more));
    let mut out = json!({
        "ok": true,
        "notebooks": notebooks,
        "returned": notebooks.len(),
        "has_more": has_more,
        "next_cursor": next,
    });
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    if offline {
        out["cache_synced_at"] = json!(cli::notebooks_cache_synced_at(storage));
    }
    Ok(out)
}

pub(super) async fn list_sections(
    graph: &GraphClient,
    storage: &Storage,
    raw: &Value,
    args: &Args<'_>,
) -> Result<Value> {
    let notebook = args.optional_str("notebook")?;
    let refresh = args.optional_bool("refresh")?.unwrap_or(false);
    let offline = args.optional_bool("offline")?.unwrap_or(false);
    let limit = parse_bounded_limit(args, 50)?;
    let offset = cli::parse_mcp_cursor(raw)?;
    let (nb, all_sections, warnings) = cli::load_onenote_sections_with_warnings(
        storage,
        graph,
        notebook.as_deref(),
        refresh,
        offline,
        false,
    )
    .await?;
    let (sections, has_more) = cli::page_slice(all_sections, offset, limit);
    let next = cli::next_cursor(offset, limit, Some(has_more));
    let mut out = json!({
        "ok": true,
        "notebook": nb,
        "sections": sections,
        "returned": sections.len(),
        "has_more": has_more,
        "next_cursor": next,
    });
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    if offline {
        out["cache_synced_at"] = json!(cli::sections_cache_synced_at(storage, nb.as_ref()));
    }
    Ok(out)
}

pub(super) async fn list_pages(
    graph: &GraphClient,
    storage: &Storage,
    raw: &Value,
    args: &Args<'_>,
) -> Result<Value> {
    let section = required_str(args, "section")?;
    let limit = parse_bounded_limit(args, 50)?;
    let offset = cli::parse_mcp_cursor(raw)?;
    let refresh = args.optional_bool("refresh")?.unwrap_or(false);
    let offline = args.optional_bool("offline")?.unwrap_or(false);
    let (sec, pages, has_more) = cli::list_onenote_pages_with_cache(
        storage, graph, &section, limit, offset, refresh, offline, false,
    )
    .await?;
    let next = cli::next_cursor(offset, limit, has_more);
    let mut out = json!({
        "ok": true,
        "section": sec,
        "pages": pages,
        "returned": pages.len(),
        "has_more": has_more,
        "next_cursor": next,
    });
    if offline {
        out["cache_synced_at"] = json!(cli::pages_cache_synced_at(storage, &sec.section_key));
    }
    Ok(out)
}

pub(super) async fn get_page(
    graph: &GraphClient,
    storage: &Storage,
    raw: &Value,
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let section = args.optional_str("section")?;
    let offline = args.optional_bool("offline")?.unwrap_or(false);
    let fields = parse_optional_string_array(raw, "fields")?;
    let resolved_page =
        cli::resolve_page_query_in_section(storage, graph, &page, section.as_deref(), offline)
            .await?;
    let detail = cli::load_onenote_page_detail(storage, graph, &resolved_page, offline).await?;
    let page_json = match fields {
        Some(ref selected) if !selected.is_empty() => project_page_fields(&detail, selected),
        _ => {
            let compact = args.optional_bool("compact")?.unwrap_or(true);
            cli::page_content_json(&detail, compact, cli::PageSurface::Mcp)
        }
    };
    Ok(json!({
        "ok": true,
        "page": page_json,
    }))
}

pub(super) async fn search_pages(
    graph: &GraphClient,
    storage: &Storage,
    raw: &Value,
    args: &Args<'_>,
) -> Result<Value> {
    let query = required_str(args, "query")?;
    let section = args.optional_str("section")?;
    let refresh = args.optional_bool("refresh")?.unwrap_or(false);
    let limit = parse_bounded_limit(args, 30)?;
    let offset = cli::parse_mcp_cursor(raw)?;
    let (hits, has_more) = cli::search_onenote_with_offset(
        storage,
        graph,
        &query,
        section.as_deref(),
        refresh,
        limit,
        offset,
    )
    .await?;
    let (pages, pages_with_body) = storage.count_onenote_pages()?;
    let next = cli::next_cursor(offset, limit, has_more);
    Ok(json!({
        "ok": true,
        "query": query,
        "hits": hits,
        "returned": hits.len(),
        "has_more": has_more,
        "next_cursor": next,
        "cache": {
            "pages": pages,
            "pages_with_body": pages_with_body,
        },
    }))
}

pub(super) async fn download_resource(
    config: &AppConfig,
    graph: &GraphClient,
    storage: &Storage,
    args: &Args<'_>,
) -> Result<Value> {
    let page = required_str(args, "page")?;
    let index = args.optional_usize("index")?;
    let out_dir = args.optional_str("out_dir")?.map(PathBuf::from);
    let (_detail, _idx, downloaded) = cli::download_onenote_resource_helper(
        config,
        storage,
        graph,
        &page,
        index,
        out_dir.as_deref(),
    )
    .await?;
    Ok(serde_json::to_value(downloaded)?)
}
