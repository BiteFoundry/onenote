use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::{
    config::AppConfig,
    graph::GraphClient,
    models::{DownloadedResource, OnenotePageDetail, OnenoteResource, OnenoteSearchHit},
    storage::Storage,
    sync,
};

use super::super::read::{load_onenote_page_detail, resolve_onenote_section_query};
use super::resolve_page_query_in_section;

/// Scoped keys of cached sections matching a plain `--section` name filter:
/// raw section ID equality or a case-insensitive name substring. Lowercasing
/// stays in Rust because SQLite's `LOWER` only folds ASCII.
fn section_keys_matching_name(storage: &Storage, sec_q: &str) -> Result<Vec<String>> {
    let needle = sec_q.to_lowercase();
    let matches = |id: &str, name: Option<&str>| {
        id == sec_q || name.is_some_and(|n| n.to_lowercase().contains(&needle))
    };
    let mut known = std::collections::HashSet::new();
    let mut keys = std::collections::BTreeSet::new();
    for sec in storage.list_onenote_sections(None)? {
        if matches(&sec.id, Some(&sec.display_name)) {
            keys.insert(sec.section_key.clone());
        }
        known.insert(sec.section_key);
    }
    // Fallback for cached pages whose section row is missing from the sections table.
    for (section_key, section_id, section_name) in storage.list_onenote_page_section_refs()? {
        if !known.contains(&section_key) && matches(&section_id, section_name.as_deref()) {
            keys.insert(section_key);
        }
    }
    Ok(keys.into_iter().collect())
}

pub fn select_onenote_resource(
    detail: &OnenotePageDetail,
    index: Option<usize>,
    prefer_image: bool,
) -> Result<(usize, &OnenoteResource)> {
    if detail.resources.is_empty() {
        bail!(
            "Page '{}' has no embedded images or file resources.",
            detail.summary.title
        );
    }
    if let Some(idx) = index {
        let res = detail.resources.get(idx).with_context(|| {
            format!(
                "Resource index {idx} out of range (page has {} resource(s)).",
                detail.resources.len()
            )
        })?;
        return Ok((idx, res));
    }
    if prefer_image {
        if let Some((idx, res)) = detail
            .resources
            .iter()
            .enumerate()
            .find(|(_, r)| r.is_image)
        {
            return Ok((idx, res));
        }
    }
    Ok((0, &detail.resources[0]))
}

pub fn select_onenote_resource_by_index_or_url<'a>(
    detail: &'a OnenotePageDetail,
    index: Option<usize>,
    url: Option<&str>,
    prefer_image: bool,
) -> Result<(usize, &'a OnenoteResource)> {
    let trimmed_url = url.map(str::trim).filter(|s| !s.is_empty());
    if let Some(u) = trimmed_url {
        if detail.resources.is_empty() {
            bail!(
                "Resource URL '{u}' not found on page '{}' (page has no embedded resources).",
                detail.summary.title
            );
        }
        let matches: Vec<(usize, &'a OnenoteResource)> = detail
            .resources
            .iter()
            .enumerate()
            .filter(|(_, r)| r.resource_url == u || r.fullres_url.as_deref() == Some(u))
            .collect();
        if matches.is_empty() {
            bail!(
                "Resource URL '{u}' not found on page '{}'.",
                detail.summary.title
            );
        }
        if let Some(idx) = index {
            if let Some(&(matched_idx, res)) = matches.iter().find(|(i, _)| *i == idx) {
                return Ok((matched_idx, res));
            }
            if idx >= detail.resources.len() {
                bail!(
                    "Resource index {idx} out of range (page has {} resource(s)).",
                    detail.resources.len()
                );
            }
            bail!(
                "Resource index {idx} does not match requested url '{u}' on page '{}'.",
                detail.summary.title
            );
        }
        return Ok(matches[0]);
    }
    select_onenote_resource(detail, index, prefer_image)
}

pub async fn download_onenote_resource_helper(
    cfg: &AppConfig,
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    index: Option<usize>,
    out_dir: Option<&Path>,
) -> Result<(OnenotePageDetail, usize, DownloadedResource)> {
    download_onenote_resource_helper_with_options(
        cfg, storage, graph, page_query, None, index, None, out_dir,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn download_onenote_resource_helper_with_options(
    cfg: &AppConfig,
    storage: &Storage,
    graph: &GraphClient,
    page_query: &str,
    section_query: Option<&str>,
    index: Option<usize>,
    url: Option<&str>,
    out_dir: Option<&Path>,
) -> Result<(OnenotePageDetail, usize, DownloadedResource)> {
    let resolved_page =
        resolve_page_query_in_section(storage, graph, page_query, section_query, false).await?;
    let detail = load_onenote_page_detail(storage, graph, &resolved_page, false).await?;
    let (resolved_idx, res) = select_onenote_resource_by_index_or_url(&detail, index, url, false)?;
    let dest_dir = out_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.resolved_download_dir());
    let downloaded = graph.download_onenote_resource(res, &dest_dir).await?;
    Ok((detail, resolved_idx, downloaded))
}

pub async fn search_onenote_helper(
    storage: &Storage,
    graph: &GraphClient,
    query: &str,
    section_filter: Option<&str>,
    refresh: bool,
    limit: usize,
) -> Result<Vec<OnenoteSearchHit>> {
    let (hits, _has_more) =
        search_onenote_with_offset(storage, graph, query, section_filter, refresh, limit, 0)
            .await?;
    Ok(hits)
}

pub async fn search_onenote_with_offset(
    storage: &Storage,
    graph: &GraphClient,
    query: &str,
    section_filter: Option<&str>,
    refresh: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<OnenoteSearchHit>, Option<bool>)> {
    if refresh {
        let _ = sync::bootstrap_onenote(graph, storage).await?;
    }
    if limit == 0 {
        return Ok((Vec::new(), None));
    }
    let sec_filter = section_filter.map(str::trim).filter(|s| !s.is_empty());
    let end = offset.saturating_add(limit);
    let want = end.saturating_add(1);
    let query_owned = query.to_string();
    let raw = match sec_filter {
        None => {
            storage
                .blocking(move |s| s.search_onenote_pages(&query_owned, None, want))
                .await?
        }
        Some(sec_q) if sec_q.contains('|') => {
            let sec_owned = sec_q.to_string();
            storage
                .blocking(move |s| s.search_onenote_pages(&query_owned, Some(&sec_owned), want))
                .await?
        }
        Some(sec_q) if sec_q.contains('/') => {
            let sec = resolve_onenote_section_query(storage, graph, sec_q, true).await?;
            let sec_key = sec.section_key;
            storage
                .blocking(move |s| s.search_onenote_pages(&query_owned, Some(&sec_key), want))
                .await?
        }
        // A plain name is resolved to section keys first so the SQL limit applies
        // inside those sections instead of to a window of global hits.
        Some(sec_q) => {
            let sec_owned = sec_q.to_string();
            let maybe_hits = storage
                .blocking(move |s| {
                    let keys = section_keys_matching_name(s, &sec_owned)?;
                    if keys.is_empty() {
                        return Ok(None);
                    }
                    s.search_onenote_pages_in_sections(&query_owned, &keys, want)
                        .map(Some)
                })
                .await?;
            match maybe_hits {
                Some(hits) => hits,
                None => return Ok((Vec::new(), Some(false))),
            }
        }
    };
    let has_more = Some(raw.len() > end);
    let hits = raw.into_iter().skip(offset).take(limit).collect();
    Ok((hits, has_more))
}
