//! Core HTTP transport, resilience (401 refresh-retry, 429/502/503/504 Retry-After backoff),
//! `$batch` execution, single-flight `/me` profile resolution, and streaming downloads.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use rand::Rng;
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::{io::AsyncWriteExt, sync::Semaphore};

use crate::{auth::AuthManager, config::AppConfig, models::UserProfile};

/// Canonical prefix emitted by `GraphClient` HTTP errors; kept as a shared constant for safe parsing.
pub const GRAPH_API_ERROR_PREFIX: &str = "Graph API error (";
/// Maximum concurrent outbound Microsoft Graph requests per client (strictly below OneNote's 5-request limit).
pub const MAX_CONCURRENT_GRAPH_REQUESTS: usize = 4;

#[derive(Clone, Debug, Default)]
pub(crate) struct AutomaticRequestBudget(Arc<Mutex<VecDeque<Instant>>>);

impl AutomaticRequestBudget {
    fn requests(&self, now: Instant) -> std::sync::MutexGuard<'_, VecDeque<Instant>> {
        let mut requests = self.0.lock().unwrap_or_else(|err| err.into_inner());
        while requests
            .front()
            .is_some_and(|sent| now.saturating_duration_since(*sent) >= Duration::from_secs(3600))
        {
            requests.pop_front();
        }
        requests
    }

    pub(crate) fn used(&self, now: Instant) -> usize {
        self.requests(now).len()
    }

    pub(super) fn charge(&self, now: Instant, limit: usize) -> bool {
        let mut requests = self.requests(now);
        if requests.len() >= limit {
            return false;
        }
        requests.push_back(now);
        true
    }
}

#[derive(Clone)]
pub(super) struct RequestAllowance {
    pub(super) budget: AutomaticRequestBudget,
    pub(super) minimum_time: Instant,
    pub(super) limit: usize,
}

#[derive(Debug)]
pub(crate) struct AutomaticRequestBudgetExhausted;

impl std::fmt::Display for AutomaticRequestBudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Automatic OneNote request allowance exhausted")
    }
}

impl std::error::Error for AutomaticRequestBudgetExhausted {}

#[derive(Clone)]
pub struct GraphClient {
    pub(super) auth: AuthManager,
    pub(super) config: AppConfig,
    pub(super) http: reqwest::Client,
    pub(super) operation_http: reqwest::Client,
    pub(super) my_user_id: Option<String>,
    pub(super) cached_my_user_id: Arc<OnceLock<String>>,
    pub(super) resolve_user_mutex: Arc<tokio::sync::Mutex<()>>,
    pub(super) request_semaphore: Arc<Semaphore>,
    pub(super) http_requests_total: Arc<AtomicU64>,
    pub(super) in_flight_requests: Arc<AtomicUsize>,
    pub(super) max_in_flight_requests: Arc<AtomicUsize>,
    /// Section keys (`"{scope_key}|{section_id}"`) whose page requests
    /// rejected `pagelevel=true` with a 400. Tracked per section so one
    /// section's rejection never flattens subpages in the others.
    pub(super) pagelevel_unsupported_sections: Arc<RwLock<HashSet<String>>>,
    pub(super) request_allowance: Option<RequestAllowance>,
}

impl GraphClient {
    pub fn new(config: AppConfig, auth: AuthManager) -> Result<Self> {
        let http_builder = || -> Result<reqwest::ClientBuilder> {
            Ok(crate::http::client_builder()?
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .tcp_nodelay(true)
                .pool_max_idle_per_host(16)
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_keepalive(Duration::from_secs(30)))
        };
        let http = http_builder()?.build()?;
        let operation_http = http_builder()?
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            auth,
            config,
            http,
            operation_http,
            my_user_id: None,
            cached_my_user_id: Arc::new(OnceLock::new()),
            resolve_user_mutex: Arc::new(tokio::sync::Mutex::new(())),
            request_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_GRAPH_REQUESTS)),
            http_requests_total: Arc::new(AtomicU64::new(0)),
            in_flight_requests: Arc::new(AtomicUsize::new(0)),
            max_in_flight_requests: Arc::new(AtomicUsize::new(0)),
            pagelevel_unsupported_sections: Arc::new(RwLock::new(HashSet::new())),
            request_allowance: None,
        })
    }

    /// True once `section_key` answered `pagelevel=true` with a 400 in this
    /// client; other sections keep requesting page levels.
    pub(crate) fn is_pagelevel_unsupported(&self, section_key: &str) -> bool {
        self.pagelevel_unsupported_sections
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .contains(section_key)
    }

    pub(crate) fn mark_pagelevel_unsupported(&self, section_key: &str) {
        self.pagelevel_unsupported_sections
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .insert(section_key.to_string());
    }

    pub(crate) fn with_automatic_budget(
        &self,
        budget: &AutomaticRequestBudget,
        now: Instant,
        limit: usize,
    ) -> Self {
        let mut graph = self.clone();
        graph.request_allowance = Some(RequestAllowance {
            budget: budget.clone(),
            minimum_time: now,
            limit,
        });
        graph
    }

    /// True for clones created by `with_automatic_budget` (background sync).
    pub(crate) fn has_automatic_budget(&self) -> bool {
        self.request_allowance.is_some()
    }

    pub fn http_request_count(&self) -> u64 {
        self.http_requests_total.load(Ordering::Relaxed)
    }

    pub fn max_in_flight_requests(&self) -> usize {
        self.max_in_flight_requests.load(Ordering::Relaxed)
    }

    pub fn with_my_user_id(mut self, user_id: impl Into<String>) -> Self {
        let uid = user_id.into();
        let lock = OnceLock::new();
        let _ = lock.set(uid.clone());
        self.cached_my_user_id = Arc::new(lock);
        self.my_user_id = Some(uid);
        self
    }

    pub fn my_user_id(&self) -> Option<&str> {
        self.my_user_id
            .as_deref()
            .or_else(|| self.cached_my_user_id.get().map(String::as_str))
    }

    pub fn auth(&self) -> &AuthManager {
        &self.auth
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }
}

const MAX_BATCH_SIZE: usize = 20;
const MAX_THROTTLE_RETRIES: usize = 3;
const MAX_RETRY_AFTER_SECS: u64 = 30;
const STANDARD_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MEDIA_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

struct ActiveRequest<'a> {
    _permit: tokio::sync::SemaphorePermit<'a>,
    graph: &'a GraphClient,
}

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        self.graph.in_flight_requests.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Typed HTTP error returned by `GraphClient` so callers can inspect the authoritative
/// HTTP status code without matching substrings inside freeform error bodies.
#[derive(Debug, Clone)]
pub struct GraphApiError {
    pub status: StatusCode,
    pub method: String,
    pub url: String,
    pub detail: String,
}

impl std::fmt::Display for GraphApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}{} {}): {}",
            GRAPH_API_ERROR_PREFIX, self.method, self.url, self.detail
        )
    }
}

impl std::error::Error for GraphApiError {}

/// Extracts the authoritative HTTP status code from a `GraphClient` error.
/// Prefers the typed `GraphApiError` in the error chain, and falls back strictly to the
/// leading 3-digit status code token emitted by `format_graph_error` after `GRAPH_API_ERROR_PREFIX ... "): "`.
/// Never scans freeform response body text.
pub fn graph_http_status(err: &anyhow::Error) -> Option<u16> {
    if let Some(typed) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<GraphApiError>())
    {
        return Some(typed.status.as_u16());
    }
    let full = err.to_string();
    let rest = full.strip_prefix(GRAPH_API_ERROR_PREFIX)?;
    let (_, detail) = rest.split_once("): ")?;
    let token = detail.split_whitespace().next()?;
    if token.len() == 3 && token.bytes().all(|b| b.is_ascii_digit()) {
        token.parse::<u16>().ok()
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchSubRequest {
    pub id: String,
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchSubResponse {
    pub id: String,
    pub status: u16,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub body: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct BatchResponseEnvelope {
    #[serde(default)]
    responses: Vec<BatchSubResponse>,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub(crate) struct GraphListPage<T> {
    #[serde(default = "Vec::new")]
    pub value: Vec<T>,
    #[serde(rename = "@odata.nextLink", default)]
    pub next_link: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphIdentity {
    #[serde(rename = "displayName", default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct GraphIdentitySet {
    #[serde(default)]
    pub user: Option<GraphIdentity>,
    #[serde(default)]
    pub application: Option<GraphIdentity>,
    #[serde(default)]
    pub device: Option<GraphIdentity>,
}

impl GraphIdentitySet {
    pub fn primary_name(&self) -> Option<&str> {
        self.user
            .as_ref()
            .and_then(|u| u.display_name.as_deref())
            .or_else(|| {
                self.application
                    .as_ref()
                    .and_then(|a| a.display_name.as_deref())
            })
            .or_else(|| self.device.as_ref().and_then(|d| d.display_name.as_deref()))
            .filter(|s| !s.trim().is_empty())
    }
}

#[derive(Debug, Deserialize)]
struct GraphUser {
    id: String,
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
    #[serde(default)]
    mail: Option<String>,
    #[serde(rename = "userPrincipalName", default)]
    user_principal_name: Option<String>,
    #[serde(rename = "jobTitle", default)]
    job_title: Option<String>,
    #[serde(default)]
    department: Option<String>,
}

impl From<GraphUser> for UserProfile {
    fn from(u: GraphUser) -> Self {
        let email = u
            .mail
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                u.user_principal_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let display_name = u
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| email.clone())
            .unwrap_or_else(|| u.id.clone());
        Self {
            id: u.id,
            display_name,
            email,
            job_title: u
                .job_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            department: u
                .department
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

#[derive(Clone)]
enum RequestBody {
    Empty,
    Json(serde_json::Value),
    Bytes {
        data: Arc<[u8]>,
        content_type: Option<String>,
    },
}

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

    pub(super) async fn start_operation(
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

    pub(super) async fn get_operation_json<T: DeserializeOwned>(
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

    async fn execute_with_retry(
        &self,
        method: Method,
        url: &str,
        body: RequestBody,
        extra_headers: &[(&str, String)],
        use_bearer: bool,
        timeout: Duration,
    ) -> Result<(reqwest::Response, ActiveRequest<'_>)> {
        self.execute(method, url, body, extra_headers, use_bearer, timeout, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        method: Method,
        url: &str,
        body: RequestBody,
        extra_headers: &[(&str, String)],
        use_bearer: bool,
        timeout: Duration,
        follow_redirects: bool,
    ) -> Result<(reqwest::Response, ActiveRequest<'_>)> {
        let http = if follow_redirects {
            &self.http
        } else {
            &self.operation_http
        };
        let retry = follow_redirects || method == Method::GET;
        let mut unauthorized_retried = false;
        let mut throttle_attempt = 0usize;
        let mut gateway_replayed = false;
        let mut transport_retried = false;

        loop {
            let mut token_used = None;
            let mut req = http.request(method.clone(), url).timeout(timeout);

            if use_bearer {
                let token = self.auth.valid_access_token().await?;
                req = req.bearer_auth(&token);
                token_used = Some(token);
            }

            for (name, val) in extra_headers {
                req = req.header(*name, val.as_str());
            }

            match &body {
                RequestBody::Empty => {}
                RequestBody::Json(val) => {
                    req = req.json(val);
                }
                RequestBody::Bytes { data, content_type } => {
                    if let Some(ct) = content_type {
                        req = req.header(reqwest::header::CONTENT_TYPE, ct.as_str());
                    }
                    req = req.body(data.to_vec());
                }
            }

            let permit = self
                .request_semaphore
                .acquire()
                .await
                .context("Graph request semaphore closed")?;
            if let Some(allowance) = &self.request_allowance {
                let now = Instant::now().max(allowance.minimum_time);
                if !allowance.budget.charge(now, allowance.limit) {
                    return Err(AutomaticRequestBudgetExhausted.into());
                }
            }
            self.http_requests_total.fetch_add(1, Ordering::Relaxed);
            let active = self.in_flight_requests.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_in_flight_requests
                .fetch_max(active, Ordering::AcqRel);
            let request = ActiveRequest {
                _permit: permit,
                graph: self,
            };
            let resp = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    drop(request);
                    if method == Method::GET
                        && !transport_retried
                        && (err.is_connect() || err.is_timeout())
                    {
                        transport_retried = true;
                        let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                        tokio::time::sleep(Duration::from_millis(100 + jitter_ms)).await;
                        continue;
                    }
                    return Err(crate::http::transport_error(
                        err,
                        format!("Graph HTTP request failed ({method} {url})"),
                    ));
                }
            };
            let status = resp.status();

            if retry && status == StatusCode::UNAUTHORIZED && use_bearer && !unauthorized_retried {
                unauthorized_retried = true;
                if let Some(failed_tok) = token_used.as_deref() {
                    if self.auth.is_refreshable().await {
                        drop(resp);
                        drop(request);
                        self.auth.refresh_for_failed_token(failed_tok).await?;
                        continue;
                    } else if self.auth.refresh_for_failed_token(failed_tok).await.is_ok() {
                        continue;
                    }
                }
            }

            if retry
                && should_retry_status(&method, status)
                && throttle_attempt < MAX_THROTTLE_RETRIES
            {
                gateway_replayed |= is_gateway_error(status);
                let delay_secs = parse_retry_after_secs(resp.headers(), throttle_attempt);
                throttle_attempt += 1;
                drop(resp);
                drop(request);
                let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                tokio::time::sleep(
                    Duration::from_secs(delay_secs) + Duration::from_millis(jitter_ms),
                )
                .await;
                continue;
            }

            // A DELETE replayed after a gateway error that finds the resource gone
            // means the first attempt was applied: that is what the caller asked for.
            if method == Method::DELETE
                && gateway_replayed
                && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
            {
                return Ok((resp, request));
            }

            if !status.is_success() {
                let err_body = resp.text().await.unwrap_or_default();
                let mut detail = format_graph_error(status, &err_body);
                if is_gateway_error(status) && !is_replay_safe(&method) {
                    detail.push_str(" The request may have been applied; check before retrying.");
                }
                return Err(anyhow::Error::new(GraphApiError {
                    status,
                    method: method.to_string(),
                    url: url.to_string(),
                    detail,
                }));
            }

            return Ok((resp, request));
        }
    }
}

fn is_gateway_error(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Methods that can be sent again without applying a change twice.
/// `POST` creates and OneNote `PATCH` appends, so neither is.
fn is_replay_safe(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE
    )
}

/// Whether a throttling or gateway status is retried for `method`.
/// 429 and 503 are returned before the request is processed, so every method
/// retries. After 502 or 504 the request may already have been applied, so only
/// replay-safe methods retry.
fn should_retry_status(method: &Method, status: StatusCode) -> bool {
    match status {
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => true,
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT => is_replay_safe(method),
        _ => false,
    }
}

pub(crate) fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap, attempt: usize) -> u64 {
    if let Some(raw) = headers.get(reqwest::header::RETRY_AFTER) {
        if let Ok(s) = raw.to_str() {
            if let Ok(secs) = s.trim().parse::<u64>() {
                return secs.clamp(1, MAX_RETRY_AFTER_SECS);
            }
        }
    }
    match attempt {
        0 => 1,
        1 => 2,
        _ => 4,
    }
}

fn format_graph_error(status: StatusCode, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(err) = val.get("error") {
            let code = err.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let msg = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
            if !code.is_empty() || !msg.is_empty() {
                return format!("{status} [{code}] {msg}");
            }
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        status.to_string()
    } else {
        format!("{status} {trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthManager;
    use crate::config::AppConfig;

    #[test]
    fn test_resolve_url_relative_and_absolute() {
        let cfg = AppConfig {
            graph_base_url: "https://graph.microsoft.com/v1.0/".to_string(),
            ..AppConfig::default()
        };
        let auth = AuthManager::from_tokens(
            cfg.clone(),
            crate::auth::StoredTokens {
                access_token: "t".into(),
                refresh_token: None,
                expires_at: 9_999_999_999,
                client_id: "c".into(),
                tenant_id: "t".into(),
                user_id: None,
                user_display_name: None,
                user_email: None,
                auth_mode: "access_token".into(),
            },
        );
        let client = GraphClient::new(cfg, auth).unwrap();
        assert_eq!(
            client.resolve_url("/me"),
            "https://graph.microsoft.com/v1.0/me"
        );
        assert_eq!(
            client.resolve_url("me/messages"),
            "https://graph.microsoft.com/v1.0/me/messages"
        );
        assert_eq!(
            client.resolve_url("https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"),
            "https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"
        );
        assert_eq!(
            client.resolve_url("http://127.0.0.1:8080/next"),
            "http://127.0.0.1:8080/next"
        );
    }

    #[test]
    fn test_retry_after_header_parsing() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(parse_retry_after_secs(&headers, 0), 1);
        assert_eq!(parse_retry_after_secs(&headers, 1), 2);
        assert_eq!(parse_retry_after_secs(&headers, 2), 4);

        headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(parse_retry_after_secs(&headers, 0), 7);
    }

    #[tokio::test]
    async fn test_graph_resilience_401_429_and_batch_chunking() {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::{get, post},
            Json, Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use tempfile::tempdir;

        let throttle_calls = Arc::new(AtomicUsize::new(0));
        let throttle_clone = throttle_calls.clone();
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let batch_clone = batch_calls.clone();

        let app = Router::new()
            .route(
                "/tid/oauth2/v2.0/token",
                post(|| async {
                    Json(serde_json::json!({
                        "access_token": "fresh-token",
                        "refresh_token": "rt-2",
                        "expires_in": 3600
                    }))
                }),
            )
            .route(
                "/v1.0/me",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer fresh-token" {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": "u-1",
                                "displayName": "Alice",
                                "mail": "alice@example.com",
                                "jobTitle": "Staff Engineer",
                                "department": "Core"
                            })),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({
                                "error": { "code": "InvalidAuthenticationToken", "message": "expired" }
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1.0/throttled",
                get(move || {
                    let calls = throttle_clone.clone();
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            (
                                StatusCode::TOO_MANY_REQUESTS,
                                [("Retry-After", "1")],
                                Json(serde_json::json!({ "error": { "code": "TooManyRequests" } })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                [("Retry-After", "0")],
                                Json(serde_json::json!({ "ok": true })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1.0/$batch",
                post(move |Json(body): Json<serde_json::Value>| {
                    let calls = batch_clone.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let reqs = body["requests"].as_array().unwrap();
                        assert!(reqs.len() <= 20);
                        let responses: Vec<serde_json::Value> = reqs
                            .iter()
                            .map(|r| {
                                serde_json::json!({
                                    "id": r["id"],
                                    "status": 200,
                                    "body": { "echo": r["url"] }
                                })
                            })
                            .collect();
                        Json(serde_json::json!({ "responses": responses }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempdir().unwrap();
        let cfg = AppConfig {
            auth_base_url: format!("http://{addr}"),
            graph_base_url: format!("http://{addr}/v1.0"),
            tenant_id: "tid".into(),
            ..AppConfig::default()
        };

        let tok = crate::auth::StoredTokens {
            access_token: "stale-token".into(),
            refresh_token: Some("rt-1".into()),
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".into(),
            tenant_id: "tid".into(),
            user_id: None,
            user_display_name: None,
            user_email: None,
            auth_mode: "pkce".into(),
        };
        let auth = AuthManager::from_tokens(cfg.clone(), tok)
            .with_token_path(dir.path().join("creds.json"));
        let client = GraphClient::new(cfg, auth).unwrap();

        let me = client.get_me().await.unwrap();
        assert_eq!(me.id, "u-1");
        assert_eq!(me.display_name, "Alice");
        assert_eq!(me.email.as_deref(), Some("alice@example.com"));
        assert_eq!(me.job_title.as_deref(), Some("Staff Engineer"));
        assert_eq!(me.department.as_deref(), Some("Core"));

        let val: serde_json::Value = client.get_json("/throttled").await.unwrap();
        assert_eq!(val["ok"], true);
        assert_eq!(throttle_calls.load(Ordering::SeqCst), 2);

        let sub_reqs: Vec<BatchSubRequest> = (0..25)
            .map(|i| BatchSubRequest {
                id: i.to_string(),
                method: "GET".into(),
                url: format!("/items/{i}"),
                body: None,
                headers: None,
            })
            .collect();
        let batch_resps = client.batch(&sub_reqs).await.unwrap();
        assert_eq!(batch_resps.len(), 25);
        assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_retry_after_cap_at_30_secs() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "3600".parse().unwrap());
        assert_eq!(parse_retry_after_secs(&headers, 0), 30);

        headers.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after_secs(&headers, 0), 1);
    }

    #[tokio::test]
    async fn test_502_504_retries_and_single_flight_resolve_my_user_id() {
        use axum::{http::StatusCode, routing::get, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let gateway_calls = Arc::new(AtomicUsize::new(0));
        let gw_clone = gateway_calls.clone();
        let me_calls = Arc::new(AtomicUsize::new(0));
        let me_clone = me_calls.clone();

        let app = Router::new()
            .route(
                "/v1.0/gateway-flaky",
                get(move || {
                    let calls = gw_clone.clone();
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        match n {
                            0 => (
                                StatusCode::BAD_GATEWAY,
                                [("Retry-After", "0")],
                                Json(serde_json::json!({ "error": { "code": "BadGateway" } })),
                            ),
                            1 => (
                                StatusCode::GATEWAY_TIMEOUT,
                                [("Retry-After", "0")],
                                Json(serde_json::json!({ "error": { "code": "GatewayTimeout" } })),
                            ),
                            _ => (
                                StatusCode::OK,
                                [("Retry-After", "0")],
                                Json(serde_json::json!({ "ok": true })),
                            ),
                        }
                    }
                }),
            )
            .route(
                "/v1.0/me",
                get(move || {
                    let calls = me_clone.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        Json(serde_json::json!({
                            "id": "single-flight-u1",
                            "displayName": "Single Flight",
                            "mail": "sf@example.com"
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: None,
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = AuthManager::from_tokens(cfg.clone(), tok);
        let client = GraphClient::new(cfg, auth).unwrap();

        let gw_res: serde_json::Value = client.get_json("/gateway-flaky").await.unwrap();
        assert_eq!(gw_res["ok"], true);
        assert_eq!(gateway_calls.load(Ordering::SeqCst), 3);

        let (r1, r2, r3, r4) = tokio::join!(
            client.resolve_my_user_id(),
            client.resolve_my_user_id(),
            client.resolve_my_user_id(),
            client.resolve_my_user_id(),
        );
        assert_eq!(r1.as_deref(), Some("single-flight-u1"));
        assert_eq!(r2.as_deref(), Some("single-flight-u1"));
        assert_eq!(r3.as_deref(), Some("single-flight-u1"));
        assert_eq!(r4.as_deref(), Some("single-flight-u1"));
        assert_eq!(me_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_get_bytes_with_limit_rejects_oversized_response() {
        use axum::{routing::get, Router};

        let app = Router::new().route("/v1.0/big", get(|| async { vec![b'x'; 2048] }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "tok".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: Some("u1".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let auth = AuthManager::from_tokens(cfg.clone(), tok);
        let client = GraphClient::new(cfg, auth).unwrap();

        let err = client
            .get_bytes_with_limit("/big", true, 1024)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeds in-memory limit"));
    }

    #[test]
    fn retry_decision_depends_on_status_and_method() {
        for method in [Method::GET, Method::HEAD, Method::PUT, Method::DELETE] {
            for status in [
                StatusCode::TOO_MANY_REQUESTS,
                StatusCode::SERVICE_UNAVAILABLE,
                StatusCode::BAD_GATEWAY,
                StatusCode::GATEWAY_TIMEOUT,
            ] {
                assert!(should_retry_status(&method, status), "{method} {status}");
            }
        }
        for method in [Method::POST, Method::PATCH] {
            assert!(should_retry_status(&method, StatusCode::TOO_MANY_REQUESTS));
            assert!(should_retry_status(
                &method,
                StatusCode::SERVICE_UNAVAILABLE
            ));
            assert!(
                !should_retry_status(&method, StatusCode::BAD_GATEWAY),
                "{method}"
            );
            assert!(
                !should_retry_status(&method, StatusCode::GATEWAY_TIMEOUT),
                "{method}"
            );
        }
        assert!(!should_retry_status(
            &Method::GET,
            StatusCode::INTERNAL_SERVER_ERROR
        ));
        assert!(!should_retry_status(&Method::GET, StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn gateway_errors_are_not_replayed_for_post_and_patch() {
        use axum::{
            http::StatusCode as HttpStatus,
            routing::{delete, get, patch, post},
            Json, Router,
        };
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        type MockResponse = (
            HttpStatus,
            [(&'static str, &'static str); 1],
            Json<serde_json::Value>,
        );
        type MockFuture = std::pin::Pin<Box<dyn std::future::Future<Output = MockResponse> + Send>>;

        // Each route fails its first request with the given status, then succeeds.
        fn counted(
            hits: &Arc<AtomicUsize>,
            first: HttpStatus,
            then: HttpStatus,
        ) -> impl Fn() -> MockFuture + Clone + Send + 'static {
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                Box::pin(async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    let status = if n == 0 { first } else { then };
                    (
                        status,
                        [("Retry-After", "0")],
                        Json(
                            serde_json::json!({ "ok": true, "error": { "code": "Mock", "message": "mock" } }),
                        ),
                    )
                })
            }
        }

        let post_504 = Arc::new(AtomicUsize::new(0));
        let post_429 = Arc::new(AtomicUsize::new(0));
        let patch_502 = Arc::new(AtomicUsize::new(0));
        let get_502 = Arc::new(AtomicUsize::new(0));
        let delete_504 = Arc::new(AtomicUsize::new(0));
        let delete_404 = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1.0/post-504",
                post(counted(
                    &post_504,
                    HttpStatus::GATEWAY_TIMEOUT,
                    HttpStatus::OK,
                )),
            )
            .route(
                "/v1.0/post-429",
                post(counted(
                    &post_429,
                    HttpStatus::TOO_MANY_REQUESTS,
                    HttpStatus::OK,
                )),
            )
            .route(
                "/v1.0/patch-502",
                patch(counted(&patch_502, HttpStatus::BAD_GATEWAY, HttpStatus::OK)),
            )
            .route(
                "/v1.0/get-502",
                get(counted(&get_502, HttpStatus::BAD_GATEWAY, HttpStatus::OK)),
            )
            .route(
                "/v1.0/delete-504",
                delete(counted(
                    &delete_504,
                    HttpStatus::GATEWAY_TIMEOUT,
                    HttpStatus::NOT_FOUND,
                )),
            )
            .route(
                "/v1.0/delete-404",
                delete(counted(
                    &delete_404,
                    HttpStatus::NOT_FOUND,
                    HttpStatus::NOT_FOUND,
                )),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let cfg = AppConfig {
            graph_base_url: format!("http://{addr}/v1.0"),
            ..AppConfig::default()
        };
        let tok = crate::auth::StoredTokens {
            access_token: "retry-test-token".into(),
            refresh_token: None,
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".into(),
            tenant_id: "tid".into(),
            user_id: Some("u-1".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        };
        let client = GraphClient::new(cfg.clone(), AuthManager::from_tokens(cfg, tok)).unwrap();
        let body = serde_json::json!({ "title": "x" });

        let (post_gw, post_throttled, patch_gw, get_gw, delete_gw, delete_plain) = tokio::join!(
            client.post_json::<_, serde_json::Value>("/post-504", &body),
            client.post_json::<_, serde_json::Value>("/post-429", &body),
            client.patch_json("/patch-502", &body),
            client.get_json::<serde_json::Value>("/get-502"),
            client.delete_req("/delete-504"),
            client.delete_req("/delete-404"),
        );

        // POST + 504: one request, an error, and the hint that it may have been applied.
        let err = post_gw.unwrap_err();
        assert_eq!(post_504.load(Ordering::SeqCst), 1);
        assert!(
            format!("{err:#}")
                .contains("The request may have been applied; check before retrying."),
            "unexpected error: {err:#}"
        );
        // PATCH + 502: the same.
        let err = patch_gw.unwrap_err();
        assert_eq!(patch_502.load(Ordering::SeqCst), 1);
        assert!(format!("{err:#}").contains("The request may have been applied"));

        // POST + 429 was rejected before processing: retried and succeeds.
        assert_eq!(post_throttled.unwrap()["ok"], true);
        assert_eq!(post_429.load(Ordering::SeqCst), 2);
        // GET + 502: retried as before.
        assert_eq!(get_gw.unwrap()["ok"], true);
        assert_eq!(get_502.load(Ordering::SeqCst), 2);

        // DELETE replayed after 504 that finds the resource gone has succeeded...
        delete_gw.unwrap();
        assert_eq!(delete_504.load(Ordering::SeqCst), 2);
        // ...while a plain 404 on the first attempt is still an error without the hint.
        let err = delete_plain.unwrap_err();
        assert_eq!(delete_404.load(Ordering::SeqCst), 1);
        assert!(!format!("{err:#}").contains("may have been applied"));

        server.abort();
    }
}
