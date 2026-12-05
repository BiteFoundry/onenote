//! Core HTTP transport, resilience (401 refresh-retry, 429/502/503/504 Retry-After backoff),
//! `$batch` execution, single-flight `/me` profile resolution, and streaming downloads.

mod requests;
mod transport;

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::{auth::AuthManager, config::AppConfig, models::UserProfile};

#[cfg(test)]
pub(crate) use transport::parse_retry_after_secs;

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

    pub(in crate::graph) fn charge(&self, now: Instant, limit: usize) -> bool {
        let mut requests = self.requests(now);
        if requests.len() >= limit {
            return false;
        }
        requests.push_back(now);
        true
    }
}

#[derive(Clone)]
pub(in crate::graph) struct RequestAllowance {
    pub(in crate::graph) budget: AutomaticRequestBudget,
    pub(in crate::graph) minimum_time: Instant,
    pub(in crate::graph) limit: usize,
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
    pub(super) operation_http: Arc<OnceLock<reqwest::Client>>,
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

fn http_builder() -> Result<reqwest::ClientBuilder> {
    Ok(crate::http::client_builder()?
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30)))
}

impl GraphClient {
    pub fn new(config: AppConfig, auth: AuthManager) -> Result<Self> {
        let http = http_builder()?.build()?;
        Ok(Self {
            auth,
            config,
            http,
            operation_http: Arc::new(OnceLock::new()),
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

    /// No-redirect, no-retry client for operation polling, built on first use.
    pub(super) fn operation_http(&self) -> Result<&reqwest::Client> {
        if let Some(client) = self.operation_http.get() {
            return Ok(client);
        }
        let client = http_builder()?
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(self.operation_http.get_or_init(|| client))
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

pub(super) const MAX_BATCH_SIZE: usize = 20;
pub(super) const MAX_THROTTLE_RETRIES: usize = 3;
pub(super) const MAX_RETRY_AFTER_SECS: u64 = 30;
pub(super) const STANDARD_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const MEDIA_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

pub(super) struct ActiveRequest<'a> {
    pub(super) _permit: tokio::sync::SemaphorePermit<'a>,
    pub(super) graph: &'a GraphClient,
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
pub(super) struct BatchResponseEnvelope {
    #[serde(default)]
    pub(super) responses: Vec<BatchSubResponse>,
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
pub(super) struct GraphUser {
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
