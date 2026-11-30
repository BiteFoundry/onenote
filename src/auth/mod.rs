//! OAuth 2.0 authentication (PKCE loopback, Device Code Flow, Client Secret / env token),
//! OS keyring (`keyring`) with file fallback (`credentials.json`), automatic refresh,
//! and optional shared Microsoft 365 (`teams-cli`) session bootstrap, backed by [`bitefoundry_auth`].

mod external;
mod jwt;
mod oauth;
mod session;
mod token_store;

#[cfg(test)]
use std::path::PathBuf;
use std::sync::{atomic::AtomicBool, Arc};

use anyhow::Result;
use bitefoundry_auth::{
    ExternalTokenBroker, ExternalTokenConfig, M365AppSpec, M365AuthManager, M365Tokens,
    MemoryTokenStore,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{credential_fallback_path, AppConfig};

pub use bitefoundry_auth::{compute_pkce_s256, INSUFFICIENT_PERMISSIONS_PREFIX};
pub use external::read_external_token_file;
pub use jwt::{
    diagnose_access_token_scopes, explain_graph_permission_error, TokenScopeDiagnostics,
};
pub(crate) use jwt::{is_consumer_msa_token, is_consumer_or_common_tenant};
pub use token_store::{delete_stored_tokens, load_stored_tokens, save_stored_tokens};
#[cfg(test)]
use token_store::{delete_tokens_at_path, load_tokens_from_path, save_tokens_to_path};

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

/// Emits the approaching-expiry warning for static external tokens at most once per process.
pub(super) static EXPIRY_SOON_WARNED: AtomicBool = AtomicBool::new(false);

/// Builds the [`M365AppSpec`] describing Microsoft OneNote CLI's Entra ID app configuration.
pub fn onenote_m365_spec(config: &AppConfig) -> M365AppSpec {
    let scopes = if !config.scopes.is_empty() {
        config.scopes.clone()
    } else {
        DEFAULT_SCOPES.iter().map(|s| (*s).to_string()).collect()
    };
    M365AppSpec {
        app_name: "Microsoft OneNote CLI".to_string(),
        default_client_id: config.client_id.clone(),
        default_tenant_id: config.tenant_id.clone(),
        scopes,
        keyring_service: KEYRING_SERVICE.to_string(),
        fallback_path: credential_fallback_path(),
        extra_ca_env: "ONENOTE_EXTRA_CA_PEM".to_string(),
        external_env_prefix: "ONENOTE".to_string(),
    }
}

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

    pub(super) fn to_m365(&self) -> M365Tokens {
        M365Tokens {
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
            expires_at_unix: self.expires_at,
            scope: None,
            tenant_id: self.tenant_id.clone(),
            client_id: self.client_id.clone(),
            account_hint: self.user_email.clone().or_else(|| self.user_id.clone()),
        }
    }

    pub(super) fn from_m365(
        tok: M365Tokens,
        auth_mode: &str,
        previous: Option<&StoredTokens>,
    ) -> Self {
        let claims = bitefoundry_auth::decode_jwt_claims_unverified(&tok.access_token);
        let prev_uid = previous.and_then(|p| p.user_id.clone());
        let prev_name = previous.and_then(|p| p.user_display_name.clone());
        let prev_email = previous.and_then(|p| p.user_email.clone());
        let jwt_uid = claims
            .as_ref()
            .and_then(|c| c.oid.clone().or_else(|| c.sub.clone()));
        let jwt_name = claims.as_ref().and_then(|c| c.name.clone());
        let jwt_email = claims.as_ref().and_then(|c| {
            c.upn
                .clone()
                .or_else(|| c.preferred_username.clone())
                .or_else(|| c.email.clone())
        });
        Self {
            access_token: tok.access_token,
            refresh_token: tok
                .refresh_token
                .or_else(|| previous.and_then(|p| p.refresh_token.clone())),
            expires_at: tok.expires_at_unix,
            client_id: tok.client_id,
            tenant_id: tok.tenant_id,
            user_id: prev_uid.or(jwt_uid),
            user_display_name: prev_name.or(jwt_name),
            user_email: prev_email.or(jwt_email),
            auth_mode: auth_mode.to_string(),
        }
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

#[derive(Clone)]
pub struct AuthManager {
    pub(super) config: AppConfig,
    pub(super) m365: M365AuthManager,
    pub(super) external: ExternalTokenBroker,
    pub(super) shared_file_broker: ExternalTokenBroker,
    pub(super) tokens: Arc<RwLock<Option<StoredTokens>>>,
    pub(super) refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    pub(super) ephemeral: bool,
    #[cfg(test)]
    pub(super) token_path_override: Option<PathBuf>,
    #[cfg(test)]
    pub(super) legacy_teams_dir_override: Option<PathBuf>,
}

fn build_external_broker(config: &AppConfig, spec: &M365AppSpec) -> ExternalTokenBroker {
    ExternalTokenBroker::new(spec.external_token_config())
        .with_token_file_override(config.resolved_token_file())
        .with_refresh_cmd_override(
            (!config.token_refresh_cmd.trim().is_empty()).then(|| config.token_refresh_cmd.clone()),
        )
}

fn build_m365_manager(config: &AppConfig, spec: &M365AppSpec) -> Result<M365AuthManager> {
    let store = Arc::new(MemoryTokenStore::<M365Tokens>::new());
    let mgr = M365AuthManager::with_store(spec.clone(), store)?
        .with_auth_base_url(config.auth_base_url.clone())
        .with_external_broker(build_external_broker(config, spec));
    Ok(mgr)
}

fn build_m365_manager_or_warn(config: &AppConfig, spec: &M365AppSpec) -> M365AuthManager {
    match build_m365_manager(config, spec) {
        Ok(mgr) => mgr,
        Err(err) => {
            eprintln!("Warning: {err:#}");
            let mut fallback_spec = spec.clone();
            fallback_spec.extra_ca_env = "ONENOTE_EXTRA_CA_PEM_DISABLED_FALLBACK".to_string();
            build_m365_manager(config, &fallback_spec)
                .expect("default rustls client builder without extra CA cannot fail")
        }
    }
}

impl AuthManager {
    pub fn new(config: AppConfig) -> Result<Self> {
        let spec = onenote_m365_spec(&config);
        let external = build_external_broker(&config, &spec);
        let shared_file_broker =
            ExternalTokenBroker::new(ExternalTokenConfig::from_prefix("TEAMS"));
        let loaded = if should_skip_keyring_on_init(&config, &external) {
            None
        } else {
            load_stored_tokens()?
        };
        let m365 = build_m365_manager(&config, &spec)?;
        Ok(Self {
            config,
            m365,
            external,
            shared_file_broker,
            tokens: Arc::new(RwLock::new(loaded)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: false,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        })
    }

    pub fn from_tokens(config: AppConfig, tokens: StoredTokens) -> Self {
        let spec = onenote_m365_spec(&config);
        let external = build_external_broker(&config, &spec);
        let shared_file_broker =
            ExternalTokenBroker::new(ExternalTokenConfig::from_prefix("TEAMS"));
        let m365 = build_m365_manager_or_warn(&config, &spec);
        Self {
            config,
            m365,
            external,
            shared_file_broker,
            tokens: Arc::new(RwLock::new(Some(tokens))),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            ephemeral: true,
            #[cfg(test)]
            token_path_override: None,
            #[cfg(test)]
            legacy_teams_dir_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn empty_for_test(config: AppConfig) -> Self {
        let spec = onenote_m365_spec(&config);
        let external = build_external_broker(&config, &spec);
        let shared_file_broker =
            ExternalTokenBroker::new(ExternalTokenConfig::from_prefix("TEAMS"));
        let m365 = build_m365_manager_or_warn(&config, &spec);
        Self {
            config,
            m365,
            external,
            shared_file_broker,
            tokens: Arc::new(RwLock::new(None)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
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

    pub(super) fn effective_scopes_vec_for_tenant(&self, tenant_id: &str) -> Vec<String> {
        if !self.config.scopes.is_empty() {
            return self.config.scopes.clone();
        }
        if is_consumer_or_common_tenant(tenant_id) {
            DEFAULT_SCOPES.iter().map(|s| (*s).to_string()).collect()
        } else {
            DEFAULT_SCOPES
                .iter()
                .chain(ORG_EXTRA_SCOPES.iter())
                .map(|s| (*s).to_string())
                .collect()
        }
    }

    #[cfg(test)]
    pub(super) fn effective_scopes_for_tenant(&self, tenant_id: &str) -> String {
        self.effective_scopes_vec_for_tenant(tenant_id).join(" ")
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

#[cfg(test)]
mod tests;
