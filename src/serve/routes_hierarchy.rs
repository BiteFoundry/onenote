//! HTTP handlers for notebooks, sections, and search.

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::{json, Value};

use crate::{cli, resolver};

use super::{
    onenote_api_error,
    types::{CreateNotebookBody, CreateSectionBody, NotebooksQuery, SearchQuery, SectionsQuery},
    AppState, RouteError,
};

pub(super) async fn list_notebooks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<NotebooksQuery>,
) -> Result<Json<Value>, RouteError> {
    let (notebooks, warnings) = cli::load_onenote_notebooks_with_warnings(
        &state.storage,
        &state.graph,
        query.include_teams,
        query.refresh,
        query.offline,
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let mut out = json!({ "ok": true, "notebooks": notebooks });
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    Ok(Json(out))
}

pub(super) async fn create_notebook(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateNotebookBody>,
) -> Result<Json<Value>, RouteError> {
    if body.name.trim().is_empty() {
        return Err(RouteError::bad_request("Notebook name is required."));
    }
    let scope =
        cli::build_onenote_scope_from_args(body.group_id.as_deref(), body.site_id.as_deref())
            .map_err(onenote_api_error)?;
    let created = state
        .graph
        .create_onenote_notebook(&scope, body.name.trim())
        .await
        .map_err(onenote_api_error)?;
    let created_for_db = created.clone();
    let cached = state
        .storage
        .blocking(move |s| s.upsert_onenote_notebooks(std::slice::from_ref(&created_for_db)))
        .await;
    let mut out = json!({ "ok": true, "notebook": created });
    if let Err(err) = cached {
        out["warnings"] = json!([cli::created_but_not_cached(&err)]);
    }
    Ok(Json(out))
}

pub(super) async fn list_sections(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SectionsQuery>,
) -> Result<Json<Value>, RouteError> {
    let (notebook, sections, warnings) = cli::load_onenote_sections_with_warnings(
        &state.storage,
        &state.graph,
        query.notebook.as_deref(),
        query.refresh,
        query.offline,
        false,
    )
    .await
    .map_err(onenote_api_error)?;
    let mut out = json!({ "ok": true, "notebook": notebook, "sections": sections });
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    Ok(Json(out))
}

pub(super) async fn create_section(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateSectionBody>,
) -> Result<Json<Value>, RouteError> {
    if body.name.trim().is_empty() {
        return Err(RouteError::bad_request("Section name is required."));
    }
    let nb = resolver::resolve_notebook(&state.graph, &state.storage, &body.notebook, false)
        .await
        .map_err(onenote_api_error)?;
    let created = state
        .graph
        .create_onenote_section(&nb.scope, &nb.id, body.name.trim())
        .await
        .map_err(onenote_api_error)?;
    let created_for_db = created.clone();
    let cached = state
        .storage
        .blocking(move |s| s.upsert_onenote_sections(std::slice::from_ref(&created_for_db)))
        .await;
    let mut out = json!({ "ok": true, "notebook": nb, "section": created });
    if let Err(err) = cached {
        out["warnings"] = json!([cli::created_but_not_cached(&err)]);
    }
    Ok(Json(out))
}

pub(super) async fn search_pages(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Value>, RouteError> {
    let hits = cli::search_onenote_helper(
        &state.storage,
        &state.graph,
        &query.q,
        query.section.as_deref(),
        query.refresh,
        query.limit,
    )
    .await
    .map_err(onenote_api_error)?;
    Ok(Json(json!({
        "ok": true,
        "query": query.q,
        "hits": hits,
    })))
}
