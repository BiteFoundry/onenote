//! OS keyring + file fallback (`credentials.json`) persistence and cached external/shared-Teams token loaders.

use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::config::{credential_fallback_path, legacy_teams_config_dir, write_atomic, AppConfig};

use super::external::{
    env_access_token, env_access_token_from_str, read_external_token_file_with_mode,
};
use super::jwt::token_is_onenote_eligible_or_opaque;
#[cfg(target_os = "linux")]
use super::LINUX_KEYRING_TIMEOUT;
#[cfg(target_os = "windows")]
use super::WINDOWS_CRED_MAX_BYTES;
use super::{
    AuthManager, ExternalTokenCache, StoredTokens, KEYRING_RUNTIME_FAILED, KEYRING_SERVICE,
    KEYRING_USER, LEGACY_TEAMS_KEYRING_SERVICE,
};

impl AuthManager {
    pub(super) fn cached_env_access_token(&self) -> Option<StoredTokens> {
        let Ok(raw) = std::env::var("ONENOTE_ACCESS_TOKEN") else {
            if let Ok(mut guard) = self.external_cache.lock() {
                if let Some(ref mut cache) = *guard {
                    cache.env_token = None;
                }
            }
            return None;
        };
        if let Ok(guard) = self.external_cache.lock() {
            if let Some(ref cache) = *guard {
                if let Some((ref cached_raw, ref cached_tok)) = cache.env_token {
                    if *cached_raw == raw {
                        return Some(cached_tok.clone());
                    }
                }
            }
        }
        let parsed = env_access_token_from_str(&raw, &self.config);
        if let Ok(mut guard) = self.external_cache.lock() {
            let cache = guard.get_or_insert_with(ExternalTokenCache::default);
            cache.env_token = parsed.as_ref().map(|tok| (raw, tok.clone()));
        }
        parsed
    }

    pub(super) fn cached_external_token_file(&self, path: &Path) -> Result<StoredTokens> {
        self.cached_token_file_with_mode(path, "token_file", false)
    }

    pub(super) fn cached_shared_teams_token_file(&self, path: &Path) -> Result<StoredTokens> {
        self.cached_token_file_with_mode(path, "shared_teams_token_file", true)
    }

    pub(super) fn cached_token_file_with_mode(
        &self,
        path: &Path,
        auth_mode: &str,
        shared_slot: bool,
    ) -> Result<StoredTokens> {
        let meta = std::fs::metadata(path)
            .with_context(|| format!("Failed to read external token file: {}", path.display()))?;
        let modified = meta.modified().ok();
        let len = meta.len();

        if modified.is_some() {
            if let Ok(guard) = self.external_cache.lock() {
                if let Some(ref cache) = *guard {
                    let slot = if shared_slot {
                        &cache.shared_file_token
                    } else {
                        &cache.file_token
                    };
                    if let Some((ref p, m, l, ref tok)) = *slot {
                        if p == path && m == modified && l == len {
                            return Ok(tok.clone());
                        }
                    }
                }
            }
        }

        match read_external_token_file_with_mode(path, auth_mode, &self.config) {
            Ok(tok) => {
                if let Ok(mut guard) = self.external_cache.lock() {
                    let cache = guard.get_or_insert_with(ExternalTokenCache::default);
                    let entry = Some((path.to_path_buf(), modified, len, tok.clone()));
                    if shared_slot {
                        cache.shared_file_token = entry;
                    } else {
                        cache.file_token = entry;
                    }
                }
                Ok(tok)
            }
            Err(err) => {
                if let Ok(mut guard) = self.external_cache.lock() {
                    if let Some(ref mut cache) = *guard {
                        if shared_slot {
                            cache.shared_file_token = None;
                        } else {
                            cache.file_token = None;
                        }
                    }
                }
                Err(err)
            }
        }
    }

    pub(super) fn invalidate_file_token_cache(&self) {
        if let Ok(mut guard) = self.external_cache.lock() {
            if let Some(ref mut cache) = *guard {
                cache.file_token = None;
                cache.shared_file_token = None;
            }
        }
    }

    pub(super) fn resolve_legacy_teams_config_dir(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(ref dir) = self.legacy_teams_dir_override {
            return Some(dir.clone());
        }
        #[cfg(test)]
        if self.token_path_override.is_some() && std::env::var_os("TEAMS_CONFIG_DIR").is_none() {
            // Keep isolated token-path tests from accidentally reading the user's real teams-cli dir.
            return None;
        }
        if self.ephemeral {
            return None;
        }
        legacy_teams_config_dir()
    }

    pub(super) fn resolve_shared_teams_token_file_path(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if self.token_path_override.is_some()
            && self.legacy_teams_dir_override.is_none()
            && std::env::var_os("TEAMS_TOKEN_FILE").is_none()
            && std::env::var_os("TEAMS_CONFIG_DIR").is_none()
        {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        if let Ok(val) = std::env::var("TEAMS_TOKEN_FILE") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(expand_tilde_path(trimmed));
            }
        }
        let teams_dir = self.resolve_legacy_teams_config_dir()?;
        let cfg_path = teams_dir.join("config.toml");
        let raw = std::fs::read_to_string(&cfg_path).ok()?;
        #[derive(Deserialize)]
        struct LegacyTeamsCfg {
            #[serde(default)]
            token_file: String,
        }
        let parsed: LegacyTeamsCfg = toml::from_str(&raw).ok()?;
        let trimmed = parsed.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde_path(trimmed))
        }
    }

    pub(super) fn load_shared_teams_token_file_if_eligible(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        let path = self.resolve_shared_teams_token_file_path()?;
        if !path.exists() {
            return None;
        }
        let tok = self.cached_shared_teams_token_file(&path).ok()?;
        if token_is_onenote_eligible_or_opaque(&tok.access_token) {
            Some(tok)
        } else {
            None
        }
    }

    pub(super) fn load_legacy_teams_stored_tokens(&self) -> Option<StoredTokens> {
        if !self.config.share_m365_auth {
            return None;
        }
        if self.ephemeral {
            #[cfg(test)]
            let allow_override = self.legacy_teams_dir_override.is_some();
            #[cfg(not(test))]
            let allow_override = false;
            if !allow_override {
                return None;
            }
        }
        #[cfg(test)]
        let skip_real_keyring = self.ephemeral
            || self.token_path_override.is_some()
            || self.legacy_teams_dir_override.is_some();
        #[cfg(not(test))]
        let skip_real_keyring = self.ephemeral;

        let keyring_tok = if !skip_real_keyring && should_use_keyring() {
            read_keyring_tokens(LEGACY_TEAMS_KEYRING_SERVICE)
        } else {
            None
        };

        let file_tok = self.resolve_legacy_teams_config_dir().and_then(|dir| {
            load_tokens_from_path(&dir.join("credentials.json"))
                .ok()
                .flatten()
        });

        match (keyring_tok, file_tok) {
            (Some(kr), Some(fl)) => {
                if fl.expires_at > kr.expires_at {
                    Some(fl)
                } else {
                    Some(kr)
                }
            }
            (Some(kr), None) => Some(kr),
            (None, Some(fl)) => Some(fl),
            (None, None) => None,
        }
    }
}

pub(super) fn read_keyring_tokens(service: &str) -> Option<StoredTokens> {
    #[cfg(target_os = "linux")]
    {
        let service_owned = service.to_string();
        if let Some(Ok(secret_json)) = run_linux_keyring_op(move || {
            let entry = keyring::Entry::new(&service_owned, KEYRING_USER)?;
            entry.get_password()
        }) {
            if !secret_json.trim().is_empty() {
                if let Ok(parsed) = serde_json::from_str::<StoredTokens>(&secret_json) {
                    return Some(parsed);
                }
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(entry) = keyring::Entry::new(service, KEYRING_USER) {
            if let Ok(secret_json) = entry.get_password() {
                if !secret_json.trim().is_empty() {
                    if let Ok(parsed) = serde_json::from_str::<StoredTokens>(&secret_json) {
                        return Some(parsed);
                    }
                }
            }
        }
        None
    }
}

pub fn load_stored_tokens() -> Result<Option<StoredTokens>> {
    let keyring_tok = if should_use_keyring() {
        read_keyring_tokens(KEYRING_SERVICE)
    } else {
        None
    };
    let file_tok = load_tokens_from_path(&credential_fallback_path())?;
    match (keyring_tok, file_tok) {
        (Some(kr), Some(fl)) => {
            if fl.expires_at > kr.expires_at {
                Ok(Some(fl))
            } else {
                Ok(Some(kr))
            }
        }
        (Some(kr), None) => Ok(Some(kr)),
        (None, Some(fl)) => Ok(Some(fl)),
        (None, None) => Ok(None),
    }
}

pub fn save_stored_tokens(tokens: &StoredTokens) -> Result<()> {
    let fallback = credential_fallback_path();
    if !should_use_keyring() {
        return save_tokens_to_path(tokens, &fallback);
    }

    let json = serde_json::to_string_pretty(tokens)?;
    #[cfg(target_os = "linux")]
    {
        let json_for_keyring = json;
        if let Some(Ok(())) = run_linux_keyring_op(move || {
            let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
            entry.set_password(&json_for_keyring)
        }) {
            let _ = save_tokens_to_path(tokens, &fallback);
            return Ok(());
        }
        save_tokens_to_path(tokens, &fallback)
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "windows")]
        if json.len() > WINDOWS_CRED_MAX_BYTES {
            return save_tokens_to_path(tokens, &fallback);
        }
        match keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            Ok(entry) => {
                if entry.set_password(&json).is_ok() {
                    let _ = save_tokens_to_path(tokens, &fallback);
                    return Ok(());
                }
                let _ = entry.delete_credential();
                save_tokens_to_path(tokens, &fallback)
            }
            Err(_) => save_tokens_to_path(tokens, &fallback),
        }
    }
}

pub fn delete_stored_tokens() -> Result<()> {
    if should_use_keyring() {
        #[cfg(target_os = "linux")]
        {
            let _ = run_linux_keyring_op(|| {
                let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?;
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(e) => Err(e),
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
                let _ = entry.delete_credential();
            }
        }
    }
    delete_tokens_at_path(&credential_fallback_path())
}

pub(crate) fn load_tokens_from_path(path: &Path) -> Result<Option<StoredTokens>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read credential file: {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let parsed: StoredTokens = serde_json::from_str(&raw)
        .with_context(|| format!("Failed to parse credential file: {}", path.display()))?;
    Ok(Some(parsed))
}

pub(crate) fn save_tokens_to_path(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(tokens)?;
    write_atomic(path, &json)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub(crate) fn delete_tokens_at_path(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to delete credential file: {}", path.display()))?;
    }
    Ok(())
}

pub(super) fn is_truthy_env(val: Option<&str>) -> bool {
    val.map(|v| {
        let t = v.trim().to_ascii_lowercase();
        matches!(t.as_str(), "1" | "true" | "yes")
    })
    .unwrap_or(false)
}

pub(super) fn keyring_disabled() -> bool {
    is_truthy_env(std::env::var("ONENOTE_DISABLE_KEYRING").ok().as_deref())
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn linux_secret_service_likely_available_with<F>(
    dbus_addr: Option<&str>,
    runtime_failed: bool,
    path_exists: F,
) -> bool
where
    F: Fn(&Path) -> bool,
{
    if runtime_failed {
        return false;
    }
    let Some(raw) = dbus_addr.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };

    for segment in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(params) = segment.strip_prefix("unix:") {
            let mut socket_path: Option<&str> = None;
            for kv in params.split(',') {
                if let Some(p) = kv.trim().strip_prefix("path=") {
                    socket_path = Some(p.trim());
                    break;
                }
            }
            match socket_path {
                Some(p) if !p.is_empty() && path_exists(Path::new(p)) => return true,
                Some(_) => continue,
                None => return true,
            }
        } else {
            return true;
        }
    }

    false
}

#[cfg(target_os = "linux")]
pub(super) fn linux_secret_service_likely_available() -> bool {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    linux_secret_service_likely_available_with(
        addr.as_deref(),
        KEYRING_RUNTIME_FAILED.load(Ordering::Relaxed),
        |p| p.exists(),
    )
}

pub(super) fn should_use_keyring() -> bool {
    if keyring_disabled() || KEYRING_RUNTIME_FAILED.load(Ordering::Relaxed) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if !linux_secret_service_likely_available() {
            return false;
        }
    }
    true
}

#[cfg(target_os = "linux")]
pub(super) fn run_linux_keyring_op<T, F>(op: F) -> Option<std::result::Result<T, keyring::Error>>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, keyring::Error> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("onenote-keyring".to_string())
        .spawn(move || {
            let _ = tx.send(op());
        })
        .is_err()
    {
        KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
        return None;
    }

    match rx.recv_timeout(LINUX_KEYRING_TIMEOUT) {
        Ok(Ok(val)) => Some(Ok(val)),
        Ok(Err(err)) => {
            if !matches!(err, keyring::Error::NoEntry) {
                KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
            }
            Some(Err(err))
        }
        Err(_) => {
            KEYRING_RUNTIME_FAILED.store(true, Ordering::Relaxed);
            None
        }
    }
}

pub(super) fn should_skip_keyring_on_init(config: &AppConfig) -> bool {
    env_access_token(config).is_some()
        || config.resolved_token_file().is_some()
        || !config.token_refresh_cmd.trim().is_empty()
}

pub(super) fn expand_tilde_path(input: &str) -> PathBuf {
    if input == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(input)
}
