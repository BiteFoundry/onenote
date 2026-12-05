//! Microsoft Graph v1.0 client for OneNote notebooks, section groups, sections, pages, and resources.

pub mod client;
pub mod copy;
pub mod media;
pub mod onenote;

use anyhow::{bail, Context, Result};

use crate::{auth::AuthManager, config};

pub(crate) use client::{AutomaticRequestBudget, AutomaticRequestBudgetExhausted};
pub use client::{GraphClient, GRAPH_API_ERROR_PREFIX, MAX_CONCURRENT_GRAPH_REQUESTS};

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
    // Choosing a cache for a local-only call must not refresh, upgrade or save any token.
    let tok = if mode == IdentityMode::LocalOnly {
        auth.resolve_current_tokens_raw().await
    } else {
        auth.current_tokens().await
    };
    let Some(tok) = tok else {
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
