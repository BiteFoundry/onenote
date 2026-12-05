//! Application configuration, local paths, settings (`config.toml`), and note drafts (`drafts.json`).
//!
//! Shared foundation module: treat public signatures here as stable across all modules.

mod drafts;
mod identity;
mod paths;

#[cfg(test)]
mod tests;

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use bitefoundry_runtime::write_atomic_config;
use serde::{Deserialize, Serialize};

pub use bitefoundry_media::ImageProtocolPreference;
pub use drafts::{load_drafts_from, save_drafts_to, DraftStore, NoteDraftEntry};
pub use identity::{identity_map_dir, lookup_identity, record_identity};
pub(crate) use paths::expand_tilde;
pub use paths::{
    canonicalize_existing_ancestor, config_dir, config_file_path, credential_fallback_path,
    data_dir, db_path, default_download_dir, drafts_path, ensure_parent, legacy_teams_config_dir,
};

#[cfg(test)]
pub(crate) use tests::{EnvVarGuard, TEST_ENV_LOCK};

pub const APP_DIR_NAME: &str = "onenote-cli";
pub const LEGACY_TEAMS_APP_DIR_NAME: &str = "teams-cli";
pub const DEFAULT_GRAPH_BASE_URL: &str = "https://graph.microsoft.com/v1.0";
pub const DEFAULT_AUTH_BASE_URL: &str = "https://login.microsoftonline.com";
/// Default Microsoft multi-tenant public client ID fallback when user does not supply a custom Azure App Client ID.
/// Users can always override via `--client-id`, `ONENOTE_CLIENT_ID`, `TEAMS_CLIENT_ID`, `AZURE_CLIENT_ID`, or `config.toml`.
pub const DEFAULT_PUBLIC_CLIENT_ID: &str = "14d82eec-204b-4c2f-b7e8-296a70dab67e";
pub const DEFAULT_TENANT_ID: &str = "common";
pub const DEFAULT_GITHUB_REPO: &str = "BiteFoundry/onenote";
pub const DEFAULT_SERVE_PORT: u16 = 8793;

/// List density mode in TUI (`Cozy` default vs `Compact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DensityMode {
    #[default]
    Cozy,
    Compact,
}

impl DensityMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Cozy => Self::Compact,
            Self::Compact => Self::Cozy,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cozy => "Cozy",
            Self::Compact => "Compact",
        }
    }
}

/// Terminal color theme preset (`Auto` detects `NO_COLOR`, `COLORTERM`, and `TERM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreset {
    #[default]
    Auto,
    Dark,
    Light,
    Ansi256,
    Ansi16,
    NoColor,
}

impl ThemePreset {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Dark,
            Self::Dark => Self::Light,
            Self::Light => Self::Ansi256,
            Self::Ansi256 => Self::Ansi16,
            Self::Ansi16 => Self::NoColor,
            Self::NoColor => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Dark => "Midnight Dark",
            Self::Light => "Daylight Light",
            Self::Ansi256 => "ANSI 256",
            Self::Ansi16 => "ANSI 16",
            Self::NoColor => "No Color",
        }
    }
}

/// Entry persona (`onenote`), kept as an enum for stable configuration/caller ergonomics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Persona {
    #[default]
    Onenote,
}

impl Persona {
    /// Detects entry persona (standalone Microsoft OneNote).
    pub fn detect() -> Self {
        Self::Onenote
    }

    pub fn bin_name(self) -> &'static str {
        match self {
            Self::Onenote => "onenote",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Entra ID Application (client) ID.
    pub client_id: String,
    /// Entra ID Tenant ID (`common`, `organizations`, domain, or tenant GUID).
    pub tenant_id: String,
    /// Optional OAuth scopes override. Empty uses the standard Microsoft OneNote delegated scope set.
    pub scopes: Vec<String>,
    /// Base URL for Microsoft Graph v1.0 (overridable for sovereign clouds or mock testing).
    pub graph_base_url: String,
    /// Base URL for Entra OAuth2 endpoints (overridable for sovereign clouds or mock testing).
    pub auth_base_url: String,
    /// GitHub `owner/repo` used by `onenote update`.
    pub github_repo: String,
    /// Enable desktop toast/bell notifications in TUI.
    pub notify: bool,
    /// Show left notebook sidebar in wide/medium layout.
    pub show_nav_rail: bool,
    /// Render inline image thumbnails directly inside OneNote page reader.
    pub inline_images: bool,
    /// Show inline hyperlink `href` URLs next to link text in OneNote page reader (toggleable with `h`).
    pub show_inline_hrefs: bool,
    /// Preferred terminal image rendering protocol (`auto`, `kitty`, `iterm2`, `sixel`, `halfblock`).
    pub image_protocol: ImageProtocolPreference,
    /// Custom download directory. Empty defaults to `Downloads/onenote`.
    pub download_dir: String,
    /// Active section/page fast poll interval (ms) in TUI.
    pub active_poll_ms: u64,
    /// Background notebook/section hierarchy poll interval (ms).
    pub hierarchy_poll_ms: u64,
    /// Optional external token file path (`ONENOTE_TOKEN_FILE` or `config.toml`), read live on demand.
    pub token_file: String,
    /// Refresh command string (`ONENOTE_TOKEN_REFRESH_CMD` or `config.toml`), executed when token is missing or within `token_refresh_mins` of expiry.
    pub token_refresh_cmd: String,
    /// Refresh threshold in minutes before token expiry (`ONENOTE_TOKEN_REFRESH_MINS`, default `5`).
    pub token_refresh_mins: u64,
    /// Allow falling back to `TEAMS_TOKEN_FILE` or `teams-cli` stored M365 tokens when no `onenote-cli` token is configured (`ONENOTE_SHARE_M365_AUTH`, default `true`).
    pub share_m365_auth: bool,
    /// CLI local cache TTL in seconds (`ONENOTE_CLI_CACHE_SECS`, default `60`).
    /// A listing fetched within this window is reused; `0` always fetches fresh, and `--refresh` forces a fetch.
    pub cli_cache_ttl_secs: u64,
    /// Automatically start and attach to the lightweight background sync daemon (`ONENOTE_AUTO_DAEMON=1|true`, default `false`).
    pub auto_daemon: bool,
    /// TUI list density (`cozy` or `compact`).
    pub density: DensityMode,
    /// TUI color theme preset (`auto`, `dark`, `light`, `ansi256`, `ansi16`, `nocolor`).
    pub theme: ThemePreset,
    /// Named TUI color theme ID (`default`, `midnight-dark`, `catppuccin-mocha`, `tokyo-night`,
    /// `nord`, `dracula`, or any user `.toml` theme stem). Takes precedence over `theme` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_name: Option<String>,
    /// User-pinned notebook keys shown at the top of the Notebooks sidebar.
    pub pinned_notebooks: Vec<String>,
}

/// Settings supplied by environment variables for this process. They take
/// precedence over `config.toml` while the process runs and are never written
/// back to it by `AppConfig::save`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EnvOverrides {
    client_id: Option<String>,
    tenant_id: Option<String>,
    graph_base_url: Option<String>,
    auth_base_url: Option<String>,
    github_repo: Option<String>,
    token_file: Option<String>,
    token_refresh_cmd: Option<String>,
    token_refresh_mins: Option<u64>,
    share_m365_auth: Option<bool>,
    cli_cache_ttl_secs: Option<u64>,
    auto_daemon: Option<bool>,
    image_protocol: Option<ImageProtocolPreference>,
    theme_name: Option<String>,
}

impl EnvOverrides {
    fn apply_to(&self, cfg: &mut AppConfig) {
        macro_rules! overlay {
            ($($field:ident),+ $(,)?) => {$(
                if let Some(value) = &self.$field {
                    cfg.$field = value.clone();
                }
            )+};
        }
        overlay!(
            client_id,
            tenant_id,
            graph_base_url,
            auth_base_url,
            github_repo,
            token_file,
            token_refresh_cmd,
            token_refresh_mins,
            share_m365_auth,
            cli_cache_ttl_secs,
            auto_daemon,
            image_protocol,
        );
        if let Some(value) = &self.theme_name {
            cfg.theme_name = Some(value.clone());
        }
    }
}

fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn first_non_empty(lookup: &impl Fn(&str) -> Option<String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        lookup(key)
            .map(|val| val.trim().to_string())
            .filter(|val| !val.is_empty())
    })
}

/// Reads the environment-driven settings through `lookup` (the process
/// environment in production, a closure in tests).
pub(crate) fn env_overrides(lookup: impl Fn(&str) -> Option<String>) -> EnvOverrides {
    EnvOverrides {
        client_id: first_non_empty(
            &lookup,
            &["ONENOTE_CLIENT_ID", "TEAMS_CLIENT_ID", "AZURE_CLIENT_ID"],
        ),
        tenant_id: first_non_empty(
            &lookup,
            &["ONENOTE_TENANT_ID", "TEAMS_TENANT_ID", "AZURE_TENANT_ID"],
        ),
        graph_base_url: first_non_empty(&lookup, &["ONENOTE_GRAPH_BASE_URL"]),
        auth_base_url: first_non_empty(&lookup, &["ONENOTE_AUTH_BASE_URL"]),
        github_repo: first_non_empty(&lookup, &["ONENOTE_GITHUB_REPO"]),
        token_file: first_non_empty(&lookup, &["ONENOTE_TOKEN_FILE"]),
        token_refresh_cmd: first_non_empty(&lookup, &["ONENOTE_TOKEN_REFRESH_CMD"]),
        token_refresh_mins: lookup("ONENOTE_TOKEN_REFRESH_MINS")
            .and_then(|s| s.trim().parse::<u64>().ok()),
        share_m365_auth: lookup("ONENOTE_SHARE_M365_AUTH").and_then(|s| parse_env_bool(&s)),
        cli_cache_ttl_secs: lookup("ONENOTE_CLI_CACHE_SECS")
            .and_then(|s| s.trim().parse::<u64>().ok()),
        auto_daemon: lookup("ONENOTE_AUTO_DAEMON").and_then(|s| parse_env_bool(&s)),
        image_protocol: first_non_empty(
            &lookup,
            &["ONENOTE_IMAGE_PROTOCOL", "TEAMS_IMAGE_PROTOCOL"],
        )
        .and_then(|s| ImageProtocolPreference::parse_str(&s)),
        theme_name: first_non_empty(&lookup, &["ONENOTE_THEME", "BITEFOUNDRY_THEME"]),
    }
}

/// Why `config.toml` cannot be used, when it exists but does not parse. Commands then run on
/// defaults, and `AppConfig::save` refuses to replace the file, so the user's settings survive.
pub fn config_file_error(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let err = toml::from_str::<AppConfig>(&raw).err()?;
    Some(format!(
        "{} is not valid: {}",
        path.display(),
        err.message()
    ))
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut cfg = Self::builtin_defaults();
        env_overrides(process_env).apply_to(&mut cfg);
        cfg
    }
}

impl AppConfig {
    /// Defaults with no environment variable applied.
    fn builtin_defaults() -> Self {
        Self {
            client_id: DEFAULT_PUBLIC_CLIENT_ID.to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            scopes: Vec::new(),
            graph_base_url: DEFAULT_GRAPH_BASE_URL.to_string(),
            auth_base_url: DEFAULT_AUTH_BASE_URL.to_string(),
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            notify: true,
            show_nav_rail: true,
            inline_images: true,
            show_inline_hrefs: false,
            image_protocol: ImageProtocolPreference::default(),
            download_dir: String::new(),
            active_poll_ms: 15_000,
            hierarchy_poll_ms: 60_000,
            token_file: String::new(),
            token_refresh_cmd: String::new(),
            token_refresh_mins: 5,
            share_m365_auth: true,
            cli_cache_ttl_secs: 60,
            auto_daemon: false,
            density: DensityMode::default(),
            theme: ThemePreset::default(),
            theme_name: None,
            pinned_notebooks: Vec::new(),
        }
    }

    pub fn load() -> Self {
        let path = config_file_path();
        let Ok(mut cfg) = Self::load_from(&path) else {
            if let Some(err) = config_file_error(&path) {
                eprintln!("Warning: {err}. Using default settings; the file is left unchanged.");
            }
            return Self::default();
        };
        // Environment variables take precedence over file values when set.
        env_overrides(process_env).apply_to(&mut cfg);
        cfg
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("Failed to parse config file: {}", path.display()))
    }

    /// Writes `config.toml` without making environment values permanent: see
    /// `for_saving`.
    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("ONENOTE_CONFIG_DIR").is_none() {
            return Ok(());
        }
        let path = config_file_path();
        if let Some(err) = config_file_error(&path) {
            anyhow::bail!("{err}. Fix or remove it first; it was left unchanged.");
        }
        self.for_saving(&env_overrides(process_env), &path)
            .save_to(&path)
    }

    /// The config to write to `path`. A field whose value still equals an active
    /// environment override was not chosen by the user, so the value already in
    /// the file (or the built-in default when the file or key is missing) is kept.
    /// A field the program set to anything else is written as it is.
    pub(crate) fn for_saving(&self, env: &EnvOverrides, path: &Path) -> Self {
        let raw = fs::read_to_string(path).ok();
        let stored_keys: Option<toml::Table> = raw.as_deref().and_then(|r| r.parse().ok());
        let stored: Option<Self> = raw.as_deref().and_then(|r| toml::from_str(r).ok());
        let builtin = Self::builtin_defaults();
        let mut out = self.clone();
        macro_rules! keep_stored {
            ($($field:ident),+ $(,)?) => {$(
                if env.$field.as_ref() == Some(&self.$field) {
                    let in_file = stored_keys
                        .as_ref()
                        .is_some_and(|keys| keys.contains_key(stringify!($field)));
                    out.$field = match &stored {
                        Some(file_cfg) if in_file => file_cfg.$field.clone(),
                        _ => builtin.$field.clone(),
                    };
                }
            )+};
        }
        keep_stored!(
            client_id,
            tenant_id,
            graph_base_url,
            auth_base_url,
            github_repo,
            token_file,
            token_refresh_cmd,
            token_refresh_mins,
            share_m365_auth,
            cli_cache_ttl_secs,
            auto_daemon,
            image_protocol,
        );
        if env.theme_name.is_some() && env.theme_name == self.theme_name {
            let in_file = stored_keys
                .as_ref()
                .is_some_and(|keys| keys.contains_key("theme_name"));
            out.theme_name = match &stored {
                Some(file_cfg) if in_file => file_cfg.theme_name.clone(),
                _ => builtin.theme_name.clone(),
            };
        }
        out
    }

    /// Raw write of exactly this struct.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let raw = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_atomic_config(path, raw.as_bytes())
            .with_context(|| format!("Failed to save config: {}", path.display()))
    }

    pub fn effective_scopes(&self) -> Vec<String> {
        if !self.scopes.is_empty() {
            return self.scopes.clone();
        }
        vec![
            "Notes.Read".to_string(),
            "Notes.ReadWrite".to_string(),
            "Notes.Create".to_string(),
            "User.Read".to_string(),
            "offline_access".to_string(),
        ]
    }

    pub fn resolved_download_dir(&self) -> PathBuf {
        if self.download_dir.trim().is_empty() {
            default_download_dir()
        } else {
            expand_tilde(self.download_dir.trim())
        }
    }

    pub fn resolved_token_file(&self) -> Option<PathBuf> {
        let trimmed = self.token_file.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(expand_tilde(trimmed))
        }
    }
}

fn parse_env_bool(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
