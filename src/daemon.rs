//! Optional ultra-lightweight single-instance background sync daemon (`onenote daemon`)
//! backed by [`bitefoundry_runtime::daemon`].

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{bail, Result};
use bitefoundry_runtime::daemon::{
    ensure_daemon_started_with_exit_handler, is_daemon_alive_fast_at as rt_is_daemon_alive_fast_at,
    nudge_daemon_at as rt_nudge_daemon_at, query_daemon_status_at as rt_query_daemon_status_at,
    stop_daemon_at as rt_stop_daemon_at, try_connect_tui_at as rt_try_connect_tui_at,
    DaemonBackend, DaemonBindOutcome, DaemonHost, DaemonHostConfig, DaemonPaths, DaemonStartConfig,
    DaemonStatus as RuntimeDaemonStatus, IpcTransportConfig, ScopeMatchPolicy, SyncStatusSnapshot,
    TuiConnectOptions,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    auth::AuthManager,
    config::AppConfig,
    graph::GraphClient,
    models::CoreEvent,
    storage::Storage,
    sync::{self, FocusTarget, SyncCommand, SyncController},
};

const SCOPE_POLICY: ScopeMatchPolicy = ScopeMatchPolicy::RequireDaemonScopeWhenExpected;

fn daemon_paths_for(dir: &Path) -> DaemonPaths {
    DaemonPaths::prefixed(dir, "onenote")
}

fn current_daemon_paths() -> DaemonPaths {
    daemon_paths_for(&crate::config::config_dir())
}

fn ipc_transport_config() -> IpcTransportConfig {
    IpcTransportConfig::new("onenote-cli", "onenote-daemon.sock")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub transport: Option<String>,
    pub endpoint: Option<String>,
    pub user_id: Option<String>,
    pub uptime_secs: Option<u64>,
    pub attached_clients: usize,
    pub sync_busy: bool,
    pub sync_summary: String,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

impl From<RuntimeDaemonStatus> for DaemonStatus {
    fn from(rt: RuntimeDaemonStatus) -> Self {
        Self {
            running: rt.running,
            pid: rt.pid,
            version: rt.version,
            transport: rt.transport,
            endpoint: rt.endpoint,
            user_id: rt.scope,
            uptime_secs: rt.uptime_secs,
            attached_clients: rt.attached_clients,
            sync_busy: rt.sync_busy,
            sync_summary: rt.sync_summary,
            last_sync_at: rt.last_sync_at,
            last_error: rt.last_error,
        }
    }
}

/// Handle returned when a TUI client attaches to a live background sync daemon.
pub struct TuiDaemonConnection {
    pub sync_ctrl: SyncController,
    pub events_rx: mpsc::UnboundedReceiver<CoreEvent>,
    pub status: DaemonStatus,
}

struct OnenoteDaemonBackend {
    storage: Storage,
    sync_ctrl: SyncController,
    client_focuses: Arc<Mutex<HashMap<u64, FocusTarget>>>,
}

impl OnenoteDaemonBackend {
    fn new(storage: Storage, sync_ctrl: SyncController) -> Self {
        Self {
            storage,
            sync_ctrl,
            client_focuses: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn load_cached_hierarchy_event(&self) -> Option<CoreEvent> {
        let notebooks = self.storage.list_onenote_notebooks().ok()?;
        if notebooks.is_empty() {
            return None;
        }
        let section_groups = self.storage.list_onenote_section_groups().ok()?;
        let sections = self.storage.list_onenote_sections(None).ok()?;
        Some(CoreEvent::OnenoteHierarchyUpdated {
            notebooks,
            section_groups,
            sections,
        })
    }
}

impl DaemonBackend<SyncCommand, FocusTarget, CoreEvent> for OnenoteDaemonBackend {
    fn on_command(&self, cmd: SyncCommand) -> std::result::Result<(), String> {
        if !matches!(cmd, SyncCommand::Shutdown) {
            self.sync_ctrl.request(cmd);
        }
        Ok(())
    }

    fn on_focus(&self, client_id: Option<u64>, focus: FocusTarget) {
        if let Some(id) = client_id {
            if let Ok(mut map) = self.client_focuses.lock() {
                map.insert(id, focus.clone());
            }
        }
        self.sync_ctrl.set_focus(focus);
    }

    fn apply_event_to_status(&self, ev: &CoreEvent, status: &mut SyncStatusSnapshot) {
        match ev {
            CoreEvent::SyncStateChanged { busy, summary } => {
                status.sync_busy = *busy;
                status.sync_summary = summary.clone();
            }
            CoreEvent::ProfileLoaded(_)
            | CoreEvent::OnenoteHierarchyUpdated { .. }
            | CoreEvent::OnenotePagesUpdated { .. }
            | CoreEvent::OnenotePageDetailUpdated(_) => {
                status.last_sync_at = Some(chrono::Utc::now().to_rfc3339());
                status.last_error = None;
            }
            CoreEvent::SyncError(err) => {
                status.last_error = Some(err.clone());
            }
        }
    }

    fn on_client_attached(&self, _client_id: u64, status: &RuntimeDaemonStatus) -> Vec<CoreEvent> {
        self.sync_ctrl.notify_activity();
        let mut replay = Vec::new();
        if let Some(err) = status.last_error.clone() {
            replay.push(CoreEvent::SyncError(err));
        }
        if let Some(hierarchy) = self.load_cached_hierarchy_event() {
            replay.push(hierarchy);
        }
        replay
    }

    fn on_client_detached(&self, client_id: u64, remaining_clients: usize) {
        let fallback_focus = self.client_focuses.lock().ok().and_then(|mut map| {
            map.remove(&client_id);
            map.values()
                .find(|f| **f != FocusTarget::default())
                .cloned()
        });
        if let Some(focus) = fallback_focus {
            self.sync_ctrl.set_focus(focus);
        } else if remaining_clients == 0 {
            self.sync_ctrl.set_focus(FocusTarget::default());
        }
        if remaining_clients == 0 {
            let storage = self.storage.clone();
            tokio::task::spawn_blocking(move || storage.shrink_memory());
        }
    }

    fn on_subscriber_lagged(&self, _skipped: u64) -> Vec<CoreEvent> {
        let Ok(notebooks) = self.storage.list_onenote_notebooks() else {
            return Vec::new();
        };
        let Ok(section_groups) = self.storage.list_onenote_section_groups() else {
            return Vec::new();
        };
        let Ok(sections) = self.storage.list_onenote_sections(None) else {
            return Vec::new();
        };
        vec![CoreEvent::OnenoteHierarchyUpdated {
            notebooks,
            section_groups,
            sections,
        }]
    }

    fn on_shutdown(&self) {
        self.sync_ctrl.request(SyncCommand::Shutdown);
    }
}

/// Fast (<0.5ms) local check whether a live daemon state file exists for `expected_user_id` (if known).
pub fn is_daemon_alive_fast(_cfg: &AppConfig, expected_user_id: Option<&str>) -> bool {
    is_daemon_alive_fast_at(&current_daemon_paths(), expected_user_id)
}

fn is_daemon_alive_fast_at(paths: &DaemonPaths, expected_user_id: Option<&str>) -> bool {
    rt_is_daemon_alive_fast_at(
        paths,
        &ipc_transport_config(),
        Some(env!("CARGO_PKG_VERSION")),
        expected_user_id,
        SCOPE_POLICY,
    )
}

/// Queries live daemon status over IPC (cleaning up stale state files if unreachable).
pub async fn query_daemon_status(_cfg: &AppConfig) -> Result<DaemonStatus> {
    query_daemon_status_at(&current_daemon_paths()).await
}

async fn query_daemon_status_at(paths: &DaemonPaths) -> Result<DaemonStatus> {
    Ok(rt_query_daemon_status_at(paths, &ipc_transport_config())
        .await?
        .into())
}

/// Ensures the background daemon process is running, spawning `<current_exe> daemon run` detached if needed.
pub async fn ensure_daemon_started(cfg: &AppConfig) -> Result<DaemonStatus> {
    ensure_daemon_started_at(cfg, &current_daemon_paths(), false).await
}

/// Like [`ensure_daemon_started`], for TUI auto-start: a daemon spawned here exits after idling
/// with no attached clients.
pub async fn ensure_daemon_auto_started(cfg: &AppConfig) -> Result<DaemonStatus> {
    ensure_daemon_started_at(cfg, &current_daemon_paths(), true).await
}

async fn ensure_daemon_started_at(
    cfg: &AppConfig,
    paths: &DaemonPaths,
    auto: bool,
) -> Result<DaemonStatus> {
    let mut start_cfg = DaemonStartConfig::new()
        .with_expected_version(env!("CARGO_PKG_VERSION"))
        .with_scope_policy(SCOPE_POLICY);
    if auto {
        start_cfg = start_cfg.auto_spawned();
    }
    let cfg_clone = cfg.clone();
    let status = ensure_daemon_started_with_exit_handler(
        paths,
        &ipc_transport_config(),
        &start_cfg,
        move |_exit| async move {
            if let Ok(auth) = AuthManager::new(cfg_clone) {
                if auth.current_tokens().await.is_none() {
                    return Some("Not logged in. Run 'onenote login' first.".to_string());
                }
            }
            None
        },
    )
    .await?;
    Ok(status.into())
}

/// Gracefully stops the running background daemon over IPC, if running.
pub async fn stop_daemon(_cfg: &AppConfig) -> Result<bool> {
    stop_daemon_at(&current_daemon_paths()).await
}

async fn stop_daemon_at(paths: &DaemonPaths) -> Result<bool> {
    rt_stop_daemon_at(paths, &ipc_transport_config()).await
}

/// Sends a single fire-and-forget `SyncCommand` (or optional focus update) to the running daemon.
pub async fn nudge_daemon(
    _cfg: &AppConfig,
    cmd: Option<SyncCommand>,
    focus: Option<FocusTarget>,
) -> Result<bool> {
    nudge_daemon_at(&current_daemon_paths(), cmd, focus).await
}

async fn nudge_daemon_at(
    paths: &DaemonPaths,
    cmd: Option<SyncCommand>,
    focus: Option<FocusTarget>,
) -> Result<bool> {
    rt_nudge_daemon_at(paths, &ipc_transport_config(), cmd, focus).await
}

/// Attempts to attach a TUI session to a running daemon, returning a forwarding `SyncController` and live `CoreEvent` stream.
pub async fn try_connect_tui(
    cfg: &AppConfig,
    expected_user_id: Option<&str>,
) -> Option<TuiDaemonConnection> {
    try_connect_tui_at(cfg, &current_daemon_paths(), expected_user_id).await
}

async fn try_connect_tui_at(
    _cfg: &AppConfig,
    paths: &DaemonPaths,
    expected_user_id: Option<&str>,
) -> Option<TuiDaemonConnection> {
    let options = TuiConnectOptions::new()
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_scope(expected_user_id)
        .with_scope_policy(SCOPE_POLICY);
    let client = rt_try_connect_tui_at::<SyncCommand, FocusTarget, CoreEvent>(
        paths,
        &ipc_transport_config(),
        &options,
    )
    .await?;
    let channels = client.into_channels(FocusTarget::default(), |cmd| {
        // Never kill the shared background daemon when a single TUI client closes.
        !matches!(cmd, SyncCommand::Shutdown)
    });
    Some(TuiDaemonConnection {
        sync_ctrl: SyncController::from_channels(channels.focus_tx, channels.cmd_tx),
        events_rx: channels.events_rx,
        status: channels.status.into(),
    })
}

/// Runs the background sync daemon in the foreground until a `Shutdown` RPC or Ctrl+C arrives.
pub async fn run_daemon_foreground(cfg: AppConfig) -> Result<()> {
    let auth = AuthManager::new(cfg.clone())?;
    let (graph, user_id) = daemon_cache_identity(&cfg, auth).await?;
    let storage = Storage::open(&crate::config::db_path(user_id.as_deref()))?;

    let paths = current_daemon_paths();
    run_daemon_inner(cfg, paths, graph, storage, user_id, true, true).await
}

/// Graph client and cache user for the daemon, resolved exactly as the CLI/TUI
/// does (token claim, identity map, then `GET /me`) so both open the same cache
/// file. When the account cannot be identified this fails instead of syncing
/// into the anonymous bucket.
async fn daemon_cache_identity(
    cfg: &AppConfig,
    auth: AuthManager,
) -> Result<(GraphClient, Option<String>)> {
    if auth.current_tokens().await.is_none() {
        bail!("Not logged in. Run 'onenote login' first.");
    }
    let graph = GraphClient::new(cfg.clone(), auth.clone())?;
    let (user_id, _source) = crate::graph::resolve_cache_user_id(
        &auth,
        &graph,
        crate::graph::IdentityMode::AllowNetwork,
    )
    .await?;
    let graph = match &user_id {
        Some(uid) => graph.with_my_user_id(uid.clone()),
        None => graph,
    };
    Ok((graph, user_id))
}

async fn run_daemon_inner(
    cfg: AppConfig,
    paths: DaemonPaths,
    graph: GraphClient,
    storage: Storage,
    user_id: Option<String>,
    run_bootstrap: bool,
    enable_signals: bool,
) -> Result<()> {
    let (engine_event_tx, engine_event_rx) = mpsc::unbounded_channel::<CoreEvent>();
    let sync_ctrl = sync::spawn_sync_engine(cfg, graph, storage.clone(), engine_event_tx);
    if run_bootstrap {
        sync_ctrl.request(SyncCommand::Bootstrap);
    }

    run_daemon_with_engine(
        paths,
        user_id,
        storage,
        sync_ctrl,
        engine_event_rx,
        enable_signals,
    )
    .await
}

async fn run_daemon_with_engine(
    paths: DaemonPaths,
    user_id: Option<String>,
    storage: Storage,
    sync_ctrl: SyncController,
    engine_event_rx: mpsc::UnboundedReceiver<CoreEvent>,
    enable_signals: bool,
) -> Result<()> {
    let host_cfg = DaemonHostConfig::new(paths, ipc_transport_config(), env!("CARGO_PKG_VERSION"))
        .with_scope(user_id)
        .with_signals(enable_signals)
        .with_idle_shutdown_after(bitefoundry_runtime::daemon::auto_spawn_idle_shutdown());
    let backend = OnenoteDaemonBackend::new(storage, sync_ctrl.clone());
    match DaemonHost::try_bind(host_cfg, backend).await? {
        DaemonBindOutcome::AlreadyRunning(_) => {
            sync_ctrl.request(SyncCommand::Shutdown);
            Ok(())
        }
        DaemonBindOutcome::Bound(host) => host.serve_with_events(engine_event_rx).await,
    }
}

#[cfg(test)]
#[path = "daemon_tests.rs"]
mod tests;
