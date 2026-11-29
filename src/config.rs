//! Application configuration, local paths, settings (`config.toml`), and note drafts (`drafts.json`).
//!
//! Shared foundation module: treat public signatures here as stable across all modules.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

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

pub use bitefoundry_media::ImageProtocolPreference;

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
    /// CLI local cache TTL in seconds (`ONENOTE_CLI_CACHE_SECS`, default `0`).
    /// Defaults to `0` so CLI invocations fetch fresh unless `ONENOTE_CLI_CACHE_SECS`, `cli_cache_ttl_secs`, or `--cached` is used.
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
            cli_cache_ttl_secs: 0,
            auto_daemon: false,
            density: DensityMode::default(),
            theme: ThemePreset::default(),
            theme_name: None,
            pinned_notebooks: Vec::new(),
        }
    }

    pub fn load() -> Self {
        let Ok(mut cfg) = Self::load_from(&config_file_path()) else {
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
        ensure_parent(path)?;
        let raw = toml::to_string_pretty(self).context("Failed to serialize config")?;
        write_atomic(path, raw.as_bytes())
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

pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("ONENOTE_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

pub fn data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("ONENOTE_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return expand_tilde(trimmed);
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

/// Returns the legacy `teams-cli` config directory so `auth.rs` can inspect
/// `teams-cli/config.toml` and `teams-cli/credentials.json` read-only when `share_m365_auth` is enabled.
pub fn legacy_teams_config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("TEAMS_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Some(expand_tilde(trimmed));
        }
    }
    dirs::config_dir().map(|dir| dir.join(LEGACY_TEAMS_APP_DIR_NAME))
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends the non-existent tail.
/// Falls back to `std::path::absolute(path)` (or `path` itself) when no ancestor can be canonicalized.
pub fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let base = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur: &Path = &base;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
        if let Ok(mut canon) = fs::canonicalize(cur) {
            for part in tail.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
    }
    base
}

pub fn config_file_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn credential_fallback_path() -> PathBuf {
    config_dir().join("credentials.json")
}

pub fn drafts_path() -> PathBuf {
    config_dir().join("drafts.json")
}

pub fn db_path(user_id: Option<&str>) -> PathBuf {
    let bucket = user_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("default");
    let sanitized: String = bucket
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    data_dir().join(sanitized).join("cache.db")
}

const MAX_IDENTITY_MAP_ENTRIES: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
struct IdentityMapRecord {
    version: u32,
    user_id: String,
    recorded_at: String,
}

pub fn identity_map_dir() -> PathBuf {
    data_dir().join("identity-map")
}

fn token_fingerprint(access_token: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::hex_encode(Sha256::digest(access_token.trim().as_bytes()))
}

pub fn lookup_identity(access_token: &str) -> Option<String> {
    lookup_identity_in(&identity_map_dir(), access_token)
}

pub fn record_identity(access_token: &str, user_id: &str) -> Result<()> {
    record_identity_in(&identity_map_dir(), access_token, user_id)
}

fn lookup_identity_in(dir: &Path, access_token: &str) -> Option<String> {
    if access_token.trim().is_empty() {
        return None;
    }
    let path = dir.join(format!("{}.json", token_fingerprint(access_token)));
    let raw = fs::read_to_string(&path).ok()?;
    let rec: IdentityMapRecord = serde_json::from_str(&raw).ok()?;
    if rec.version != 1 {
        return None;
    }
    let uid = rec.user_id.trim();
    if uid.is_empty() {
        return None;
    }
    Some(uid.to_string())
}

fn prune_identity_map(dir: &Path, keep_path: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(bool, std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let is_current = p == keep_path;
        files.push((is_current, mtime, p));
    }
    if files.len() <= MAX_IDENTITY_MAP_ENTRIES {
        return;
    }
    files.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let excess = files.len() - MAX_IDENTITY_MAP_ENTRIES;
    for (_, _, p) in files.into_iter().take(excess) {
        let _ = fs::remove_file(p);
    }
}

fn record_identity_in(dir: &Path, access_token: &str, user_id: &str) -> Result<()> {
    let trimmed_uid = user_id.trim();
    if trimmed_uid.is_empty() {
        anyhow::bail!("Cannot record empty user_id for token identity");
    }
    let path = dir.join(format!("{}.json", token_fingerprint(access_token)));
    let record = IdentityMapRecord {
        version: 1,
        user_id: trimmed_uid.to_string(),
        recorded_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let bytes = serde_json::to_vec_pretty(&record)?;
    let mut last_err = None;
    for attempt in 0..5 {
        match write_atomic_0600(&path, &bytes) {
            Ok(()) => {
                prune_identity_map(dir, &path);
                return Ok(());
            }
            Err(err) => {
                if lookup_identity_in(dir, access_token).as_deref() == Some(trimmed_uid) {
                    prune_identity_map(dir, &path);
                    return Ok(());
                }
                last_err = Some(err);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }
    if lookup_identity_in(dir, access_token).as_deref() == Some(trimmed_uid) {
        prune_identity_map(dir, &path);
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| {
        anyhow::anyhow!("Failed to record token identity map at {}", path.display())
    }))
}

pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("onenote")
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }
    Ok(())
}

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `data` to `path` using a unique temp file (`create_new(true)`),
/// flushing before rename and avoiding naked deletion of the destination before the
/// replacement is ready. Files whose name contains `"credentials"` or `"drafts"` default to `0o600` on Unix.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let is_secret = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let lower = n.to_ascii_lowercase();
            lower.contains("credentials") || lower.contains("drafts")
        })
        .unwrap_or(false);
    write_atomic_with_mode(path, data, is_secret)
}

/// Atomically writes `data` to `path` with `0o600` permissions at creation time on Unix.
pub fn write_atomic_0600(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic_with_mode(path, data, true)
}

fn write_atomic_with_mode(path: &Path, data: &[u8], mode_0600: bool) -> Result<()> {
    let target: PathBuf = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if mode_0600 {
                anyhow::bail!(
                    "Refusing to write sensitive file through symlink: {}",
                    path.display()
                );
            }
            let resolved = fs::canonicalize(path).with_context(|| {
                format!(
                    "Refusing to write through dangling or unresolvable symlink: {}",
                    path.display()
                )
            })?;
            let target_meta = fs::metadata(&resolved).with_context(|| {
                format!(
                    "Failed to inspect symlink target for atomic write: {}",
                    resolved.display()
                )
            })?;
            if target_meta.is_dir() {
                anyhow::bail!(
                    "Refusing to overwrite directory through symlink: {} -> {}",
                    path.display(),
                    resolved.display()
                );
            }
            resolved
        }
        _ => path.to_path_buf(),
    };

    ensure_parent(&target)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{pid}.{seq}.tmp"));

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if mode_0600 {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let write_res = (|| -> Result<()> {
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("Failed to create temp file: {}", tmp.display()))?;
        file.write_all(data)
            .with_context(|| format!("Failed to write temp file: {}", tmp.display()))?;
        file.flush()
            .with_context(|| format!("Failed to flush temp file: {}", tmp.display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(rename_err) = fs::rename(&tmp, &target) {
        if let Err(replace_err) =
            replace_existing_with_backup(&tmp, &target, parent, name, pid, seq, rename_err)
        {
            let _ = fs::remove_file(&tmp);
            return Err(replace_err);
        }
    }
    Ok(())
}

fn replace_existing_with_backup(
    tmp: &Path,
    path: &Path,
    parent: &Path,
    name: &str,
    pid: u32,
    seq: u64,
    original_err: std::io::Error,
) -> Result<()> {
    if path.symlink_metadata().is_err() {
        return Err(original_err)
            .with_context(|| format!("Failed to save file: {}", path.display()));
    }
    let backup = parent.join(format!(".{name}.{pid}.{seq}.bak"));
    fs::rename(path, &backup)
        .with_context(|| format!("Failed to back up existing file: {}", path.display()))?;
    match fs::rename(tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&backup, path);
            Err(err).with_context(|| format!("Atomic file save failed: {}", path.display()))
        }
    }
}

/// Structured draft entry for creating or editing a OneNote page or block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteDraftEntry {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_content: Option<String>,
}

impl NoteDraftEntry {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty() && self.body.trim().is_empty()
    }
}

/// Persistent draft store backed by `drafts.json` (`0600` permissions on Unix).
/// Supports structured `NoteDraftEntry` records alongside simple string entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftStore {
    pub notes: HashMap<String, NoteDraftEntry>,
    pub text: HashMap<String, String>,
}

impl DraftStore {
    pub fn load() -> Self {
        Self::load_from(&drafts_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        if let Ok(store) = serde_json::from_str::<Self>(&raw) {
            if !store.notes.is_empty() || !store.text.is_empty() {
                return Ok(store);
            }
        }
        if let Ok(note_map) = serde_json::from_str::<HashMap<String, NoteDraftEntry>>(&raw) {
            return Ok(Self {
                notes: note_map,
                text: HashMap::new(),
            });
        }
        if let Ok(text_map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
            return Ok(Self {
                notes: HashMap::new(),
                text: text_map,
            });
        }
        Ok(serde_json::from_str::<Self>(&raw)?)
    }

    pub fn save(&self) -> Result<()> {
        #[cfg(test)]
        if std::env::var_os("ONENOTE_CONFIG_DIR").is_none() {
            return Ok(());
        }
        self.save_to(&drafts_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic_0600(path, &bytes)
    }

    pub fn get_note(&self, key: &str) -> Option<&NoteDraftEntry> {
        self.notes.get(key)
    }

    pub fn set_note(&mut self, key: impl Into<String>, draft: NoteDraftEntry) {
        let key = key.into();
        if draft.is_empty() {
            self.notes.remove(&key);
        } else {
            self.notes.insert(key, draft);
        }
    }

    pub fn remove_note(&mut self, key: &str) -> Option<NoteDraftEntry> {
        self.notes.remove(key)
    }

    pub fn get_text(&self, key: &str) -> Option<&str> {
        self.text.get(key).map(String::as_str)
    }

    pub fn set_text(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        let value = value.into();
        if value.trim().is_empty() {
            self.text.remove(&key);
        } else {
            self.text.insert(key, value);
        }
    }
}

pub fn load_drafts() -> HashMap<String, String> {
    load_drafts_from(&drafts_path()).unwrap_or_default()
}

pub fn load_drafts_from(path: &Path) -> Result<HashMap<String, String>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(HashMap::new());
    }
    if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
        return Ok(map);
    }
    Ok(DraftStore::load_from(path)?.text)
}

pub fn save_drafts(drafts: &HashMap<String, String>) -> Result<()> {
    save_drafts_to(drafts, &drafts_path())
}

pub fn save_drafts_to(drafts: &HashMap<String, String>, path: &Path) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(drafts)?;
    write_atomic_0600(path, &bytes)
}

fn parse_env_bool(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn expand_tilde(input: &str) -> PathBuf {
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

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) struct EnvVarGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

#[cfg(test)]
impl EnvVarGuard {
    pub(crate) fn set(vars: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len());
        for &(key, val) in vars {
            saved.push((key, std::env::var(key).ok()));
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { saved }
    }

    pub(crate) fn clear_auth_env() -> Self {
        Self::set(&[
            ("ONENOTE_CONFIG_DIR", None),
            ("ONENOTE_DATA_DIR", None),
            ("ONENOTE_CLIENT_ID", None),
            ("ONENOTE_TENANT_ID", None),
            ("ONENOTE_CLIENT_SECRET", None),
            ("ONENOTE_GRAPH_BASE_URL", None),
            ("ONENOTE_AUTH_BASE_URL", None),
            ("ONENOTE_GITHUB_REPO", None),
            ("ONENOTE_TOKEN_FILE", None),
            ("ONENOTE_TOKEN_REFRESH_CMD", None),
            ("ONENOTE_TOKEN_REFRESH_MINS", None),
            ("ONENOTE_SHARE_M365_AUTH", None),
            ("ONENOTE_CLI_CACHE_SECS", None),
            ("ONENOTE_AUTO_DAEMON", None),
            ("ONENOTE_IMAGE_PROTOCOL", None),
            ("ONENOTE_ACCESS_TOKEN", None),
            ("ONENOTE_DISABLE_KEYRING", None),
            ("ONENOTE_NO_BROWSER", None),
            ("ONENOTE_TOKEN_ORIGIN", None),
            ("TEAMS_CONFIG_DIR", None),
            ("TEAMS_DATA_DIR", None),
            ("TEAMS_CLIENT_ID", None),
            ("TEAMS_TENANT_ID", None),
            ("TEAMS_IMAGE_PROTOCOL", None),
            ("TEAMS_TOKEN_FILE", None),
            ("TEAMS_NO_BROWSER", None),
            ("TEAMS_ACCESS_TOKEN", None),
            ("AZURE_CLIENT_ID", None),
            ("AZURE_TENANT_ID", None),
            ("AZURE_CLIENT_SECRET", None),
        ])
    }
}

#[cfg(test)]
impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, orig) in self.saved.drain(..) {
            match orig {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_config_toml_parses_unknown_keys_and_onenote_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("legacy.toml");
        fs::write(
            &legacy_path,
            "notify = false\nactive_poll_ms = 7500\nbackground_all_personas = true\ncli_cache_ttl_secs = 45\nshow_inline_hrefs = true\n",
        )
        .unwrap();

        let _lock = TEST_ENV_LOCK.blocking_lock();
        let _guard = EnvVarGuard::set(&[
            ("ONENOTE_CLI_CACHE_SECS", None),
            ("ONENOTE_SHARE_M365_AUTH", None),
        ]);

        let cfg = AppConfig::load_from(&legacy_path).unwrap();
        assert!(!cfg.notify);
        assert_eq!(cfg.active_poll_ms, 7500);
        assert_eq!(cfg.hierarchy_poll_ms, 60_000);
        assert_eq!(cfg.cli_cache_ttl_secs, 45);
        assert!(cfg.show_inline_hrefs);
        assert!(cfg.share_m365_auth);
    }

    #[test]
    fn test_app_config_env_overrides_and_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        fs::write(
            &cfg_path,
            "cli_cache_ttl_secs = 15\nshare_m365_auth = true\n",
        )
        .unwrap();

        let _lock = TEST_ENV_LOCK.blocking_lock();
        let dir_str = dir.path().to_string_lossy().into_owned();

        {
            let _guard = EnvVarGuard::set(&[
                ("ONENOTE_CONFIG_DIR", Some(&dir_str)),
                ("TEAMS_CONFIG_DIR", Some("/should/not/affect/onenote")),
                ("ONENOTE_CLI_CACHE_SECS", Some("120")),
                ("ONENOTE_CLIENT_ID", Some("onenote-cid")),
                ("TEAMS_CLIENT_ID", Some("teams-cid")),
                ("ONENOTE_TENANT_ID", None),
                ("TEAMS_TENANT_ID", Some("teams-tid")),
                ("AZURE_TENANT_ID", Some("azure-tid")),
                ("ONENOTE_SHARE_M365_AUTH", Some("false")),
                ("ONENOTE_TOKEN_FILE", Some("/tmp/onenote-token.txt")),
            ]);
            let cfg = AppConfig::load();
            assert_eq!(config_dir(), PathBuf::from(&dir_str));
            assert_eq!(cfg.cli_cache_ttl_secs, 120);
            assert_eq!(cfg.client_id, "onenote-cid");
            assert_eq!(cfg.tenant_id, "teams-tid");
            assert!(!cfg.share_m365_auth);
            assert_eq!(cfg.token_file, "/tmp/onenote-token.txt");
            assert_eq!(
                legacy_teams_config_dir(),
                Some(PathBuf::from("/should/not/affect/onenote"))
            );
        }

        {
            let _guard = EnvVarGuard::set(&[
                ("ONENOTE_CONFIG_DIR", Some(&dir_str)),
                ("ONENOTE_DATA_DIR", Some(&dir_str)),
                ("TEAMS_CONFIG_DIR", None),
                ("TEAMS_DATA_DIR", Some("/should/not/affect/data")),
                ("ONENOTE_CLI_CACHE_SECS", None),
                ("ONENOTE_CLIENT_ID", None),
                ("TEAMS_CLIENT_ID", None),
                ("AZURE_CLIENT_ID", Some("azure-cid")),
                ("ONENOTE_SHARE_M365_AUTH", None),
            ]);
            assert_eq!(data_dir(), PathBuf::from(&dir_str));
            let def = AppConfig::default();
            assert_eq!(def.cli_cache_ttl_secs, 0);
            assert_eq!(def.client_id, "azure-cid");
            assert!(def.share_m365_auth);
            let scopes = def.effective_scopes();
            assert!(scopes.iter().any(|s| s == "Notes.Read"));
            assert!(scopes.iter().any(|s| s == "Notes.ReadWrite"));
            assert!(scopes.iter().any(|s| s == "Notes.Create"));
            assert!(scopes.iter().any(|s| s == "User.Read"));
            assert!(scopes.iter().any(|s| s == "offline_access"));
            assert!(!scopes.iter().any(|s| s.starts_with("Mail.")));
            assert!(!scopes.iter().any(|s| s.starts_with("Chat.")));
        }
        assert_eq!(Persona::detect(), Persona::Onenote);
        assert_eq!(Persona::Onenote.bin_name(), "onenote");
        assert_eq!(DEFAULT_SERVE_PORT, 8793);
        assert_eq!(
            default_download_dir().file_name().and_then(|n| n.to_str()),
            Some("onenote")
        );
    }

    #[test]
    fn test_parse_env_bool_values() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool(" true "), Some(true));
        assert_eq!(parse_env_bool("TRUE"), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("false"), Some(false));
        assert_eq!(parse_env_bool("invalid"), None);
    }

    #[test]
    fn test_write_atomic_and_draft_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("sub/settings.toml");
        write_atomic(&target, b"first = 1\n").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first = 1\n");

        write_atomic(&target, b"second = 2\n").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second = 2\n");

        let drafts_file = dir.path().join("sub/drafts.json");
        let mut store = DraftStore::default();
        store.set_note(
            "create:sec-1",
            NoteDraftEntry {
                title: "Sprint Notes".to_string(),
                body: "# Agenda\n- [ ] Ship v0.1.0".to_string(),
                base_content: None,
            },
        );
        store.set_text("quick", "Note");
        store.save_to(&drafts_file).unwrap();

        let reloaded = DraftStore::load_from(&drafts_file).unwrap();
        assert_eq!(reloaded, store);

        let legacy_drafts_file = dir.path().join("sub/legacy_drafts.json");
        let mut raw_map = HashMap::new();
        raw_map.insert("page:p1".to_string(), "Appended draft".to_string());
        save_drafts_to(&raw_map, &legacy_drafts_file).unwrap();
        assert_eq!(load_drafts_from(&legacy_drafts_file).unwrap(), raw_map);
        let loaded_store = DraftStore::load_from(&legacy_drafts_file).unwrap();
        assert_eq!(loaded_store.get_text("page:p1"), Some("Appended draft"));

        let leftovers: Vec<_> = fs::read_dir(dir.path().join("sub"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                let n = e.file_name();
                let s = n.to_string_lossy();
                s.ends_with(".tmp") || s.ends_with(".bak")
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn test_image_protocol_preference_and_onenote_env_override() {
        assert_eq!(
            ImageProtocolPreference::parse_str("iterm"),
            Some(ImageProtocolPreference::Iterm2)
        );
        assert_eq!(
            ImageProtocolPreference::parse_str("halfblocks"),
            Some(ImageProtocolPreference::Halfblock)
        );

        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_string_lossy().into_owned();
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let _guard = EnvVarGuard::set(&[
            ("ONENOTE_CONFIG_DIR", Some(&dir_str)),
            ("ONENOTE_IMAGE_PROTOCOL", Some("kitty")),
            ("TEAMS_IMAGE_PROTOCOL", Some("sixel")),
        ]);
        let cfg = AppConfig::load();
        assert_eq!(cfg.image_protocol, ImageProtocolPreference::Kitty);
    }

    #[test]
    fn identity_roundtrip_and_isolation() {
        let dir = tempfile::tempdir().unwrap();
        record_identity_in(dir.path(), "tok-a", "user-a").unwrap();
        record_identity_in(dir.path(), "tok-b", "user-b").unwrap();

        assert_eq!(
            lookup_identity_in(dir.path(), "tok-a").as_deref(),
            Some("user-a")
        );
        assert_eq!(
            lookup_identity_in(dir.path(), "tok-b").as_deref(),
            Some("user-b")
        );
        assert_eq!(lookup_identity_in(dir.path(), "tok-c"), None);

        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(files.len(), 2);
        for entry in &files {
            let fname = entry.file_name().to_string_lossy().into_owned();
            assert!(!fname.contains("tok-a"), "filename leaked token: {fname}");
            let content = fs::read_to_string(entry.path()).unwrap();
            assert!(
                !content.contains("tok-a"),
                "file content leaked token: {content}"
            );
        }
    }

    #[test]
    fn identity_corrupt_file_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join(format!("{}.json", token_fingerprint("tok-a")));
        fs::write(&path, "not json").unwrap();

        assert_eq!(lookup_identity_in(dir.path(), "tok-a"), None);
        record_identity_in(dir.path(), "tok-a", "user-a").unwrap();
        assert_eq!(
            lookup_identity_in(dir.path(), "tok-a").as_deref(),
            Some("user-a")
        );
    }

    #[test]
    fn identity_rerecord_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        record_identity_in(dir.path(), "tok-a", "user-a").unwrap();
        record_identity_in(dir.path(), "tok-a", "user-z").unwrap();

        assert_eq!(
            lookup_identity_in(dir.path(), "tok-a").as_deref(),
            Some("user-z")
        );
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .collect();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn identity_concurrent_records() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        std::thread::scope(|s| {
            for i in 0..8 {
                let p = dir_path.clone();
                s.spawn(move || {
                    record_identity_in(&p, &format!("tok-{i}"), &format!("user-{i}")).unwrap();
                });
            }
            for _ in 0..8 {
                let p = dir_path.clone();
                s.spawn(move || {
                    record_identity_in(&p, "tok-same", "user-s").unwrap();
                });
            }
        });

        for i in 0..8 {
            assert_eq!(
                lookup_identity_in(dir.path(), &format!("tok-{i}")).as_deref(),
                Some(format!("user-{i}").as_str())
            );
        }
        assert_eq!(
            lookup_identity_in(dir.path(), "tok-same").as_deref(),
            Some("user-s")
        );

        let tmp_leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            tmp_leftovers.is_empty(),
            "leftover .tmp files: {tmp_leftovers:?}"
        );
    }

    #[test]
    fn identity_prunes_to_64() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..70 {
            record_identity_in(dir.path(), &format!("tok-{i}"), &format!("user-{i}")).unwrap();
        }

        let json_files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .collect();
        assert_eq!(json_files.len(), 64);
        assert_eq!(
            lookup_identity_in(dir.path(), "tok-69").as_deref(),
            Some("user-69")
        );
    }

    fn fake_env(vars: &'static [(&'static str, &'static str)]) -> EnvOverrides {
        env_overrides(|key| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn env_overrides_follow_key_precedence_and_ignore_unparsable_values() {
        let env = fake_env(&[
            ("ONENOTE_CLIENT_ID", "  "),
            ("TEAMS_CLIENT_ID", " teams-client "),
            ("AZURE_CLIENT_ID", "azure-client"),
            ("ONENOTE_TOKEN_FILE", "C:/tok.txt"),
            ("ONENOTE_TOKEN_REFRESH_MINS", "abc"),
            ("ONENOTE_CLI_CACHE_SECS", " 30 "),
            ("ONENOTE_AUTO_DAEMON", "on"),
            ("ONENOTE_SHARE_M365_AUTH", "maybe"),
            ("TEAMS_IMAGE_PROTOCOL", "sixel"),
        ]);
        assert_eq!(env.client_id.as_deref(), Some("teams-client"));
        assert_eq!(env.tenant_id, None);
        assert_eq!(env.token_file.as_deref(), Some("C:/tok.txt"));
        assert_eq!(env.token_refresh_mins, None);
        assert_eq!(env.cli_cache_ttl_secs, Some(30));
        assert_eq!(env.auto_daemon, Some(true));
        assert_eq!(env.share_m365_auth, None);
        assert_eq!(env.image_protocol, Some(ImageProtocolPreference::Sixel));
        assert_eq!(env.theme_name, None);

        let theme_env = fake_env(&[("ONENOTE_THEME", "nord"), ("BITEFOUNDRY_THEME", "dracula")]);
        assert_eq!(theme_env.theme_name.as_deref(), Some("nord"));
        let fallback_theme_env = fake_env(&[("BITEFOUNDRY_THEME", "tokyo-night")]);
        assert_eq!(
            fallback_theme_env.theme_name.as_deref(),
            Some("tokyo-night")
        );

        let mut cfg = AppConfig::builtin_defaults();
        env.apply_to(&mut cfg);
        assert_eq!(cfg.client_id, "teams-client");
        assert_eq!(cfg.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(cfg.token_refresh_mins, 5);
        assert!(cfg.auto_daemon);
        assert!(cfg.share_m365_auth);
        assert_eq!(fake_env(&[]), EnvOverrides::default());
    }

    #[test]
    fn save_keeps_file_values_for_fields_that_only_came_from_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "token_file = \"\"\ngraph_base_url = \"https://graph.example/v1.0\"\nauto_daemon = false\nimage_protocol = \"auto\"\n",
        )
        .unwrap();
        let env = fake_env(&[
            ("ONENOTE_TOKEN_FILE", "C:/one-off/token.txt"),
            ("ONENOTE_GRAPH_BASE_URL", "http://127.0.0.1:9/v1.0"),
            ("ONENOTE_AUTO_DAEMON", "1"),
            ("ONENOTE_IMAGE_PROTOCOL", "kitty"),
            ("ONENOTE_TENANT_ID", "env-tenant"),
        ]);

        // What a process sees after `load`: file values with the overrides on top,
        // plus a setting the user changed in the UI.
        let mut running = AppConfig::load_from(&path).unwrap();
        env.apply_to(&mut running);
        running.notify = false;
        assert_eq!(running.token_file, "C:/one-off/token.txt");

        let written = running.for_saving(&env, &path);
        assert_eq!(written.token_file, "");
        assert_eq!(written.graph_base_url, "https://graph.example/v1.0");
        assert!(!written.auto_daemon);
        assert_eq!(written.image_protocol, ImageProtocolPreference::Auto);
        // `tenant_id` is not in the file: the built-in default is written, not the env value.
        assert_eq!(written.tenant_id, DEFAULT_TENANT_ID);
        assert!(!written.notify, "the user's own change is still saved");

        // A value set deliberately to something other than the env value is written.
        running.token_file = "D:/chosen/token.txt".to_string();
        running.tenant_id = "contoso.example".to_string();
        let written = running.for_saving(&env, &path);
        assert_eq!(written.token_file, "D:/chosen/token.txt");
        assert_eq!(written.tenant_id, "contoso.example");
    }

    #[test]
    fn save_without_a_file_or_without_env_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("config.toml");
        let env = fake_env(&[
            ("ONENOTE_TOKEN_FILE", "C:/one-off/token.txt"),
            ("ONENOTE_CLI_CACHE_SECS", "45"),
            ("ONENOTE_SHARE_M365_AUTH", "0"),
        ]);
        let mut running = AppConfig::builtin_defaults();
        env.apply_to(&mut running);
        assert_eq!(running.cli_cache_ttl_secs, 45);

        // Missing file + env: built-in defaults are written.
        assert_eq!(
            running.for_saving(&env, &missing),
            AppConfig::builtin_defaults()
        );

        // Legacy config without theme_name parses cleanly and omits theme_name when None
        let legacy_path = dir.path().join("legacy.toml");
        fs::write(&legacy_path, "theme = \"dark\"\n").unwrap();
        let legacy_cfg = AppConfig::load_from(&legacy_path).unwrap();
        assert_eq!(legacy_cfg.theme, ThemePreset::Dark);
        assert_eq!(legacy_cfg.theme_name, None);
        let serialized_legacy = toml::to_string_pretty(&legacy_cfg).unwrap();
        assert!(!serialized_legacy.contains("theme_name"));

        // Explicit theme_name round-trips and env ONENOTE_THEME does not overwrite stored theme_name
        let named_path = dir.path().join("named.toml");
        let mut named_cfg = AppConfig::builtin_defaults();
        named_cfg.theme_name = Some("nord".to_string());
        named_cfg.save_to(&named_path).unwrap();
        let mut loaded_named = AppConfig::load_from(&named_path).unwrap();
        assert_eq!(loaded_named.theme_name.as_deref(), Some("nord"));
        let theme_env = fake_env(&[("ONENOTE_THEME", "dracula")]);
        theme_env.apply_to(&mut loaded_named);
        assert_eq!(loaded_named.theme_name.as_deref(), Some("dracula"));
        let saved_named = loaded_named.for_saving(&theme_env, &named_path);
        assert_eq!(saved_named.theme_name.as_deref(), Some("nord"));

        // No env override active: the struct is written unchanged.
        running.download_dir = "D:/notes".to_string();
        assert_eq!(
            running.for_saving(&EnvOverrides::default(), &missing),
            running
        );
        let path = dir.path().join("written.toml");
        running.save_to(&path).unwrap();
        assert_eq!(
            AppConfig::load_from(&path).unwrap().token_file,
            "C:/one-off/token.txt"
        );
        assert_eq!(running.for_saving(&EnvOverrides::default(), &path), running);
    }

    #[test]
    fn env_dirs_expand_leading_tilde() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let _lock = TEST_ENV_LOCK.blocking_lock();
        let _guard = EnvVarGuard::set(&[
            ("ONENOTE_CONFIG_DIR", Some("~/custom-onenote-cfg")),
            ("ONENOTE_DATA_DIR", Some("~/custom-onenote-data")),
            ("TEAMS_CONFIG_DIR", Some("~/custom-teams-cfg")),
        ]);
        assert_eq!(config_dir(), home.join("custom-onenote-cfg"));
        assert_eq!(data_dir(), home.join("custom-onenote-data"));
        assert_eq!(
            legacy_teams_config_dir(),
            Some(home.join("custom-teams-cfg"))
        );
    }

    #[test]
    fn canonicalize_existing_ancestor_handles_existing_and_nonexistent_tails() {
        let dir = tempfile::tempdir().unwrap();
        let existing_canon = fs::canonicalize(dir.path()).unwrap();

        // Existing path returns canonical path.
        assert_eq!(canonicalize_existing_ancestor(dir.path()), existing_canon);

        // Non-existent nested tail re-appends cleanly onto canonical existing ancestor.
        let nested = dir.path().join("missing-a").join("missing-b");
        assert_eq!(
            canonicalize_existing_ancestor(&nested),
            existing_canon.join("missing-a").join("missing-b")
        );

        // Relative path resolves via canonical cwd ancestor.
        let rel = Path::new("nonexistent-rel-a/nonexistent-rel-b");
        let resolved_rel = canonicalize_existing_ancestor(rel);
        assert!(resolved_rel.is_absolute());
        assert!(resolved_rel.ends_with(Path::new("nonexistent-rel-a/nonexistent-rel-b")));
    }

    #[cfg(unix)]
    fn try_create_file_symlink(src: &Path, dst: &Path) -> bool {
        std::os::unix::fs::symlink(src, dst).is_ok()
    }

    #[cfg(windows)]
    fn try_create_file_symlink(src: &Path, dst: &Path) -> bool {
        match std::os::windows::fs::symlink_file(src, dst) {
            Ok(()) => true,
            Err(err)
                if err.raw_os_error() == Some(1314)
                    || err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                false
            }
            Err(err) => panic!("unexpected symlink_file error: {err}"),
        }
    }

    #[cfg(unix)]
    fn try_create_dir_symlink(src: &Path, dst: &Path) -> bool {
        std::os::unix::fs::symlink(src, dst).is_ok()
    }

    #[cfg(windows)]
    fn try_create_dir_symlink(src: &Path, dst: &Path) -> bool {
        match std::os::windows::fs::symlink_dir(src, dst) {
            Ok(()) => true,
            Err(err)
                if err.raw_os_error() == Some(1314)
                    || err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                false
            }
            Err(err) => panic!("unexpected symlink_dir error: {err}"),
        }
    }

    #[test]
    fn write_atomic_symlink_hardening() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        let cfg_home = dir.path().join("cfg");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(&cfg_home).unwrap();

        // 1. mode_0600 == false preserves symlink and atomically replaces target.
        let real_cfg = dotfiles.join("config.toml");
        fs::write(&real_cfg, b"old = 1\n").unwrap();
        let cfg_link = cfg_home.join("config.toml");
        if !try_create_file_symlink(&real_cfg, &cfg_link) {
            // Windows without symlink privileges: skip symlink-only assertions cleanly.
            return;
        }
        write_atomic(&cfg_link, b"new = 2\n").unwrap();
        assert!(
            fs::symlink_metadata(&cfg_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "dotfiles symlink must be preserved"
        );
        assert_eq!(fs::read(&real_cfg).unwrap(), b"new = 2\n");

        // 2. mode_0600 == true refuses symlink (credentials.json).
        let real_secret = dotfiles.join("credentials.json");
        fs::write(&real_secret, b"{\"secret\":\"orig\"}").unwrap();
        let secret_link = cfg_home.join("credentials.json");
        assert!(try_create_file_symlink(&real_secret, &secret_link));
        let err = write_atomic(&secret_link, b"{\"secret\":\"overwrite\"}").unwrap_err();
        assert!(
            err.to_string().contains("symlink"),
            "expected symlink refusal, got: {err}"
        );
        assert_eq!(fs::read(&real_secret).unwrap(), b"{\"secret\":\"orig\"}");

        // 3. Dangling symlink is refused even when mode_0600 == false.
        let dangling_link = cfg_home.join("dangling.toml");
        assert!(try_create_file_symlink(
            &dotfiles.join("does-not-exist.toml"),
            &dangling_link
        ));
        let err = write_atomic(&dangling_link, b"x = 1\n").unwrap_err();
        assert!(
            err.to_string().contains("dangling") || err.to_string().contains("symlink"),
            "unexpected dangling symlink error: {err}"
        );

        // 4. Symlink to a directory is refused.
        let target_dir = dotfiles.join("subdir");
        fs::create_dir_all(&target_dir).unwrap();
        let dir_link = cfg_home.join("dirlink.toml");
        if try_create_dir_symlink(&target_dir, &dir_link) {
            let err = write_atomic(&dir_link, b"x = 1\n").unwrap_err();
            assert!(
                err.to_string().contains("directory"),
                "unexpected directory symlink error: {err}"
            );
        }
    }
}
