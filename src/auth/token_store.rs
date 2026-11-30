//! OS keyring + atomic `0600` file fallback (`credentials.json`) persistence and shared-Teams
//! M365 token discovery backed by [`bitefoundry_auth`].

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
#[cfg(test)]
use bitefoundry_auth::write_atomic_0600;
use bitefoundry_auth::{
    discover_shared_m365_token_file, ExternalTokenBroker, KeyringStoreConfig, KeyringTokenStore,
    TokenStore,
};

use crate::config::{credential_fallback_path, legacy_teams_config_dir, AppConfig};

use super::external::stored_from_resolved_external;
use super::jwt::token_is_onenote_eligible_or_opaque;
use super::{AuthManager, StoredTokens, KEYRING_SERVICE, LEGACY_TEAMS_KEYRING_SERVICE};

fn onenote_keyring_store() -> KeyringTokenStore<StoredTokens> {
    let cfg = KeyringStoreConfig::new(KEYRING_SERVICE, credential_fallback_path())
        .with_disable_keyring_env("ONENOTE_DISABLE_KEYRING");
    KeyringTokenStore::new(cfg)
}

impl AuthManager {
    pub(super) fn cached_env_access_token(&self) -> Option<StoredTokens> {
        let resolved = self.external.load_env_token()?;
        Some(stored_from_resolved_external(
            resolved,
            "env_token",
            &self.config,
        ))
    }

    pub(super) fn cached_external_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.external.load_token_file(path)?;
        Ok(stored_from_resolved_external(
            resolved,
            "token_file",
            &self.config,
        ))
    }

    pub(super) fn cached_shared_teams_token_file(&self, path: &Path) -> Result<StoredTokens> {
        let resolved = self.shared_file_broker.load_token_file(path)?;
        Ok(stored_from_resolved_external(
            resolved,
            "shared_teams_token_file",
            &self.config,
        ))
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
        let teams_dir = self.resolve_legacy_teams_config_dir().unwrap_or_default();
        discover_shared_m365_token_file(&teams_dir, Some("TEAMS_TOKEN_FILE"))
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

        let fallback = self
            .resolve_legacy_teams_config_dir()
            .map(|d| d.join("credentials.json"));
        if skip_real_keyring {
            return fallback
                .as_deref()
                .and_then(|p| load_tokens_from_path(p).ok().flatten());
        }

        let cfg =
            KeyringStoreConfig::new(LEGACY_TEAMS_KEYRING_SERVICE, fallback.unwrap_or_default())
                .with_disable_keyring_env("TEAMS_DISABLE_KEYRING");
        let store = KeyringTokenStore::<StoredTokens>::new(cfg);
        store
            .load_preferring(|kr, fl| fl.expires_at > kr.expires_at)
            .ok()
            .flatten()
    }
}

pub fn load_stored_tokens() -> Result<Option<StoredTokens>> {
    onenote_keyring_store().load_preferring(|kr, fl| fl.expires_at > kr.expires_at)
}

pub fn save_stored_tokens(tokens: &StoredTokens) -> Result<()> {
    let _ = onenote_keyring_store().save_mirrored(tokens)?;
    Ok(())
}

pub fn delete_stored_tokens() -> Result<()> {
    onenote_keyring_store().clear()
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

#[cfg(test)]
pub(crate) fn save_tokens_to_path(tokens: &StoredTokens, path: &Path) -> Result<()> {
    let json = serde_json::to_vec_pretty(tokens)?;
    write_atomic_0600(path, &json)
}

#[cfg(test)]
pub(crate) fn delete_tokens_at_path(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("Failed to delete credential file: {}", path.display()))?;
    }
    Ok(())
}

pub(super) fn should_skip_keyring_on_init(
    config: &AppConfig,
    external: &ExternalTokenBroker,
) -> bool {
    external.has_external_source()
        || config.resolved_token_file().is_some()
        || !config.token_refresh_cmd.trim().is_empty()
}
