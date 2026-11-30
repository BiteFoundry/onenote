//! External token brokers (`ONENOTE_ACCESS_TOKEN`, `ONENOTE_TOKEN_FILE`, `ONENOTE_TOKEN_REFRESH_CMD`).

use std::{path::Path, sync::atomic::Ordering};

use anyhow::{anyhow, bail, Context, Result};

use crate::config::AppConfig;

use super::jwt::{
    parse_jwt_claims, stored_tokens_from_jwt, stored_tokens_from_jwt_with_claims,
    strip_bearer_prefix,
};
use super::{
    AuthManager, StoredTokens, EXTERNAL_REFRESH_TIMEOUT, REFRESH_CMD_FAILURE_COOLDOWN,
    REFRESH_CMD_WARNED,
};

impl AuthManager {
    pub(super) fn has_refresh_cmd(&self) -> bool {
        !self.config.token_refresh_cmd.trim().is_empty()
    }

    pub(super) fn external_refresh_skew_secs(&self) -> i64 {
        (self.config.token_refresh_mins.min(1440) * 60) as i64
    }

    pub(super) async fn run_external_refresh_cmd(
        &self,
        current: Option<&StoredTokens>,
        allow_cooldown: bool,
    ) -> Result<StoredTokens> {
        let _lock = self.refresh_mutex.lock().await;
        let skew_secs = self.external_refresh_skew_secs();
        let old_token = current.map(|c| c.access_token.as_str());
        let token_file = self.config.resolved_token_file();

        // Double-check if another concurrent task/process already refreshed `token_file`.
        if let Some(ref path) = token_file {
            if let Ok(reloaded) = self.cached_external_token_file(path) {
                if !reloaded.is_expired_soon(skew_secs.min(60))
                    && Some(reloaded.access_token.as_str()) != old_token
                {
                    return Ok(reloaded);
                }
            }
        } else if let Some(mem) = self.tokens.read().await.clone() {
            if mem.auth_mode == "refresh_cmd"
                && !mem.is_expired_soon(skew_secs.min(60))
                && Some(mem.access_token.as_str()) != old_token
            {
                return Ok(mem);
            }
        }

        if allow_cooldown {
            if let Some(cur) = current {
                if !cur.is_expired_soon(0) {
                    if let Ok(guard) = self.refresh_cmd_cooldown_until.lock() {
                        if let Some(until) = *guard {
                            if std::time::Instant::now() < until {
                                return Ok(cur.clone());
                            }
                        }
                    }
                }
            }
        }

        let cmd_str = self.config.token_refresh_cmd.trim();
        let exec_res = execute_external_refresh_shell(cmd_str, token_file.as_deref()).await;

        match exec_res {
            Ok(stdout) => {
                self.invalidate_file_token_cache();
                let parsed = if let Some(ref path) = token_file {
                    if path.exists() {
                        match self.cached_external_token_file(path) {
                            Ok(file_tok)
                                if Some(file_tok.access_token.as_str()) != old_token
                                    || stdout.trim().is_empty() =>
                            {
                                Ok(file_tok)
                            }
                            Ok(file_tok) => match parse_external_token_str(
                                &stdout,
                                "refresh_cmd",
                                &self.config,
                                "token_refresh_cmd stdout",
                            ) {
                                Ok(stdout_tok) => {
                                    *self.tokens.write().await = Some(stdout_tok.clone());
                                    Ok(stdout_tok)
                                }
                                Err(_) => Ok(file_tok),
                            },
                            Err(file_err) => parse_external_token_str(
                                &stdout,
                                "refresh_cmd",
                                &self.config,
                                "token_refresh_cmd stdout",
                            )
                            .map_err(|_| file_err),
                        }
                    } else {
                        let tok = parse_external_token_str(
                            &stdout,
                            "refresh_cmd",
                            &self.config,
                            "token_refresh_cmd stdout",
                        )?;
                        *self.tokens.write().await = Some(tok.clone());
                        Ok(tok)
                    }
                } else {
                    let tok = parse_external_token_str(
                        &stdout,
                        "refresh_cmd",
                        &self.config,
                        "token_refresh_cmd stdout",
                    )?;
                    *self.tokens.write().await = Some(tok.clone());
                    Ok(tok)
                };

                let new_tok = match parsed {
                    Ok(t) => t,
                    Err(err) => {
                        let res = fallback_or_bail_refresh_error(current, &err.to_string());
                        if res.is_ok() {
                            self.record_refresh_cmd_cooldown();
                        }
                        return res;
                    }
                };

                if new_tok.is_expired_soon(0) {
                    bail!(
                        "External token refresh failed (exp: {}): token is still expired after refresh.",
                        format_local_exp(new_tok.expires_at)
                    );
                }
                self.clear_refresh_cmd_cooldown();
                Ok(new_tok)
            }
            Err(err) => {
                let res = fallback_or_bail_refresh_error(current, &err.to_string());
                if res.is_ok() {
                    self.record_refresh_cmd_cooldown();
                }
                res
            }
        }
    }

    pub(super) fn record_refresh_cmd_cooldown(&self) {
        if let Ok(mut guard) = self.refresh_cmd_cooldown_until.lock() {
            *guard = Some(std::time::Instant::now() + REFRESH_CMD_FAILURE_COOLDOWN);
        }
    }

    pub(super) fn clear_refresh_cmd_cooldown(&self) {
        if let Ok(mut guard) = self.refresh_cmd_cooldown_until.lock() {
            *guard = None;
        }
    }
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

pub(super) fn env_access_token(config: &AppConfig) -> Option<StoredTokens> {
    let raw = std::env::var("ONENOTE_ACCESS_TOKEN").ok()?;
    env_access_token_from_str(&raw, config)
}

pub(super) fn env_access_token_from_str(raw: &str, config: &AppConfig) -> Option<StoredTokens> {
    let trimmed = strip_bearer_prefix(raw);
    if trimmed.is_empty() {
        return None;
    }
    Some(stored_tokens_from_jwt(
        trimmed,
        None,
        None,
        &config.client_id,
        &config.tenant_id,
        "env_token",
    ))
}

pub(super) fn json_non_empty_str(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        val.get(*k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

pub(super) fn parse_expiry_value(val: &serde_json::Value) -> Option<i64> {
    use chrono::TimeZone;
    if let Some(ts) = val.as_i64() {
        return Some(ts);
    }
    if let Some(f) = val.as_f64() {
        return Some(f as i64);
    }
    let s = val.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ts) = s.parse::<i64>() {
        return Some(ts);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%.f %z",
        "%Y-%m-%d %H:%M:%S %z",
    ] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(s, fmt) {
            return Some(dt.timestamp());
        }
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            if let Some(dt) = chrono::Local.from_local_datetime(&ndt).earliest() {
                return Some(dt.timestamp());
            }
        }
    }
    None
}

pub(super) fn parse_external_token_str(
    raw: &str,
    auth_mode: &str,
    config: &AppConfig,
    source_label: &str,
) -> Result<StoredTokens> {
    let cleaned = raw.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        bail!("Token file is empty: {source_label}");
    }

    if cleaned.starts_with('{') {
        let val: serde_json::Value = serde_json::from_str(cleaned)
            .with_context(|| format!("Failed to parse external token JSON: {source_label}"))?;
        let raw_token = json_non_empty_str(&val, &["access_token", "accessToken", "token"])
            .ok_or_else(|| {
                anyhow!("External token JSON is missing access_token/accessToken/token field: {source_label}")
            })?;
        let refresh_token = json_non_empty_str(&val, &["refresh_token", "refreshToken"]);
        let token = strip_bearer_prefix(&raw_token).to_string();
        let claims = parse_jwt_claims(&token).unwrap_or_default();
        let exp_override = ["expires_at", "expires_on", "expiresOn"]
            .iter()
            .find_map(|k| val.get(*k).and_then(parse_expiry_value))
            .or(claims.exp)
            .or_else(|| {
                val.get("expires_in")
                    .and_then(|v| v.as_i64())
                    .map(|secs| chrono::Utc::now().timestamp() + secs)
            });

        let mut tok = stored_tokens_from_jwt_with_claims(
            token,
            claims,
            refresh_token,
            exp_override,
            &config.client_id,
            &config.tenant_id,
            auth_mode,
        );
        if let Some(cid) = json_non_empty_str(&val, &["client_id", "clientId"]) {
            tok.client_id = cid;
        }
        if let Some(tid) = json_non_empty_str(&val, &["tenant_id", "tenantId", "tenant"]) {
            tok.tenant_id = tid;
        }
        if tok.user_id.is_none() {
            tok.user_id = json_non_empty_str(&val, &["user_id", "userId"]);
        }
        if tok.user_display_name.is_none() {
            tok.user_display_name =
                json_non_empty_str(&val, &["user_display_name", "userDisplayName"]);
        }
        if tok.user_email.is_none() {
            tok.user_email = json_non_empty_str(&val, &["user_email", "userEmail"]);
        }
        return Ok(tok);
    }

    let first_line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| anyhow!("Token file is empty: {source_label}"))?;
    let token = strip_bearer_prefix(first_line);
    if token.is_empty() {
        bail!("Token file is empty: {source_label}");
    }
    Ok(stored_tokens_from_jwt(
        token,
        None,
        None,
        &config.client_id,
        &config.tenant_id,
        auth_mode,
    ))
}

/// Reads an external access token (raw JWT or JSON from Azure CLI / `StoredTokens`)
/// from `path`, normalizing BOM, optional `Bearer ` prefix, and JWT claims.
pub fn read_external_token_file(path: &Path, config: &AppConfig) -> Result<StoredTokens> {
    read_external_token_file_with_mode(path, "token_file", config)
}

pub(super) fn read_external_token_file_with_mode(
    path: &Path,
    auth_mode: &str,
    config: &AppConfig,
) -> Result<StoredTokens> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read external token file: {}", path.display()))?;
    parse_external_token_str(&raw, auth_mode, config, &path.display().to_string())
}

pub(super) async fn execute_external_refresh_shell(
    cmd_str: &str,
    token_file: Option<&Path>,
) -> Result<String> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut std_cmd = std::process::Command::new("cmd");
        std_cmd.raw_arg(format!("/S /C \"{cmd_str}\""));
        tokio::process::Command::from(std_cmd)
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(cmd_str);
        c
    };
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    if let Some(path) = token_file {
        cmd.env("ONENOTE_TOKEN_FILE", path);
    }

    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to execute external token refresh command: {cmd_str}"))?;
    let output = tokio::time::timeout(EXTERNAL_REFRESH_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| anyhow!("External token refresh command timed out (60s)"))??;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            stdout.trim().to_string()
        } else {
            stderr
        };
        let code_str = output
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        if detail.is_empty() {
            bail!("exit code {code_str}");
        }
        bail!("exit code {code_str}: {detail}");
    }
    Ok(stdout)
}

pub(super) fn fallback_or_bail_refresh_error(
    current: Option<&StoredTokens>,
    err: &str,
) -> Result<StoredTokens> {
    if let Some(cur) = current {
        if !cur.is_expired_soon(0) {
            if !REFRESH_CMD_WARNED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "Warning: external token refresh command failed ({err}); continuing with existing token until expiration ({}).",
                    format_local_exp(cur.expires_at)
                );
            }
            return Ok(cur.clone());
        }
        bail!(
            "External token refresh failed (exp: {}): {err}",
            format_local_exp(cur.expires_at)
        );
    }
    bail!("External token refresh failed (exp: none): {err}");
}

pub(super) fn format_local_exp(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => ts.to_string(),
    }
}
