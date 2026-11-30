//! External token brokers (`ONENOTE_ACCESS_TOKEN`, `ONENOTE_TOKEN_FILE`, `ONENOTE_TOKEN_REFRESH_CMD`)
//! backed by [`bitefoundry_auth::ExternalTokenBroker`].

use std::path::Path;

use anyhow::{bail, Context, Result};
use bitefoundry_auth::{parse_external_token_payload, ExternalTokenSource, ResolvedExternalToken};

use crate::config::AppConfig;

use super::jwt::stored_tokens_from_jwt;
use super::{AuthManager, StoredTokens};

impl AuthManager {
    pub(super) fn has_refresh_cmd(&self) -> bool {
        self.external.has_refresh_cmd()
    }

    pub(super) fn external_refresh_skew_secs(&self) -> i64 {
        (self.config.token_refresh_mins.min(1440) * 60) as i64
    }

    pub(super) async fn run_external_refresh_cmd(
        &self,
        current: Option<&StoredTokens>,
        allow_cooldown: bool,
    ) -> Result<StoredTokens> {
        let current_ext = current.map(|tok| {
            let source = match tok.auth_mode.as_str() {
                "token_file" => self
                    .config
                    .resolved_token_file()
                    .map(ExternalTokenSource::TokenFile)
                    .unwrap_or(ExternalTokenSource::RefreshCmd),
                "env_token" => ExternalTokenSource::Env,
                _ => ExternalTokenSource::RefreshCmd,
            };
            ResolvedExternalToken {
                access_token: tok.access_token.clone(),
                refresh_token: tok.refresh_token.clone(),
                expires_at_unix: Some(tok.expires_at),
                client_id: Some(tok.client_id.clone()),
                tenant_id: Some(tok.tenant_id.clone()),
                source,
            }
        });
        let refreshed = self
            .external
            .refresh_via_command(current_ext.as_ref(), allow_cooldown)
            .await?;
        let auth_mode = match refreshed.source {
            ExternalTokenSource::TokenFile(_) => "token_file",
            ExternalTokenSource::Env => "env_token",
            ExternalTokenSource::RefreshCmd => "refresh_cmd",
        };
        let stored = stored_from_resolved_external(refreshed, auth_mode, &self.config);
        if auth_mode == "refresh_cmd" {
            *self.tokens.write().await = Some(stored.clone());
        }
        Ok(stored)
    }
}

pub(super) fn stored_from_resolved_external(
    resolved: ResolvedExternalToken,
    auth_mode: &str,
    config: &AppConfig,
) -> StoredTokens {
    let mut tok = stored_tokens_from_jwt(
        &resolved.access_token,
        resolved.refresh_token,
        resolved.expires_at_unix,
        &config.client_id,
        &config.tenant_id,
        auth_mode,
    );
    if let Some(cid) = resolved.client_id {
        tok.client_id = cid;
    }
    if let Some(tid) = resolved.tenant_id {
        tok.tenant_id = tid;
    }
    tok
}

pub(super) fn env_client_secret() -> Option<String> {
    for key in ["ONENOTE_CLIENT_SECRET", "AZURE_CLIENT_SECRET"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
pub(super) fn env_access_token_from_str(raw: &str, config: &AppConfig) -> Option<StoredTokens> {
    let resolved = parse_external_token_payload(raw, ExternalTokenSource::Env).ok()?;
    Some(stored_from_resolved_external(resolved, "env_token", config))
}

/// Reads an external access token (raw JWT or JSON from Azure CLI / `StoredTokens`)
/// from `path`, normalizing BOM, optional `Bearer ` prefix, and JWT claims.
pub fn read_external_token_file(path: &Path, config: &AppConfig) -> Result<StoredTokens> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read external token file: {}", path.display()))?;
    let cleaned = raw.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        bail!("Token file is empty: {}", path.display());
    }
    let resolved =
        parse_external_token_payload(cleaned, ExternalTokenSource::TokenFile(path.to_path_buf()))?;
    Ok(stored_from_resolved_external(
        resolved,
        "token_file",
        config,
    ))
}

pub(super) fn format_local_exp(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => ts.to_string(),
    }
}
