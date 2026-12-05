use std::{collections::HashMap, fs, path::Path, path::PathBuf};

use bitefoundry_auth::write_atomic_0600;

use super::identity::{lookup_identity_in, record_identity_in, token_fingerprint};
use super::*;

pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct EnvVarGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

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
        assert_eq!(def.cli_cache_ttl_secs, 60);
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
    write_atomic_config(&target, b"first = 1\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"first = 1\n");

    write_atomic_config(&target, b"second = 2\n").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"second = 2\n");

    let drafts_file = dir.path().join("sub/drafts.json");
    let mut store = DraftStore::default();
    store.set_note(
        "create:sec-1",
        NoteDraftEntry {
            title: "Sprint Notes".to_string(),
            body: "# Agenda\n- [ ] Ship v0.1.0".to_string(),
            base_content: None,
            ..Default::default()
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
            s.ends_with(".tmp") || s.contains(".tmp.") || s.ends_with(".bak")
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
    write_atomic_config(&cfg_link, b"new = 2\n").unwrap();
    assert!(
        fs::symlink_metadata(&cfg_link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "dotfiles symlink must be preserved"
    );
    assert_eq!(fs::read(&real_cfg).unwrap(), b"new = 2\n");

    // 2. Secret write (0600) refuses symlink (credentials.json & drafts).
    let real_secret = dotfiles.join("credentials.json");
    fs::write(&real_secret, b"{\"secret\":\"orig\"}").unwrap();
    let secret_link = cfg_home.join("credentials.json");
    assert!(try_create_file_symlink(&real_secret, &secret_link));
    let err = write_atomic_0600(&secret_link, b"{\"secret\":\"overwrite\"}").unwrap_err();
    assert!(
        err.to_string().contains("symlink"),
        "expected symlink refusal, got: {err}"
    );
    assert_eq!(fs::read(&real_secret).unwrap(), b"{\"secret\":\"orig\"}");

    let err_draft = DraftStore::default().save_to(&secret_link).unwrap_err();
    assert!(
        err_draft.to_string().contains("symlink"),
        "expected symlink refusal for draft store, got: {err_draft}"
    );
    assert_eq!(fs::read(&real_secret).unwrap(), b"{\"secret\":\"orig\"}");

    // 3. Dangling symlink is refused even for non-secret configs.
    let dangling_link = cfg_home.join("dangling.toml");
    assert!(try_create_file_symlink(
        &dotfiles.join("does-not-exist.toml"),
        &dangling_link
    ));
    let err = write_atomic_config(&dangling_link, b"x = 1\n").unwrap_err();
    assert!(
        err.to_string().contains("broken symlink"),
        "unexpected dangling symlink error: {err}"
    );

    // 4. Symlink to a directory is refused.
    let target_dir = dotfiles.join("subdir");
    fs::create_dir_all(&target_dir).unwrap();
    let dir_link = cfg_home.join("dirlink.toml");
    if try_create_dir_symlink(&target_dir, &dir_link) {
        let err = write_atomic_config(&dir_link, b"x = 1\n").unwrap_err();
        assert!(
            err.to_string().contains("directory"),
            "unexpected directory symlink error: {err}"
        );
    }
}
