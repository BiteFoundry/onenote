//! OAuth 2.0 authentication (PKCE loopback, Device Code Flow, Client Secret / env token)
//! + OS keyring (`keyring`) with file fallback (`credentials.json`) + automatic refresh
//! + optional shared Microsoft 365 (`teams-cli`) session bootstrap.

mod external;
mod jwt;
mod oauth;
mod session;
mod token_store;

use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::AppConfig;

pub use external::read_external_token_file;
pub use jwt::{
    diagnose_access_token_scopes, explain_graph_permission_error, TokenScopeDiagnostics,
};
pub(crate) use jwt::{is_consumer_msa_token, is_consumer_or_common_tenant};
pub use oauth::compute_pkce_s256;
pub use token_store::{delete_stored_tokens, load_stored_tokens, save_stored_tokens};
#[cfg(test)]
use token_store::{delete_tokens_at_path, load_tokens_from_path, save_tokens_to_path};

use oauth::{build_auth_http_client, build_auth_http_client_or_warn};
use token_store::should_skip_keyring_on_init;

/// Default Microsoft Graph delegated OAuth scopes for `onenote-cli` (consumer-safe for `/common` and Personal MSA).
pub const DEFAULT_SCOPES: &[&str] = &[
    "Notes.Read",
    "Notes.ReadWrite",
    "Notes.Create",
    "User.Read",
    "offline_access",
];

/// Well-known Microsoft Entra ID tenant GUID for Personal Microsoft Accounts (MSA / consumers).
pub(crate) const CONSUMER_MSA_TENANT_ID: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

/// Additional delegated scopes requested for explicit organizational (work/school) tenants.
pub const ORG_EXTRA_SCOPES: &[&str] = &[
    "Notes.Read.All",
    "Notes.ReadWrite.All",
    "Team.ReadBasic.All",
];

pub(super) const KEYRING_SERVICE: &str = "onenote-cli";
pub(super) const LEGACY_TEAMS_KEYRING_SERVICE: &str = "teams-cli";
pub(super) const KEYRING_USER: &str = "default";
pub(super) const LOGIN_CALLBACK_TIMEOUT_SECS: u64 = 300;
#[cfg(target_os = "linux")]
pub(super) const LINUX_KEYRING_TIMEOUT: Duration = Duration::from_millis(800);

/// Set when D-Bus Secret Service / keyring fails or times out so subsequent
/// calls in the same process immediately fall back to `credentials.json`.
pub(super) static KEYRING_RUNTIME_FAILED: AtomicBool = AtomicBool::new(false);
/// Emits the approaching-expiry warning for static external tokens at most once per process.
pub(super) static EXPIRY_SOON_WARNED: AtomicBool = AtomicBool::new(false);
/// Emits the external refresh-command fallback warning at most once per process.
pub(super) static REFRESH_CMD_WARNED: AtomicBool = AtomicBool::new(false);
pub(super) const EXTERNAL_REFRESH_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const REFRESH_CMD_FAILURE_COOLDOWN: Duration = Duration::from_secs(15);
#[cfg(target_os = "windows")]
pub(super) const WINDOWS_CRED_MAX_BYTES: usize = 2500;

/// Canonical prefix emitted by `explain_graph_permission_error` for 403 Graph errors.
pub const INSUFFICIENT_PERMISSIONS_PREFIX: &str = "Insufficient Graph permissions (403):";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch seconds when `access_token` expires.
    pub expires_at: i64,
    pub client_id: String,
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    pub auth_mode: String,
}

impl std::fmt::Debug for StoredTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTokens")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("client_id", &self.client_id)
            .field("tenant_id", &self.tenant_id)
            .field("user_id", &self.user_id)
            .field("user_display_name", &self.user_display_name)
            .field("user_email", &self.user_email)
            .field("auth_mode", &self.auth_mode)
            .finish()
    }
}

impl StoredTokens {
    pub fn is_expired_soon(&self, skew_secs: i64) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.expires_at <= now + skew_secs
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoginOptions {
    pub client_id: Option<String>,
    pub tenant_id: Option<String>,
    pub device_code: bool,
    pub client_secret: Option<String>,
    pub access_token: Option<String>,
    pub port: Option<u16>,
}

#[derive(Clone, Default)]
pub(super) struct ExternalTokenCache {
    pub(super) env_token: Option<(String, StoredTokens)>,
    pub(super) file_token: Option<(PathBuf, Option<std::time::SystemTime>, u64, StoredTokens)>,
    pub(super) shared_file_token:
        Option<(PathBuf, Option<std::time::SystemTime>, u64, StoredTokens)>,
}

#[derive(Clone)]
pub struct AuthManager {
    pub(super) config: AppConfig,
    pub(super) http: reqwest::Client,
    pub(super) tokens: Arc<RwLock<Option<StoredTokens>>>,
    pub(super) refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    pub(super) external_cache: Arc<std::sync::Mutex<Option<ExternalTokenCache>>>,
    pub(super) refresh_cmd_cooldown_until: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    pub(super) ephemeral: bool,
    #[cfg(test)]
    pub(super) token_path_override: Option<PathBuf>,
    #[cfg(test)]
    pub(super) legacy_teams_dir_override: Option<PathBuf>,
}

impl AuthManager {
    pub fn new(config: AppConfig) -> Result<Self> {
        let loaded = if should_skip_keyring_on_init(&config) {
            None
        } else {
            load_stored_tokens()?
        };
        let http = build_auth_http_client()?;
        Ok(Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(loaded)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
            ephemeral: false,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        })
    }

    pub fn from_tokens(config: AppConfig, tokens: StoredTokens) -> Self {
        let http = build_auth_http_client_or_warn();
        Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(Some(tokens))),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
            ephemeral: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(config: AppConfig) -> Self {
        let http = build_auth_http_client_or_warn();
        Self {
            config,
            http,
            tokens: Arc::new(RwLock::new(None)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            external_cache: Arc::new(std::sync::Mutex::new(None)),
            refresh_cmd_cooldown_until: Arc::new(std::sync::Mutex::new(None)),
            ephemeral: true,
            token_path_override: None,
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_token_path(mut self, path: PathBuf) -> Self {
        self.token_path_override = Some(path);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_legacy_teams_dir(mut self, dir: PathBuf) -> Self {
        self.legacy_teams_dir_override = Some(dir);
        self
    }

    pub(super) fn persist_tokens(&self, tokens: &StoredTokens) -> Result<()> {
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return save_tokens_to_path(tokens, path);
        }
        if self.ephemeral {
            return Ok(());
        }
        save_stored_tokens(tokens)
    }

    pub(super) fn load_from_configured_source(&self) -> Result<Option<StoredTokens>> {
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return load_tokens_from_path(path);
        }
        if self.ephemeral {
            return Ok(None);
        }
        load_stored_tokens()
    }

    pub(super) fn effective_scopes_for_tenant(&self, tenant_id: &str) -> String {
        if !self.config.scopes.is_empty() {
            return self.config.scopes.join(" ");
        }
        if is_consumer_or_common_tenant(tenant_id) {
            DEFAULT_SCOPES.join(" ")
        } else {
            let mut scopes: Vec<&str> =
                Vec::with_capacity(DEFAULT_SCOPES.len() + ORG_EXTRA_SCOPES.len());
            scopes.extend_from_slice(DEFAULT_SCOPES);
            scopes.extend_from_slice(ORG_EXTRA_SCOPES);
            scopes.join(" ")
        }
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub(super) async fn store_tokens(&self, tokens: StoredTokens) -> Result<StoredTokens> {
        let mut guard = self.tokens.write().await;
        self.persist_tokens(&tokens)?;
        *guard = Some(tokens.clone());
        Ok(tokens)
    }

    pub async fn update_identity(
        &self,
        user_id: String,
        display_name: String,
        email: Option<String>,
    ) -> Result<()> {
        let mut guard = self.tokens.write().await;
        if let Some(ref mut tok) = *guard {
            tok.user_id = Some(user_id);
            tok.user_display_name = Some(display_name);
            tok.user_email = email;
            if !matches!(
                tok.auth_mode.as_str(),
                "env_token" | "token_file" | "refresh_cmd" | "shared_teams_token_file"
            ) {
                self.persist_tokens(tok)?;
            }
        }
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        let mut guard = self.tokens.write().await;
        *guard = None;
        #[cfg(test)]
        if let Some(ref path) = self.token_path_override {
            return delete_tokens_at_path(path);
        }
        if self.ephemeral {
            return Ok(());
        }
        delete_stored_tokens()
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenResponse {
    pub(super) access_token: String,
    #[serde(default)]
    pub(super) refresh_token: Option<String>,
    #[serde(default)]
    pub(super) expires_in: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DeviceCodeResponse {
    pub(super) device_code: String,
    pub(super) user_code: String,
    #[serde(alias = "verification_url")]
    pub(super) verification_uri: String,
    pub(super) expires_in: i64,
    #[serde(default)]
    pub(super) interval: Option<u64>,
    #[serde(default)]
    pub(super) message: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OAuthErrorResponse {
    pub(super) error: String,
    #[serde(default)]
    pub(super) error_description: Option<String>,
}

#[cfg(test)]
mod tests;
