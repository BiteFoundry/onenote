//! Microsoft Graph v1.0 client for OneNote notebooks, section groups, sections, pages, and resources.

pub mod client;
pub mod copy;
pub mod media;
pub mod onenote;

use std::{
    collections::{HashSet, VecDeque},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::sync::Semaphore;

use crate::{
    auth::AuthManager,
    config::{self, AppConfig},
};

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

    fn charge(&self, now: Instant, limit: usize) -> bool {
        let mut requests = self.requests(now);
        if requests.len() >= limit {
            return false;
        }
        requests.push_back(now);
        true
    }
}

#[derive(Clone)]
struct RequestAllowance {
    budget: AutomaticRequestBudget,
    minimum_time: Instant,
    limit: usize,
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
    auth: AuthManager,
    config: AppConfig,
    http: reqwest::Client,
    operation_http: reqwest::Client,
    my_user_id: Option<String>,
    cached_my_user_id: Arc<OnceLock<String>>,
    resolve_user_mutex: Arc<tokio::sync::Mutex<()>>,
    request_semaphore: Arc<Semaphore>,
    http_requests_total: Arc<AtomicU64>,
    in_flight_requests: Arc<AtomicUsize>,
    max_in_flight_requests: Arc<AtomicUsize>,
    /// Section keys (`"{scope_key}|{section_id}"`) whose page requests
    /// rejected `pagelevel=true` with a 400. Tracked per section so one
    /// section's rejection never flattens subpages in the others.
    pagelevel_unsupported_sections: Arc<RwLock<HashSet<String>>>,
    request_allowance: Option<RequestAllowance>,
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

pub(crate) const UNKNOWN_IDENTITY_MSG: &str = "Unknown identity: the current token carries no user ID and no identity is recorded for it, so the local cache cannot be selected. Run `onenote whoami` once while online (MCP: call the whoami tool), then retry.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityMode {
    LocalOnly,
    AllowNetwork,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentitySource {
    NoToken,
    Token,
    IdentityMap,
    GraphMe,
}

/// Selects the cache bucket for the current token: token claim, then the local
/// identity map, then `GET /me`. Shared by the CLI/TUI/MCP runtime and the daemon
/// so they all open the same database file.
pub(crate) async fn resolve_cache_user_id(
    auth: &AuthManager,
    graph: &GraphClient,
    mode: IdentityMode,
) -> Result<(Option<String>, IdentitySource)> {
    let Some(tok) = auth.current_tokens().await else {
        return Ok((None, IdentitySource::NoToken));
    };
    if let Some(id) = tok
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        return Ok((Some(id.to_string()), IdentitySource::Token));
    }
    if let Some(id) = config::lookup_identity(&tok.access_token) {
        return Ok((Some(id), IdentitySource::IdentityMap));
    }
    if mode == IdentityMode::LocalOnly {
        bail!("{UNKNOWN_IDENTITY_MSG}");
    }
    let id = graph
        .require_my_user_id()
        .await
        .context(
            "Cannot select a cache for the current token: GET /me failed, so the signed-in account is unknown.",
        )?;
    let trimmed = id.trim();
    if trimmed.is_empty() {
        bail!(
            "Cannot select a cache for the current token: GET /me failed, so the signed-in account is unknown."
        );
    }
    let _ = config::record_identity(&tok.access_token, trimmed);
    Ok((Some(trimmed.to_string()), IdentitySource::GraphMe))
}
