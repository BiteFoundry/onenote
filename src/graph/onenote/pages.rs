use anyhow::{bail, Result};

use crate::graph::{client::GraphListPage, GraphClient};
use crate::models::{
    InlineImageUpload, OnenotePageDetail, OnenotePageSummary, OnenotePatchCommand, OnenoteScope,
    OutgoingOnenotePage,
};

use super::dto::{
    clean_raw_onenote_id, is_not_found_error, is_pagelevel_bad_request, merge_fetched_page_summary,
    GraphOnenotePage,
};

#[derive(Debug, Clone, Default)]
pub struct OnenotePageListing {
    pub pages: Vec<OnenotePageSummary>,
    /// More pages exist past the requested limit: callers must not prune.
    pub has_more: bool,
    /// `false` when the section rejected `pagelevel=true`: every `level` is a
    /// placeholder `0` and `order` the list position, so callers keep the
    /// cached hierarchy instead of storing these values.
    pub levels_known: bool,
}

/// Scope-aware section fetch result tracking which scopes were completely fetched without error.
pub(crate) fn validate_page_creation_level(level: Option<i32>) -> Result<()> {
    // Graph exposes page level through GET metadata. Creation accepts XHTML.
    if level.is_some_and(|level| level != 0) {
        bail!("Microsoft Graph supports creating top-level OneNote pages. Omit the level or use 0, then change indentation in OneNote for Windows.");
    }
    Ok(())
}

impl GraphClient {
    pub async fn list_onenote_pages(
        &self,
        scope: &OnenoteScope,
        section_id: &str,
        limit: usize,
    ) -> Result<Vec<OnenotePageSummary>> {
        Ok(self
            .list_onenote_pages_with_more(scope, section_id, limit)
            .await?
            .0)
    }

    /// Same as `list_onenote_pages`, also reporting whether the section holds
    /// more pages than `limit` (another row or a `nextLink` remained when the
    /// limit was reached). Callers must not prune cached pages when it is true.
    pub async fn list_onenote_pages_with_more(
        &self,
        scope: &OnenoteScope,
        section_id: &str,
        limit: usize,
    ) -> Result<(Vec<OnenotePageSummary>, bool)> {
        let listing = self
            .list_onenote_page_listing(scope, section_id, limit)
            .await?;
        Ok((listing.pages, listing.has_more))
    }

    /// Same as [`Self::list_onenote_pages_with_more`], also reporting whether
    /// Graph returned page levels (`pagelevel=true` was accepted for this
    /// section). A 400 on `pagelevel` is remembered for this section only.
    pub async fn list_onenote_page_listing(
        &self,
        scope: &OnenoteScope,
        section_id: &str,
        limit: usize,
    ) -> Result<OnenotePageListing> {
        if limit == 0 {
            // Nothing was fetched, so the list cannot be treated as complete.
            return Ok(OnenotePageListing {
                pages: Vec::new(),
                has_more: true,
                levels_known: true,
            });
        }
        let sec_id = clean_raw_onenote_id(section_id)?;
        if sec_id.is_empty() {
            bail!("OneNote section ID is required.");
        }
        let top = limit.clamp(1, 100);
        let base = scope.graph_base_path()?;
        let sec_enc = urlencoding::encode(&sec_id);
        let section_key = scope.make_entity_key(&sec_id);

        let fallback_url = format!("{base}/sections/{sec_enc}/pages?$top={top}");
        let (first_page, levels_known): (GraphListPage<GraphOnenotePage>, bool) =
            if self.is_pagelevel_unsupported(&section_key) {
                (self.get_json(&fallback_url).await?, false)
            } else {
                let url_with_level = format!("{fallback_url}&pagelevel=true");
                match self.get_json(&url_with_level).await {
                    Ok(page) => (page, true),
                    Err(err) if is_pagelevel_bad_request(&err) => {
                        self.mark_pagelevel_unsupported(&section_key);
                        (self.get_json(&fallback_url).await?, false)
                    }
                    Err(err) => return Err(err),
                }
            };

        let mut pages = Vec::new();
        let mut batch = first_page;
        loop {
            let next_link = batch.next_link;
            let mut rows = batch
                .value
                .into_iter()
                .filter(|raw| !raw.id.trim().is_empty());
            for raw in rows.by_ref() {
                let idx = pages.len() as i32;
                pages.push(raw.into_page_summary(scope, Some(&sec_id), idx));
                if pages.len() >= limit {
                    break;
                }
            }
            if pages.len() >= limit {
                let has_more = rows.next().is_some() || next_link.is_some();
                return Ok(OnenotePageListing {
                    pages,
                    has_more,
                    levels_known,
                });
            }
            match next_link {
                Some(url) => batch = self.get_json(&url).await?,
                None => {
                    return Ok(OnenotePageListing {
                        pages,
                        has_more: false,
                        levels_known,
                    })
                }
            }
        }
    }

    pub async fn get_onenote_page_content_xhtml(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
    ) -> Result<String> {
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        let base = scope.graph_base_path()?;
        let pid_enc = urlencoding::encode(&pid);
        let content_path = format!("{base}/pages/{pid_enc}/content?includeIDs=true");
        self.get_text(&content_path).await
    }

    pub async fn get_onenote_page_summary(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
        cached_summary: Option<OnenotePageSummary>,
    ) -> Result<OnenotePageSummary> {
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        let raw_meta = self
            .get_page_meta(scope, &pid, cached_summary.as_ref())
            .await?;
        Ok(merge_fetched_page_summary(raw_meta, scope, cached_summary))
    }

    /// `GET /pages/{id}` with `pagelevel=true`, unless the page's section
    /// (from `cached_summary`) already rejected it. A 400 on the parameter
    /// retries without it and marks only that page's section.
    async fn get_page_meta(
        &self,
        scope: &OnenoteScope,
        pid: &str,
        cached_summary: Option<&OnenotePageSummary>,
    ) -> Result<GraphOnenotePage> {
        let base = scope.graph_base_path()?;
        let fallback_meta = format!("{base}/pages/{}", urlencoding::encode(pid));
        let section_key = cached_summary
            .map(|s| clean_raw_onenote_id(&s.section_id))
            .transpose()?
            .filter(|id| !id.is_empty())
            .map(|id| scope.make_entity_key(&id));
        if section_key
            .as_deref()
            .is_some_and(|key| self.is_pagelevel_unsupported(key))
        {
            return self.get_json(&fallback_meta).await;
        }
        let meta_with_level = format!("{fallback_meta}?pagelevel=true");
        match self.get_json::<GraphOnenotePage>(&meta_with_level).await {
            Ok(meta) => Ok(meta),
            Err(err) if is_pagelevel_bad_request(&err) => {
                let meta: GraphOnenotePage = self.get_json(&fallback_meta).await?;
                let section_key = section_key.or_else(|| {
                    meta.parent_section
                        .as_ref()
                        .and_then(|p| p.id.as_deref())
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(|id| scope.make_entity_key(id))
                });
                if let Some(key) = section_key {
                    self.mark_pagelevel_unsupported(&key);
                }
                Ok(meta)
            }
            Err(err) => Err(err),
        }
    }

    /// Fetches only page XHTML content (`GET /{scope}/pages/{id}/content?includeIDs=true`)
    /// and parses it with a known summary (1 HTTP request instead of 2).
    pub async fn get_onenote_page_detail_content_only(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
        mut cached_summary: OnenotePageSummary,
    ) -> Result<OnenotePageDetail> {
        let raw_xhtml = self.get_onenote_page_content_xhtml(scope, page_id).await?;
        cached_summary.preview_text = None;
        let mut detail =
            crate::parser::onenote::parse_onenote_page_xhtml(cached_summary, &raw_xhtml);
        detail.synced_at = Some(chrono::Utc::now().to_rfc3339());
        Ok(detail)
    }

    pub async fn get_onenote_page_detail(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
        cached_summary: Option<OnenotePageSummary>,
    ) -> Result<OnenotePageDetail> {
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        let base = scope.graph_base_path()?;
        let pid_enc = urlencoding::encode(&pid);

        let meta_fut = self.get_page_meta(scope, &pid, cached_summary.as_ref());
        let content_path = format!("{base}/pages/{pid_enc}/content?includeIDs=true");
        let content_fut = self.get_text(&content_path);

        let (meta_res, content_res) = tokio::join!(meta_fut, content_fut);

        let raw_xhtml = match content_res {
            Ok(xhtml) => xhtml,
            Err(err) => return Err(err),
        };

        let summary = match meta_res {
            Ok(raw_meta) => merge_fetched_page_summary(raw_meta, scope, cached_summary),
            Err(err) => {
                if is_not_found_error(&err) {
                    return Err(err);
                }
                match cached_summary {
                    Some(mut cached) => {
                        cached.preview_text = None;
                        cached
                    }
                    None => return Err(err),
                }
            }
        };

        let mut detail = crate::parser::onenote::parse_onenote_page_xhtml(summary, &raw_xhtml);
        detail.synced_at = Some(chrono::Utc::now().to_rfc3339());
        Ok(detail)
    }

    pub async fn create_onenote_page(
        &self,
        scope: &OnenoteScope,
        section_id: &str,
        outgoing: &OutgoingOnenotePage,
    ) -> Result<OnenotePageSummary> {
        validate_page_creation_level(outgoing.level)?;
        let sec_id = clean_raw_onenote_id(section_id)?;
        if sec_id.is_empty() {
            bail!("OneNote section ID is required.");
        }
        let (bytes, content_type) = crate::parser::onenote::compile_new_page_payload(outgoing);
        let path = format!(
            "{}/sections/{}/pages",
            scope.graph_base_path()?,
            urlencoding::encode(&sec_id)
        );
        let raw: GraphOnenotePage = self.post_bytes_json(&path, bytes, &content_type).await?;
        let had_wire_title = raw
            .title
            .as_deref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
        let mut summary = raw.into_page_summary(scope, Some(&sec_id), 0);
        if !had_wire_title && !outgoing.title.trim().is_empty() {
            summary.title = outgoing.title.trim().to_string();
        }
        if summary.section_id.is_empty() {
            summary.section_id = sec_id;
        }
        Ok(summary)
    }

    pub async fn patch_onenote_page_commands(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
        commands: &[OnenotePatchCommand],
    ) -> Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        let bytes = serde_json::to_vec(commands)?;
        self.patch_bytes_empty(
            &format!(
                "{}/pages/{}/content",
                scope.graph_base_path()?,
                urlencoding::encode(&pid)
            ),
            bytes,
            "application/json",
        )
        .await
    }

    pub async fn append_onenote_page_markdown(
        &self,
        scope: &OnenoteScope,
        page_id: &str,
        primary_div_id: Option<&str>,
        markdown: &str,
        inline_images: &[InlineImageUpload],
    ) -> Result<()> {
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        let (bytes, ct) = crate::parser::onenote::build_append_markdown_payload(
            primary_div_id,
            markdown,
            inline_images,
        );
        self.patch_bytes_empty(
            &format!(
                "{}/pages/{}/content",
                scope.graph_base_path()?,
                urlencoding::encode(&pid)
            ),
            bytes,
            &ct,
        )
        .await
    }

    pub async fn delete_onenote_page(&self, scope: &OnenoteScope, page_id: &str) -> Result<()> {
        let pid = clean_raw_onenote_id(page_id)?;
        if pid.is_empty() {
            bail!("OneNote page ID is required.");
        }
        self.delete_req(&format!(
            "{}/pages/{}",
            scope.graph_base_path()?,
            urlencoding::encode(&pid)
        ))
        .await
    }

    pub async fn download_onenote_resource_bytes(&self, resource_url: &str) -> Result<Vec<u8>> {
        self.get_bytes(resource_url).await
    }
}
