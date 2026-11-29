//! Runtime initialization, cache identity resolution, cursor freshness, and pagination helpers.

use anyhow::{bail, Result};

use crate::{
    auth::AuthManager,
    config::{self, AppConfig},
    daemon,
    graph::GraphClient,
    models::OnenoteScope,
    storage::Storage,
    sync,
};

pub(crate) use crate::graph::{resolve_cache_user_id, IdentityMode, IdentitySource};
pub(crate) use crate::ops::cursor::{
    notebooks_cache_synced_at, page_slice, pages_cache_synced_at, sections_cache_synced_at,
};

pub async fn open_runtime(
    cfg: &AppConfig,
    require_auth: bool,
) -> Result<(AuthManager, GraphClient, Storage)> {
    open_runtime_inner(cfg, require_auth, IdentityMode::AllowNetwork).await
}

pub(crate) async fn open_mcp_runtime(
    cfg: &AppConfig,
    mode: IdentityMode,
) -> Result<(GraphClient, Storage)> {
    let (_auth, graph, storage) = open_runtime_inner(cfg, false, mode).await?;
    Ok((graph, storage))
}

pub(super) async fn open_runtime_inner(
    cfg: &AppConfig,
    require_auth: bool,
    mode: IdentityMode,
) -> Result<(AuthManager, GraphClient, Storage)> {
    let auth = AuthManager::new(cfg.clone())?;
    if require_auth {
        let _ = auth.valid_access_token().await?;
    }
    let graph = GraphClient::new(cfg.clone(), auth.clone())?;
    let (user_id, _source) = resolve_cache_user_id(&auth, &graph, mode).await?;
    let graph = if let Some(ref uid) = user_id {
        graph.with_my_user_id(uid.clone())
    } else {
        graph
    };
    let db_file = config::db_path(user_id.as_deref());
    let storage = Storage::open(&db_file)?;
    Ok((auth, graph, storage))
}

pub(crate) fn next_cursor(offset: usize, limit: usize, has_more: Option<bool>) -> Option<String> {
    (has_more == Some(true)).then(|| offset.saturating_add(limit).to_string())
}

pub(crate) fn parse_mcp_cursor(args: &serde_json::Value) -> Result<usize> {
    match args.get("cursor") {
        None | Some(serde_json::Value::Null) => Ok(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<usize>().map_err(|_| {
            anyhow::anyhow!(
                "Invalid cursor: pass the next_cursor value from the previous response."
            )
        }),
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Invalid cursor: pass the next_cursor value from the previous response."
                )
            }),
        Some(_) => bail!("Invalid cursor: pass the next_cursor value from the previous response."),
    }
}

pub(crate) async fn nudge_live_daemon(
    cfg: &AppConfig,
    graph: &GraphClient,
    cmd: sync::SyncCommand,
) {
    if daemon::is_daemon_alive_fast(cfg, graph.my_user_id()) {
        let _ = daemon::nudge_daemon(cfg, Some(cmd), None).await;
    }
}

pub fn build_onenote_scope_from_args(
    group_id: Option<&str>,
    site_id: Option<&str>,
) -> Result<OnenoteScope> {
    let g = group_id.map(str::trim).filter(|s| !s.is_empty());
    let s = site_id.map(str::trim).filter(|s| !s.is_empty());
    match (g, s) {
        (Some(_), Some(_)) => bail!("Cannot specify both --group and --site at the same time."),
        (Some(gid), None) => Ok(OnenoteScope::Group {
            group_id: gid.to_string(),
            group_name: None,
        }),
        (None, Some(sid)) => Ok(OnenoteScope::Site {
            site_id: sid.to_string(),
            site_name: None,
        }),
        (None, None) => Ok(OnenoteScope::Me),
    }
}
