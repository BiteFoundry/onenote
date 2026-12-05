//! HTTP handlers for pages, page mutations, to-dos, and resource downloads.

use std::{path::PathBuf, sync::Arc};

use axum::{
    extract::{Path as AxumPath, Query, State},
    Json,
};
use serde_json::{json, Value};

use crate::{cli, resolver};

use super::{
    onenote_api_error,
    types::{
        AppendPageBody, CreatePageBody, DeletePageQuery, DownloadResourceBody,
        DownloadResourceByBody, GetPageQuery, PagesQuery, PatchPageBody, ToggleTodoBody,
    },
    AppState, RouteError,
};

pub(super) async fn list_pages(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PagesQuery>,
) -> Result<Json<Value>, RouteError> {
    let offset = match query.cursor.as_deref().map(str::trim) {
        None | Some("") => 0,
        Some(raw) => raw.parse::<usize>().map_err(|_| {
            RouteError::bad_request(
                "Invalid cursor: pass the next_cursor value from the previous response.",
            )
        })?,
    };
    let (section, pages, has_more) = cli::list_onenote_pages_with_cache(
        &state.storage,
        &state.graph,
        &query.section,
        query.limit,
        offset,
        query.refresh,
        query.offline,
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    Ok(Json(json!({
        "ok": true,
        "section": section,
        "pages": pages,
        "returned": pages.len(),
        "has_more": has_more,
        "next_cursor": cli::next_cursor(offset, query.limit, has_more),
    })))
}

pub(super) async fn create_page(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreatePageBody>,
) -> Result<Json<Value>, RouteError> {
    if body.title.trim().is_empty() {
        return Err(RouteError::bad_request("Page title is required."));
    }
    crate::graph::onenote::validate_page_creation_level(body.level)
        .map_err(|err| RouteError::bad_request(err.to_string()))?;
    let paths: Vec<PathBuf> = body.image_paths.iter().map(PathBuf::from).collect();
    let inline_images =
        tokio::task::spawn_blocking(move || cli::load_inline_images_from_paths(&paths))
            .await
            .map_err(|err| RouteError::internal(format!("Failed to load inline images: {err}")))?
            .map_err(onenote_api_error)?;
    let (section, page) = cli::create_onenote_page_helper(
        &state.storage,
        &state.graph,
        &body.section,
        &body.title,
        &body.markdown,
        inline_images,
        body.level,
    )
    .await
    .map_err(onenote_api_error)?;
    Ok(Json(json!({
        "ok": true,
        "section": section,
        "page": page,
    })))
}

pub(super) async fn get_page(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Query(query): Query<GetPageQuery>,
) -> Result<Json<Value>, RouteError> {
    let resolved = cli::resolve_page_query_in_section(
        &state.storage,
        &state.graph,
        &page_key,
        query.section.as_deref(),
        query.offline,
    )
    .await
    .map_err(onenote_api_error)?;
    let page =
        cli::load_onenote_page_detail(&state.storage, &state.graph, &resolved, query.offline)
            .await
            .map_err(onenote_api_error)?;
    Ok(Json(json!({ "ok": true, "page": page })))
}

pub(super) async fn patch_page(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Json(body): Json<PatchPageBody>,
) -> Result<Json<Value>, RouteError> {
    let text_edit = match (body.replace_text.as_deref(), body.with_text.as_deref()) {
        (None, None) => None,
        (Some(from), Some(to)) => Some((from, to)),
        _ => {
            return Err(RouteError::bad_request(
                "Provide both replace_text and with_text.",
            ))
        }
    };
    let target_page = cli::resolve_page_query_in_section(
        &state.storage,
        &state.graph,
        &page_key,
        body.section.as_deref(),
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let updated = cli::update_onenote_content_helper_with_guard(
        &state.storage,
        &state.graph,
        &target_page,
        body.title.as_deref(),
        body.markdown.as_deref(),
        body.block_id.as_deref(),
        text_edit,
        body.expected_content.as_deref(),
        body.force,
    )
    .await
    .map_err(onenote_api_error)?;
    cli::nudge_live_daemon(
        &state.config,
        &state.graph,
        crate::sync::SyncCommand::HydratePage {
            page_key: updated.summary.page_key.clone(),
        },
    )
    .await;
    if !updated.summary.section_id.trim().is_empty() {
        cli::nudge_live_daemon(
            &state.config,
            &state.graph,
            crate::sync::SyncCommand::RefreshSectionPages {
                section_key: updated
                    .summary
                    .scope
                    .make_entity_key(&updated.summary.section_id),
            },
        )
        .await;
    }
    Ok(Json(json!({ "ok": true, "page": updated })))
}

pub(super) async fn delete_page(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Query(query): Query<DeletePageQuery>,
) -> Result<Json<Value>, RouteError> {
    let target_page = cli::resolve_page_query_in_section(
        &state.storage,
        &state.graph,
        &page_key,
        query.section.as_deref(),
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let target_for_resolve = target_page.clone();
    let section_key = state
        .storage
        .blocking(move |s| {
            resolver::resolve_page_cached(s, &target_for_resolve, None)
                .and_then(resolver::PageResolution::into_option)
        })
        .await
        .map_err(onenote_api_error)?
        .map(|s| s.scope.make_entity_key(&s.section_id));
    let deleted = cli::delete_onenote_page_helper(&state.storage, &state.graph, &target_page)
        .await
        .map_err(onenote_api_error)?;
    let nudge_cmd = match section_key {
        Some(sec_key) => crate::sync::SyncCommand::RefreshSectionPages {
            section_key: sec_key,
        },
        None => crate::sync::SyncCommand::RefreshAll,
    };
    cli::nudge_live_daemon(&state.config, &state.graph, nudge_cmd).await;
    Ok(Json(json!({ "ok": true, "deleted": deleted })))
}

pub(super) async fn append_page(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Json(body): Json<AppendPageBody>,
) -> Result<Json<Value>, RouteError> {
    if body.image_paths.is_some() && body.images.is_some() {
        return Err(RouteError::bad_request(
            "Cannot specify both 'image_paths' and 'images'; provide only one.",
        ));
    }
    let raw_image_paths = body.image_paths.or(body.images).unwrap_or_default();
    let paths: Vec<PathBuf> = raw_image_paths.iter().map(PathBuf::from).collect();
    let inline_images =
        tokio::task::spawn_blocking(move || cli::load_inline_images_from_paths(&paths))
            .await
            .map_err(|err| RouteError::internal(format!("Failed to load inline images: {err}")))?
            .map_err(onenote_api_error)?;
    let target_page = cli::resolve_page_query_in_section(
        &state.storage,
        &state.graph,
        &page_key,
        body.section.as_deref(),
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let updated = cli::append_onenote_page_helper(
        &state.storage,
        &state.graph,
        &target_page,
        &body.markdown,
        &inline_images,
    )
    .await
    .map_err(onenote_api_error)?;
    cli::nudge_live_daemon(
        &state.config,
        &state.graph,
        crate::sync::SyncCommand::HydratePage {
            page_key: updated.summary.page_key.clone(),
        },
    )
    .await;
    Ok(Json(json!({ "ok": true, "page": updated })))
}

pub(super) async fn toggle_todo(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Json(body): Json<ToggleTodoBody>,
) -> Result<Json<Value>, RouteError> {
    let target_page = cli::resolve_page_query_in_section(
        &state.storage,
        &state.graph,
        &page_key,
        body.section.as_deref(),
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let (updated, block_id, completed) = cli::change_onenote_todo_helper_with_guard(
        &state.storage,
        &state.graph,
        &target_page,
        body.block_id.as_deref(),
        body.index,
        body.completed,
        body.expected_content.as_deref(),
        body.force,
    )
    .await
    .map_err(onenote_api_error)?;
    cli::nudge_live_daemon(
        &state.config,
        &state.graph,
        crate::sync::SyncCommand::HydratePage {
            page_key: updated.summary.page_key.clone(),
        },
    )
    .await;
    Ok(Json(json!({
        "ok": true,
        "page_key": updated.summary.page_key,
        "block_id": block_id,
        "completed": completed,
        "page": updated,
    })))
}

fn resolve_out_dir_alias(
    out_dir: Option<String>,
    out: Option<String>,
) -> Result<Option<PathBuf>, RouteError> {
    if out_dir.is_some() && out.is_some() {
        return Err(RouteError::bad_request(
            "Cannot specify both 'out_dir' and 'out'; provide only one.",
        ));
    }
    Ok(out_dir
        .or(out)
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from))
}

pub(super) async fn download_resource(
    State(state): State<Arc<AppState>>,
    AxumPath(page_key): AxumPath<String>,
    Json(body): Json<DownloadResourceBody>,
) -> Result<Json<Value>, RouteError> {
    let out_dir = resolve_out_dir_alias(body.out_dir, body.out)?;
    let (_detail, _idx, downloaded) = cli::download_onenote_resource_helper_with_options(
        &state.config,
        &state.storage,
        &state.graph,
        &page_key,
        body.section.as_deref(),
        body.index,
        body.url.as_deref(),
        out_dir.as_deref(),
    )
    .await
    .map_err(onenote_api_error)?;
    Ok(Json(
        serde_json::to_value(downloaded).unwrap_or_else(|_| json!({ "ok": true })),
    ))
}

pub(super) async fn download_resource_by_body(
    State(state): State<Arc<AppState>>,
    Json(body): Json<DownloadResourceByBody>,
) -> Result<Json<Value>, RouteError> {
    if body.page.trim().is_empty() {
        return Err(RouteError::bad_request("Page ID or title is required."));
    }
    let out_dir = resolve_out_dir_alias(body.out_dir, body.out)?;
    let (_detail, _idx, downloaded) = cli::download_onenote_resource_helper_with_options(
        &state.config,
        &state.storage,
        &state.graph,
        &body.page,
        body.section.as_deref(),
        body.index,
        body.url.as_deref(),
        out_dir.as_deref(),
    )
    .await
    .map_err(onenote_api_error)?;
    Ok(Json(
        serde_json::to_value(downloaded).unwrap_or_else(|_| json!({ "ok": true })),
    ))
}
