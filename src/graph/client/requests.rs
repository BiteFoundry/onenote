use std::{path::Path, sync::Arc};

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Serialize};
use tokio::io::AsyncWriteExt;

use crate::models::UserProfile;

use super::{
    transport::RequestBody, BatchResponseEnvelope, BatchSubRequest, BatchSubResponse, GraphClient,
    GraphUser, MAX_BATCH_SIZE, MEDIA_REQUEST_TIMEOUT, STANDARD_REQUEST_TIMEOUT,
};

impl GraphClient {
    pub(crate) fn resolve_url(&self, path_or_url: &str) -> String {
        if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            return path_or_url.to_string();
        }
        format!(
            "{}/{}",
            self.config.graph_base_url.trim_end_matches('/'),
            path_or_url.trim_start_matches('/')
        )
    }

    pub async fn get_me(&self) -> Result<UserProfile> {
        let user: GraphUser = self
            .get_json("/me?$select=id,displayName,mail,userPrincipalName,jobTitle,department")
            .await?;
        Ok(user.into())
    }

    async fn resolve_my_user_id_inner(&self) -> Result<String> {
        if let Some(id) = self.my_user_id.as_deref().filter(|s| !s.trim().is_empty()) {
            return Ok(id.to_string());
        }
        if let Some(id) = self
            .cached_my_user_id
            .get()
            .filter(|s| !s.trim().is_empty())
        {
            return Ok(id.to_string());
        }
        let _guard = self.resolve_user_mutex.lock().await;
        if let Some(id) = self
            .cached_my_user_id
            .get()
            .filter(|s| !s.trim().is_empty())
        {
            return Ok(id.to_string());
        }
        if let Some(tok) = self.auth.current_tokens().await {
            if let Some(id) = tok.user_id.filter(|s| !s.trim().is_empty()) {
                let _ = self.cached_my_user_id.set(id.clone());
                return Ok(id);
            }
        }
        let me = self
            .get_me()
            .await
            .context("Failed to determine current user ID (/me).")?;
        if !me.id.trim().is_empty() {
            let _ = self.cached_my_user_id.set(me.id.clone());
        }
        let _ = self
            .auth
            .update_identity(me.id.clone(), me.display_name.clone(), me.email.clone())
            .await;
        Ok(me.id)
    }

    /// Resolves current user's Entra object ID using cached field, shared `OnceLock`, stored tokens, or `/me`.
    pub async fn resolve_my_user_id(&self) -> Option<String> {
        self.resolve_my_user_id_inner().await.ok()
    }

    pub async fn require_my_user_id(&self) -> Result<String> {
        self.resolve_my_user_id_inner().await
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path_or_url: &str) -> Result<T> {
        self.get_json_with_headers(path_or_url, &[]).await
    }

    /// Executes a Graph GET request with extra headers, including 401 refresh-retry and 429/502/503/504 backoff.
    pub async fn get_json_with_headers<T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<T> {
        let url = self.resolve_url(path_or_url);
        let owned_headers: Vec<(&str, String)> = extra_headers
            .iter()
            .map(|(k, v)| (*k, (*v).to_string()))
            .collect();
        let (resp, _request) = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &owned_headers,
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph response body")?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to deserialize Graph JSON ({url})"))
    }

    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        body: &B,
    ) -> Result<T> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        let (resp, _request) = self
            .execute_with_retry(
                Method::POST,
                &url,
                RequestBody::Json(json_val),
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph response body")?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to deserialize Graph JSON ({url})"))
    }

    pub(in crate::graph) async fn start_operation(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::header::HeaderMap> {
        let url = self.resolve_url(path);
        let (response, _request) = self
            .execute(
                Method::POST,
                &url,
                RequestBody::Json(body),
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
                false,
            )
            .await?;
        anyhow::ensure!(
            response.status() == StatusCode::ACCEPTED,
            "Expected Graph HTTP 202, received {}",
            response.status()
        );
        Ok(response.headers().clone())
    }

    pub(in crate::graph) async fn get_operation_json<T: DeserializeOwned>(
        &self,
        path_or_url: &str,
    ) -> Result<(T, reqwest::header::HeaderMap)> {
        let url = self.resolve_url(path_or_url);
        let (response, _request) = self
            .execute(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[("Accept", "application/json".to_owned())],
                true,
                STANDARD_REQUEST_TIMEOUT,
                false,
            )
            .await?;
        anyhow::ensure!(
            response.status() == StatusCode::OK,
            "Expected Graph HTTP 200, received {}",
            response.status()
        );
        let headers = response.headers().clone();
        let data = response.json().await.context("Failed to read Graph JSON")?;
        Ok((data, headers))
    }

    pub async fn patch_json<B: Serialize + ?Sized>(
        &self,
        path_or_url: &str,
        body: &B,
    ) -> Result<()> {
        self.patch_json_with_etag(path_or_url, body, None).await
    }

    pub(crate) async fn patch_json_with_etag<B: Serialize + ?Sized>(
        &self,
        path_or_url: &str,
        body: &B,
        etag: Option<&str>,
    ) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        let json_val = serde_json::to_value(body)?;
        let headers: Vec<_> = etag
            .map(|value| ("If-Match", value.to_owned()))
            .into_iter()
            .collect();
        self.execute_with_retry(
            Method::PATCH,
            &url,
            RequestBody::Json(json_val),
            &headers,
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn delete_req(&self, path_or_url: &str) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        self.execute_with_retry(
            Method::DELETE,
            &url,
            RequestBody::Empty,
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub async fn get_bytes(&self, path_or_url: &str) -> Result<Vec<u8>> {
        let url = self.resolve_url(path_or_url);
        let (resp, _request) = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                true,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;
        let bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph binary response")?;
        Ok(bytes.to_vec())
    }

    pub(crate) async fn get_bytes_with_limit(
        &self,
        url_or_path: &str,
        use_bearer: bool,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let url = self.resolve_url(url_or_path);
        let (resp, _request) = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                use_bearer,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;
        if let Some(len) = resp.content_length() {
            if len > max_bytes as u64 {
                bail!(
                    "Response size ({len} bytes) exceeds in-memory limit ({max_bytes} bytes) for {url}"
                );
            }
        }
        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.context("Failed to read Graph binary stream chunk")?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                bail!("Response body exceeded in-memory limit ({max_bytes} bytes) for {url}");
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// Streams a Graph or external asset download directly to `dest_path` using a 64 KiB `BufWriter`.
    pub async fn get_to_file(
        &self,
        url_or_path: &str,
        dest_path: &Path,
        use_bearer: bool,
    ) -> Result<u64> {
        let url = self.resolve_url(url_or_path);
        let (resp, _request) = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                use_bearer,
                MEDIA_REQUEST_TIMEOUT,
            )
            .await?;

        let file = tokio::fs::File::create(dest_path).await.with_context(|| {
            format!("Failed to create destination file: {}", dest_path.display())
        })?;
        let mut writer = tokio::io::BufWriter::with_capacity(64 * 1024, file);
        let mut stream = resp.bytes_stream();
        let mut total_written: u64 = 0;

        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    let _ = tokio::fs::remove_file(dest_path).await;
                    return Err(err).context("Failed to stream download chunk");
                }
            };
            if let Err(err) = writer.write_all(&chunk).await {
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(err).with_context(|| {
                    format!(
                        "Failed to write downloaded bytes to {}",
                        dest_path.display()
                    )
                });
            }
            total_written += chunk.len() as u64;
        }
        if let Err(err) = writer.flush().await {
            let _ = tokio::fs::remove_file(dest_path).await;
            return Err(err).with_context(|| {
                format!("Failed to flush downloaded file {}", dest_path.display())
            });
        }
        Ok(total_written)
    }

    pub async fn get_text(&self, path_or_url: &str) -> Result<String> {
        let url = self.resolve_url(path_or_url);
        let (resp, _request) = self
            .execute_with_retry(
                Method::GET,
                &url,
                RequestBody::Empty,
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        resp.text()
            .await
            .context("Failed to read Graph text response")
    }

    pub async fn post_bytes_json<T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<T> {
        let url = self.resolve_url(path_or_url);
        let (resp, _request) = self
            .execute_with_retry(
                Method::POST,
                &url,
                RequestBody::Bytes {
                    data: Arc::from(bytes),
                    content_type: Some(content_type.to_string()),
                },
                &[],
                true,
                STANDARD_REQUEST_TIMEOUT,
            )
            .await?;
        let resp_bytes = resp
            .bytes()
            .await
            .context("Failed to read Graph POST response body")?;
        serde_json::from_slice(&resp_bytes)
            .with_context(|| format!("Failed to deserialize Graph POST JSON ({url})"))
    }

    pub async fn patch_bytes_empty(
        &self,
        path_or_url: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<()> {
        let url = self.resolve_url(path_or_url);
        self.execute_with_retry(
            Method::PATCH,
            &url,
            RequestBody::Bytes {
                data: Arc::from(bytes),
                content_type: Some(content_type.to_string()),
            },
            &[],
            true,
            STANDARD_REQUEST_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// Executes `POST /$batch` in chunks of up to 20 sub-requests.
    pub async fn batch(&self, requests: &[BatchSubRequest]) -> Result<Vec<BatchSubResponse>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::with_capacity(requests.len());
        for chunk in requests.chunks(MAX_BATCH_SIZE) {
            let payload = serde_json::json!({ "requests": chunk });
            let env: BatchResponseEnvelope = self.post_json("/$batch", &payload).await?;
            all.extend(env.responses);
        }
        Ok(all)
    }
}
