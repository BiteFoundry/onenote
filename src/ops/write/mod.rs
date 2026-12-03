//! Shared OneNote mutation, conflict-guarded edit, resource, and search helpers (CLI / HTTP / MCP).

mod guarded;
mod resources_search;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::{
    graph::{media, GraphClient},
    models::{
        split_onenote_entity_key, InlineImageUpload, OnenotePageDetail, OnenotePageSummary,
        OnenoteSection, OutgoingOnenotePage,
    },
    resolver,
    storage::Storage,
};

use super::read::{
    list_onenote_pages_with_cache, load_onenote_page_detail, resolve_onenote_section_query,
};

pub use guarded::{
    change_onenote_todo_helper_with_guard, toggle_onenote_todo_guarded, toggle_onenote_todo_helper,
    toggle_onenote_todo_helper_with_guard, update_onenote_content_helper_with_guard,
    update_onenote_page_guarded, update_onenote_page_helper, update_onenote_page_helper_with_guard,
    GuardedTodoResult, GuardedUpdateResult,
};
pub use resources_search::{
    download_onenote_resource_helper, download_onenote_resource_helper_with_options,
    search_onenote_helper, search_onenote_with_offset, select_onenote_resource,
    select_onenote_resource_by_index_or_url,
};

pub fn load_inline_images_from_paths(paths: &[PathBuf]) -> Result<Vec<InlineImageUpload>> {
    let mut out = Vec::with_capacity(paths.len());
    for (idx, path) in paths.iter().enumerate() {
        let bytes = std::fs::read(path)
            .with_context(|| format!("Failed to read image file: {}", path.display()))?;
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("image.png")
            .to_string();
        let content_type = media::guess_mime_type(path).to_string();
        let part_id = format!("img{}", idx + 1);
        out.push(InlineImageUpload {
            temp_id: part_id,
            mime_type: content_type,
            bytes,
            file_name: Some(file_name),
        });
    }
    Ok(out)
}

pub async fn create_onenote_page_helper(
    storage: &Storage,
    graph: &GraphClient,
    section_query: &str,
    title: &str,
    markdown_body: &str,
    inline_images: Vec<InlineImageUpload>,
    level: Option<i32>,
) -> Result<(OnenoteSection, OnenotePageSummary)> {
    let sec = resolve_onenote_section_query(storage, graph, section_query, false).await?;
    let outgoing = OutgoingOnenotePage {
        title: title.trim().to_string(),
        markdown_body: markdown_body.to_string(),
        inline_images,
        level,
    };
    let created = graph
        .create_onenote_page(&sec.scope, &sec.id, &outgoing)
        .await?;
    storage.upsert_onenote_pages(std::slice::from_ref(&created))?;
    Ok((sec, created))
}

pub async fn rename_onenote_section_helper(
    storage: &Storage,
    graph: &GraphClient,
    section_key: &str,
    name: &str,
) -> Result<OnenoteSection> {
    let trimmed = section_key.trim();
    let (scope, id) = split_onenote_entity_key(trimmed)?;
    let section = match graph.rename_onenote_section(&scope, &id, name).await {
        Ok(section) => section,
        Err(err) if crate::graph::onenote::is_not_found_error(&err) => {
            return Err(err.context(format!(
                "OneNote section not found: '{trimmed}'. rename-section takes a section ID or scoped key from 'onenote sections --json'."
            )));
        }
        Err(err) => return Err(err),
    };
    storage.upsert_onenote_sections(std::slice::from_ref(&section))?;
    Ok(section)
}

pub async fn append_onenote_page_helper(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    markdown: &str,
    inline_images: &[InlineImageUpload],
) -> Result<OnenotePageDetail> {
    let q = page_query.trim();
    if q.is_empty() {
        bail!("Page ID or title is empty.");
    }
    let cached_detail = if let Some(detail) = storage.get_onenote_page_detail(q)? {
        Some(detail)
    } else if let Some(summary) = resolver::resolve_page_cached(storage, q, None)?.into_option()? {
        storage.get_onenote_page_detail(&summary.page_key)?
    } else {
        None
    };

    let (mut detail, used_cache) = match cached_detail {
        Some(detail) => (detail, true),
        None => (
            load_onenote_page_detail(storage, graph, q, false).await?,
            false,
        ),
    };

    if let Err(err) = graph
        .append_onenote_page_markdown(
            &detail.summary.scope,
            &detail.summary.id,
            detail.primary_div_id.as_deref(),
            markdown,
            inline_images,
        )
        .await
    {
        let can_retry_stale_target = used_cache
            && matches!(
                crate::graph::client::graph_http_status(&err),
                Some(400 | 404 | 410)
            );
        if can_retry_stale_target {
            detail = load_onenote_page_detail(storage, graph, q, false).await?;
            graph
                .append_onenote_page_markdown(
                    &detail.summary.scope,
                    &detail.summary.id,
                    detail.primary_div_id.as_deref(),
                    markdown,
                    inline_images,
                )
                .await?;
        } else {
            return Err(err);
        }
    }

    let updated = graph
        .get_onenote_page_detail(
            &detail.summary.scope,
            &detail.summary.id,
            Some(detail.summary.clone()),
        )
        .await?;
    storage.upsert_onenote_page_detail(&updated)?;
    Ok(updated)
}

pub async fn delete_onenote_page_helper(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
) -> Result<String> {
    let q = page_query.trim();
    if q.is_empty() {
        bail!("Page ID or title is empty.");
    }
    let cached = resolver::resolve_page_cached(storage, q, None)?.into_option()?;
    let was_cached = cached.is_some();
    let (scope, raw_id, page_key) = match cached {
        Some(s) => (s.scope, s.id, s.page_key),
        None => {
            let (s, id) = split_onenote_entity_key(q)?;
            let key = s.make_entity_key(&id);
            (s, id, key)
        }
    };
    if let Err(err) = graph.delete_onenote_page(&scope, &raw_id).await {
        if !was_cached && crate::graph::onenote::is_not_found_error(&err) {
            return Err(err.context(format!(
                "OneNote page not found: '{q}' is neither a cached title nor a page ID. Pass a page key from 'onenote pages SECTION --json', or add --section to look the title up in one section."
            )));
        }
        return Err(err);
    }
    let _ = storage.delete_onenote_page(&page_key);
    Ok(page_key)
}

/// Pages read from Graph when a title is looked up inside one section
/// (well above the per-section cap used by sync).
const PAGE_TITLE_LOOKUP_LIMIT: usize = 5_000;

pub async fn resolve_page_query_in_section(
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    section_query: Option<&str>,
    offline: bool,
) -> Result<String> {
    let q = page_query.trim();
    if q.is_empty() {
        bail!("Page ID or title is empty.");
    }
    let Some(sec_q) = section_query.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(q.to_string());
    };
    let sec = resolve_onenote_section_query(storage, graph, sec_q, offline).await?;
    match resolver::resolve_page_cached(storage, q, Some(&sec.section_key))? {
        resolver::PageResolution::Found(p) => return Ok(p.page_key),
        resolver::PageResolution::Ambiguous { message, .. } => bail!("{message}"),
        resolver::PageResolution::NotFound => {}
    }
    if offline {
        bail!(
            "OneNote page '{q}' not found in section '{}' offline cache.",
            sec.display_name
        );
    }
    let (_sec, pages, has_more) = list_onenote_pages_with_cache(
        storage,
        graph,
        &sec.section_key,
        PAGE_TITLE_LOOKUP_LIMIT,
        0,
        false,
        false,
        false,
    )
    .await?;
    match resolver::resolve_page_in_slice(&pages, q)? {
        resolver::PageResolution::Found(p) => Ok(p.page_key),
        resolver::PageResolution::Ambiguous { message, .. } => bail!("{message}"),
        resolver::PageResolution::NotFound if has_more == Some(true) => bail!(
            "OneNote page '{q}' not found in the first {PAGE_TITLE_LOOKUP_LIMIT} pages of section '{}'. The section has more pages; pass a page key from 'onenote pages SECTION --json' instead of a title.",
            sec.display_name
        ),
        resolver::PageResolution::NotFound => bail!(
            "OneNote page '{q}' not found in section '{}'.",
            sec.display_name
        ),
    }
}
