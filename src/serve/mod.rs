//! Local HTTP JSON API server (`onenote serve`, default `127.0.0.1:8793`),
//! hardened by [`bitefoundry_serve`].
//!
//! Endpoints:
//! - `GET /health`
//! - `GET /v1/whoami`
//! - `GET/POST /v1/onenote/notebooks`
//! - `GET/POST /v1/onenote/sections`
//! - `GET/POST /v1/onenote/pages`
//! - `GET/PATCH/DELETE /v1/onenote/pages/{page_key}`
//! - `POST /v1/onenote/pages/{page_key}/append`
//! - `POST /v1/onenote/pages/{page_key}/todo` (alias: `/toggle-todo`)
//! - `POST /v1/onenote/resources/download` (alias: `/pages/{page_key}/resources/download`)
//! - `GET /v1/onenote/search`
//! - `POST /mcp` (Streamable HTTP MCP; read-only unless `--mcp-allow-write`)
//!
//! (Also mounted under `/onenote/*` for ergonomic unversioned access.)

mod routes_hierarchy;
mod routes_pages;
mod types;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use anyhow::{bail, Context, Result};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use bitefoundry_serve::{
    harden_router, normalize_origin, shutdown_signal, validate_bind_and_auth, ApiError, AuthConfig,
    HardenedServeConfig, RequestGuardConfig, ServeAuth,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

pub use self::types::{
    AppendPageBody, CreateNotebookBody, CreatePageBody, CreateSectionBody, DeletePageQuery,
    DownloadResourceBody, DownloadResourceByBody, GetPageQuery, NotebooksQuery, PagesQuery,
    PatchPageBody, SearchQuery, SectionsQuery, ToggleTodoBody,
};
use crate::{config::AppConfig, graph::GraphClient, storage::Storage};

pub struct AppState {
    pub config: AppConfig,
    pub graph: GraphClient,
    pub storage: Storage,
    pub api_key: Option<String>,
    /// `--mcp-allow-write`: list and run write tools on `POST /mcp`.
    pub mcp_allow_write: bool,
    /// `--mcp-max-output-chars`; `None` keeps the kit default of 32,000.
    pub mcp_max_output_chars: Option<usize>,
}

/// Thin wrapper over [`bitefoundry_serve::ApiError`] preserving OneNote's route error wire shape
/// `{"ok": false, "error": "<message>"}`.
#[derive(Debug)]
pub(super) struct RouteError(pub(super) ApiError);

impl RouteError {
    pub(super) fn bad_request(msg: impl Into<String>) -> Self {
        Self(ApiError::bad_request(msg))
    }

    pub(super) fn not_found(msg: impl Into<String>) -> Self {
        Self(ApiError::not_found(msg))
    }

    pub(super) fn conflict(msg: impl Into<String>) -> Self {
        Self(ApiError::conflict(msg))
    }

    pub(super) fn internal(msg: impl Into<String>) -> Self {
        Self(ApiError::internal(msg))
    }
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        (
            self.0.status,
            Json(json!({ "ok": false, "error": self.0.message })),
        )
            .into_response()
    }
}

pub(super) fn onenote_api_error(err: anyhow::Error) -> RouteError {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.starts_with("ambiguous ") {
        RouteError::bad_request(msg)
    } else if lower.contains("conflict:") || lower.contains("conflict") {
        RouteError::conflict(msg)
    } else if lower.contains("not found") || lower.contains("404") {
        RouteError::not_found(msg)
    } else if lower.contains("empty")
        || lower.contains("ambiguous")
        || lower.contains("required")
        || lower.contains("out of range")
        || lower.contains("does not match")
        || lower.contains("no onenote to-do")
        || lower.contains("no embedded")
        || lower.contains("cannot specify both")
    {
        RouteError::bad_request(msg)
    } else {
        RouteError::internal(msg)
    }
}

/// Request guard configuration for the HTTP API: which `Host` values the server answers to
/// and which exact browser origins may call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeGuard {
    /// Additional allowed host names (normalised lower-case, no port, IPv6 in brackets).
    pub allowed_hosts: Vec<String>,
    /// Normalised exact origins (`scheme://host[:port]`). Empty means no browser origin is allowed.
    pub allowed_origins: Vec<String>,
}

impl Default for ServeGuard {
    fn default() -> Self {
        Self::loopback()
    }
}

impl ServeGuard {
    /// Loopback names only, no browser origins.
    pub fn loopback() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
        }
    }

    /// Loopback names plus the literal `--bind` value, extra `--allowed-host` names, and the
    /// exact `--cors-origin` list.
    pub fn new(bind: &str, extra_hosts: &[String], cors_origins: &[String]) -> Result<Self> {
        let mut guard = Self::loopback();
        for raw in std::iter::once(bind).chain(extra_hosts.iter().map(String::as_str)) {
            let host = normalize_allowed_host(raw)
                .with_context(|| format!("Invalid host name '{raw}' for the HTTP API server"))?;
            if !guard.allowed_hosts.contains(&host) {
                guard.allowed_hosts.push(host);
            }
        }
        for raw in cors_origins {
            let Some(origin) = normalize_origin(raw) else {
                bail!(
                    "Invalid --cors-origin '{raw}': expected an exact origin such as https://app.example.com (wildcards are not supported)"
                );
            };
            if !guard.allowed_origins.contains(&origin) {
                guard.allowed_origins.push(origin);
            }
        }
        Ok(guard)
    }

    fn to_request_guard_config(&self) -> RequestGuardConfig {
        RequestGuardConfig::new(true, &self.allowed_origins, StatusCode::MISDIRECTED_REQUEST)
            .with_allowed_hosts(self.allowed_hosts.iter().cloned())
    }
}

fn normalize_allowed_host(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(['/', '@', ' ', '\\', '?', '#']) {
        bail!("expected a host name or IP address");
    }
    if let Ok(ip) = trimmed.parse::<std::net::Ipv6Addr>() {
        return Ok(format!("[{ip}]"));
    }
    let parsed = url::Url::parse(&format!("http://{trimmed}"))
        .context("expected a host name or IP address")?;
    if parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        bail!("expected a host name or IP address");
    }
    match parsed.host() {
        Some(url::Host::Domain(name)) => {
            let bare = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
            if bare.is_empty() {
                bail!("expected a host name or IP address");
            }
            Ok(bare)
        }
        Some(url::Host::Ipv4(ip)) => Ok(ip.to_string()),
        Some(url::Host::Ipv6(ip)) => Ok(format!("[{ip}]")),
        None => bail!("expected a host name or IP address"),
    }
}

/// How the API key for this run was decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyPolicy {
    /// `--api-key` or `ONENOTE_API_KEY`.
    Provided(String),
    /// Loopback bind with no key: a random key is generated for this run.
    Generated,
    /// Loopback bind with `--allow-keyless`.
    Keyless,
}

fn extract_explicit_key(cli_key: Option<&str>, env_key: Option<&str>) -> Result<Option<String>> {
    let provided = match (cli_key, env_key) {
        (Some(key), _) => Some(("--api-key", key)),
        (None, Some(key)) => Some(("ONENOTE_API_KEY", key)),
        (None, None) => None,
    };
    let Some((source, key)) = provided else {
        return Ok(None);
    };
    let trimmed = key.trim();
    if trimmed.is_empty() {
        bail!(
            "{source} is empty. Pass a non-empty secret, or use `--allow-keyless` on a loopback bind to run without a key."
        );
    }
    Ok(Some(trimmed.to_string()))
}

/// Decides the key policy using [`bitefoundry_serve::validate_bind_and_auth`].
/// Pure so it can be tested without binding a socket.
pub fn resolve_key_policy(
    bind: &str,
    is_loopback: bool,
    cli_key: Option<&str>,
    env_key: Option<&str>,
    allow_keyless: bool,
) -> Result<KeyPolicy> {
    let token = extract_explicit_key(cli_key, env_key)?;
    if token.is_some() && allow_keyless {
        bail!("`--allow-keyless` cannot be combined with an API key.");
    }
    if !is_loopback && token.is_none() {
        bail!(
            "Refusing to bind non-loopback address '{bind}' without an API key. Pass `--api-key <SECRET>` or set ONENOTE_API_KEY. (ONENOTE_ALLOW_INSECURE_SERVE and `--allow-keyless` do not apply to non-loopback binds.)"
        );
    }
    let shared_opts = bitefoundry_serve::ServeOptions {
        bind: if is_loopback {
            bitefoundry_serve::DEFAULT_BIND.to_string()
        } else {
            bind.to_string()
        },
        port: 0,
        token,
        allow_keyless,
        allowed_origins: Vec::new(),
        accept_x_api_key: true,
        foreign_host_status: StatusCode::MISDIRECTED_REQUEST,
    };
    let (_addr, auth) = validate_bind_and_auth(&shared_opts)?;
    Ok(match auth {
        ServeAuth::Token(tok) => KeyPolicy::Provided(tok),
        ServeAuth::GeneratedToken(_) => KeyPolicy::Generated,
        ServeAuth::Keyless => KeyPolicy::Keyless,
    })
}

/// Options for [`run`].
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub bind: String,
    pub port: u16,
    /// `--api-key` / `--token`.
    pub api_key: Option<String>,
    /// `--allow-keyless`: run a loopback server without a key.
    pub allow_keyless: bool,
    /// Extra `Host` values to answer to (`--allowed-host`).
    pub allowed_hosts: Vec<String>,
    /// Exact browser origins allowed to call the API (`--cors-origin`).
    pub cors_origins: Vec<String>,
    /// `--mcp-allow-write`.
    pub mcp_allow_write: bool,
    /// `--mcp-max-output-chars`.
    pub mcp_max_output_chars: Option<usize>,
}

fn onenote_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/notebooks",
            get(routes_hierarchy::list_notebooks).post(routes_hierarchy::create_notebook),
        )
        .route(
            "/sections",
            get(routes_hierarchy::list_sections).post(routes_hierarchy::create_section),
        )
        .route(
            "/pages",
            get(routes_pages::list_pages).post(routes_pages::create_page),
        )
        .route(
            "/pages/{page_key}",
            get(routes_pages::get_page)
                .patch(routes_pages::patch_page)
                .delete(routes_pages::delete_page),
        )
        .route("/pages/{page_key}/append", post(routes_pages::append_page))
        .route("/pages/{page_key}/todo", post(routes_pages::toggle_todo))
        .route(
            "/pages/{page_key}/toggle-todo",
            post(routes_pages::toggle_todo),
        )
        .route(
            "/resources/download",
            post(routes_pages::download_resource_by_body),
        )
        .route(
            "/pages/{page_key}/resources/download",
            post(routes_pages::download_resource),
        )
        .route("/search", get(routes_hierarchy::search_pages))
}

/// Router with the loopback-default guard: loopback `Host` names only and no browser origins.
pub fn build_router(state: Arc<AppState>) -> Router {
    build_router_with_guard(state, ServeGuard::loopback())
}

/// Router hardened with [`bitefoundry_serve::harden_router`]: DNS-rebinding `Host` guard (`421`),
/// `Origin` / `Sec-Fetch-Site` CSRF guard (`403`), exact-origin CORS, and constant-time Bearer /
/// `x-api-key` auth (`401`, exempting `/health` and `OPTIONS`).
pub fn build_router_with_guard(state: Arc<AppState>, guard: ServeGuard) -> Router {
    let auth = match state.api_key.as_deref() {
        Some(tok) => ServeAuth::Token(tok.trim().to_string()),
        None => ServeAuth::Keyless,
    };
    let hardened_cfg = HardenedServeConfig::new(
        guard.to_request_guard_config(),
        AuthConfig::new(auth).with_accept_x_api_key(true),
    );

    let mcp = crate::mcp::http_router(
        state.config.clone(),
        state.graph.clone(),
        state.storage.clone(),
        state.mcp_allow_write,
        state.mcp_max_output_chars,
    );
    let inner = Router::new()
        .route("/health", get(health))
        .route("/v1/whoami", get(whoami))
        .nest("/v1/onenote", onenote_routes())
        .nest("/onenote", onenote_routes())
        .with_state(state)
        .merge(mcp);

    harden_router(inner, &hardened_cfg)
}

pub async fn run(
    config: AppConfig,
    graph: GraphClient,
    storage: Storage,
    options: ServeOptions,
) -> Result<()> {
    let bind = options.bind.trim();
    let env_key = std::env::var("ONENOTE_API_KEY").ok();
    let explicit_key = extract_explicit_key(options.api_key.as_deref(), env_key.as_deref())?;

    let shared_opts = bitefoundry_serve::ServeOptions {
        bind: bind.to_string(),
        port: options.port,
        token: explicit_key,
        allow_keyless: options.allow_keyless,
        allowed_origins: options.cors_origins.clone(),
        accept_x_api_key: true,
        foreign_host_status: StatusCode::MISDIRECTED_REQUEST,
    };
    let (addr, auth) =
        validate_bind_and_auth(&shared_opts).context("Invalid HTTP API server configuration")?;
    let guard = ServeGuard::new(bind, &options.allowed_hosts, &options.cors_origins)?;

    let state = Arc::new(AppState {
        config,
        graph,
        storage,
        api_key: auth.token().map(str::to_string),
        mcp_allow_write: options.mcp_allow_write,
        mcp_max_output_chars: options.mcp_max_output_chars,
    });
    let app = build_router_with_guard(state, guard);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("Failed to bind HTTP server on {addr}"))?;
    let local_addr = listener.local_addr().unwrap_or(addr);

    // Everything below goes to stderr; stdout stays free for callers.
    eprintln!(
        "onenote HTTP API server listening on http://{local_addr} (v{})",
        env!("CARGO_PKG_VERSION")
    );
    match &auth {
        ServeAuth::GeneratedToken(key) => {
            eprintln!(
                "API key generated for this run (shown once). Send it with every /v1 request:"
            );
            eprintln!("  Authorization: Bearer {key}");
            eprintln!(
                "Use --api-key <SECRET> or ONENOTE_API_KEY to choose the key, or --allow-keyless to run without one."
            );
        }
        ServeAuth::Token(_) => {
            eprintln!("API key required (Authorization: Bearer <key> or x-api-key).");
        }
        ServeAuth::Keyless => {
            eprintln!(
                "Warning: running without an API key (--allow-keyless). Any local process can read, edit and delete your notebooks through this server."
            );
        }
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server error")?;
    Ok(())
}

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "onenote-cli",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn whoami(State(state): State<Arc<AppState>>) -> Result<Json<Value>, RouteError> {
    let me = state.graph.get_me().await.map_err(onenote_api_error)?;
    Ok(Json(json!({ "ok": true, "user": me })))
}
