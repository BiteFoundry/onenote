use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use tempfile::tempdir;
use tokio::net::TcpListener;

use super::external::*;
use super::jwt::*;
use super::oauth::*;
use super::token_store::*;
use super::*;
use crate::config::{EnvVarGuard, TEST_ENV_LOCK as ENV_LOCK};

#[test]
fn test_default_scopes_contract() {
    assert_eq!(
        DEFAULT_SCOPES,
        &[
            "Notes.Read",
            "Notes.ReadWrite",
            "Notes.Create",
            "User.Read",
            "offline_access",
        ]
    );
}

#[test]
fn test_pkce_s256_rfc7636_vector() {
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    assert_eq!(compute_pkce_s256(verifier), expected);
}

#[test]
fn test_stored_tokens_expiry_skew() {
    let now = chrono::Utc::now().timestamp();
    let fresh = StoredTokens {
        access_token: "tok".into(),
        refresh_token: Some("rt".into()),
        expires_at: now + 300,
        client_id: "cid".into(),
        tenant_id: "common".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    assert!(!fresh.is_expired_soon(90));
    assert!(fresh.is_expired_soon(300));

    let expiring = StoredTokens {
        expires_at: now + 30,
        ..fresh
    };
    assert!(expiring.is_expired_soon(90));
    assert!(!expiring.is_expired_soon(10));
}

#[test]
fn test_file_fallback_roundtrip_and_delete() {
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("nested").join("credentials.json");

    assert!(load_tokens_from_path(&cred_path).unwrap().is_none());

    let tokens = StoredTokens {
        access_token: "eyJ-access".into(),
        refresh_token: Some("0.AR-refresh".into()),
        expires_at: 1_900_000_000,
        client_id: "client-123".into(),
        tenant_id: "tenant-456".into(),
        user_id: Some("user-1".into()),
        user_display_name: Some("Alice".into()),
        user_email: Some("alice@example.com".into()),
        auth_mode: "pkce".into(),
    };

    save_tokens_to_path(&tokens, &cred_path).unwrap();
    assert!(cred_path.exists());

    let loaded = load_tokens_from_path(&cred_path).unwrap().unwrap();
    assert_eq!(loaded, tokens);

    delete_tokens_at_path(&cred_path).unwrap();
    assert!(!cred_path.exists());
    assert!(load_tokens_from_path(&cred_path).unwrap().is_none());
}

#[tokio::test]
async fn test_direct_access_token_login_and_valid_token() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let cfg = AppConfig {
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        ..AppConfig::default()
    };

    let tok = StoredTokens {
        access_token: "direct-tok".into(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 1800,
        client_id: cfg.client_id.clone(),
        tenant_id: cfg.tenant_id.clone(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let mgr = AuthManager::from_tokens(cfg, tok);
    assert_eq!(mgr.valid_access_token().await.unwrap(), "direct-tok");
    assert!(!mgr.is_refreshable().await);
}

#[tokio::test]
async fn test_client_credentials_login_and_concurrent_refresh() {
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();

    let app = Router::new().route(
        "/tenant-1/oauth2/v2.0/token",
        post(move |body: String| {
            let hits = hits_clone.clone();
            async move {
                let count = hits.fetch_add(1, Ordering::SeqCst) + 1;
                if body.contains("grant_type=client_credentials") {
                    Json(serde_json::json!({
                        "access_token": format!("cc-token-{count}"),
                        "expires_in": 3600
                    }))
                } else {
                    Json(serde_json::json!({
                        "access_token": format!("refreshed-token-{count}"),
                        "refresh_token": "new-rt",
                        "expires_in": 3600
                    }))
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("creds.json");

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        ..AppConfig::default()
    };

    let dummy = StoredTokens {
        access_token: "old".into(),
        refresh_token: Some("rt-0".into()),
        expires_at: 0,
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let mgr = AuthManager::from_tokens(cfg.clone(), dummy).with_token_path(cred_path.clone());
    let logged_in = mgr
        .login(&LoginOptions {
            client_secret: Some("secret-xyz".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(logged_in.auth_mode, "client_credentials");
    assert_eq!(logged_in.access_token, "cc-token-1");

    let expired_tok = StoredTokens {
        access_token: "stale-tok".into(),
        refresh_token: Some("rt-1".into()),
        expires_at: chrono::Utc::now().timestamp() + 300,
        client_id: "cid".into(),
        tenant_id: "tenant-1".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let mgr2 = Arc::new(
        AuthManager::from_tokens(cfg, expired_tok.clone()).with_token_path(cred_path.clone()),
    );
    save_tokens_to_path(&expired_tok, &cred_path).unwrap();
    let hits_before = hits.load(Ordering::SeqCst);
    let (r1, r2, r3) = tokio::join!(
        mgr2.refresh_for_failed_token("stale-tok"),
        mgr2.refresh_for_failed_token("stale-tok"),
        mgr2.refresh_for_failed_token("stale-tok"),
    );
    assert_eq!(r1.unwrap().access_token, r2.unwrap().access_token);
    assert_eq!(r3.unwrap().refresh_token.as_deref(), Some("new-rt"));
    assert_eq!(hits.load(Ordering::SeqCst) - hits_before, 1);
}

#[tokio::test]
async fn test_hot_reload_external_f12_token_from_disk() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("credentials.json");
    let now = chrono::Utc::now().timestamp();

    let initial = StoredTokens {
        access_token: "f12-old-token".into(),
        refresh_token: None,
        expires_at: now + 20,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Tester".into()),
        user_email: None,
        auth_mode: "access_token".into(),
    };
    save_tokens_to_path(&initial, &cred_path).unwrap();

    let mgr =
        AuthManager::from_tokens(AppConfig::default(), initial).with_token_path(cred_path.clone());

    let externally_refreshed = StoredTokens {
        access_token: "f12-fresh-token".into(),
        refresh_token: None,
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Tester".into()),
        user_email: None,
        auth_mode: "access_token".into(),
    };
    save_tokens_to_path(&externally_refreshed, &cred_path).unwrap();

    assert_eq!(mgr.valid_access_token().await.unwrap(), "f12-fresh-token");
}

#[test]
fn test_linux_secret_service_availability_detection() {
    let dir = tempdir().unwrap();
    let existing_socket = dir.path().join("bus");
    std::fs::write(&existing_socket, b"").unwrap();
    let existing_str = existing_socket.to_string_lossy().to_string();
    let missing_str = dir.path().join("missing-bus").to_string_lossy().to_string();

    assert!(!linux_secret_service_likely_available_with(
        None,
        false,
        |p| p.exists()
    ));
    assert!(!linux_secret_service_likely_available_with(
        Some("   "),
        false,
        |p| p.exists()
    ));

    let missing_addr = format!("unix:path={missing_str}");
    assert!(!linux_secret_service_likely_available_with(
        Some(&missing_addr),
        false,
        |p| p.exists()
    ));

    let existing_addr = format!("unix:path={existing_str},guid=123456");
    assert!(linux_secret_service_likely_available_with(
        Some(&existing_addr),
        false,
        |p| p.exists()
    ));

    assert!(!linux_secret_service_likely_available_with(
        Some(&existing_addr),
        true,
        |p| p.exists()
    ));

    let multi_addr = format!("unix:path={missing_str};unix:path={existing_str}");
    assert!(linux_secret_service_likely_available_with(
        Some(&multi_addr),
        false,
        |p| p.exists()
    ));

    assert!(linux_secret_service_likely_available_with(
        Some("unix:abstract=/tmp/dbus-test"),
        false,
        |p| p.exists()
    ));
}

#[test]
fn test_should_open_browser_headless_linux_and_overrides() {
    assert!(!should_open_browser_with_env(
        false,
        Some("1"),
        Some(":0"),
        None,
        None
    ));
    assert!(!should_open_browser_with_env(
        true,
        Some("true"),
        Some(":0"),
        Some("wayland-0"),
        Some("Ubuntu")
    ));
    assert!(should_open_browser_with_env(false, None, None, None, None));
    assert!(!should_open_browser_with_env(true, None, None, None, None));
    assert!(!should_open_browser_with_env(
        true,
        Some("0"),
        Some("  "),
        Some(""),
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        Some(":0"),
        None,
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        None,
        Some("wayland-0"),
        None
    ));
    assert!(should_open_browser_with_env(
        true,
        None,
        None,
        None,
        Some("AlmaLinux-8")
    ));
}

fn make_test_jwt_with_encoder(payload: &serde_json::Value, standard_padded: bool) -> String {
    use base64::engine::general_purpose::STANDARD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let json_bytes = serde_json::to_vec(payload).unwrap();
    let body = if standard_padded {
        STANDARD.encode(json_bytes)
    } else {
        URL_SAFE_NO_PAD.encode(json_bytes)
    };
    format!("{header}.{body}.sig")
}

#[test]
fn test_parse_jwt_claims_padded_and_standard_base64() {
    let exp = 1_893_456_000_i64;
    let payload = serde_json::json!({
        "exp": exp,
        "oid": "oid-user-123?>",
        "name": "Bob",
        "upn": "bob@contoso.com",
        "tid": "tenant-abc",
        "appid": "app-xyz"
    });
    let jwt_std = make_test_jwt_with_encoder(&payload, true);
    let jwt_url = make_test_jwt_with_encoder(&payload, false);

    for tok in [&jwt_std, &jwt_url, &format!("Bearer {jwt_std}")] {
        let claims = parse_jwt_claims(tok).expect("claims must parse");
        assert_eq!(claims.exp, Some(exp));
        assert_eq!(claims.user_id.as_deref(), Some("oid-user-123?>"));
        assert_eq!(claims.user_display_name.as_deref(), Some("Bob"));
        assert_eq!(claims.user_email.as_deref(), Some("bob@contoso.com"));
        assert_eq!(claims.tenant_id.as_deref(), Some("tenant-abc"));
        assert_eq!(claims.client_id.as_deref(), Some("app-xyz"));
    }
}

#[test]
fn test_read_external_token_file_raw_and_azure_cli_json() {
    let _env_lock = ENV_LOCK.blocking_lock();
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cfg = AppConfig::default();
    let future_exp = chrono::Utc::now().timestamp() + 3600;
    let jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": future_exp,
            "oid": "oid-42",
            "name": "Alice",
            "upn": "alice@example.com",
            "tid": "tid-42",
            "appid": "cid-42"
        }),
        true,
    );

    let raw_path = dir.path().join("access_token");
    std::fs::write(&raw_path, format!("\u{feff}\n  Bearer {jwt}  \n\n")).unwrap();
    let raw_tok = read_external_token_file(&raw_path, &cfg).unwrap();
    assert_eq!(raw_tok.access_token, jwt);
    assert_eq!(raw_tok.expires_at, future_exp);
    assert_eq!(raw_tok.user_id.as_deref(), Some("oid-42"));
    assert_eq!(raw_tok.auth_mode, "token_file");

    let az_path = dir.path().join("az.json");
    let az_json = serde_json::json!({
        "accessToken": jwt,
        "expiresOn": "2030-01-15T12:00:00Z",
        "tenant": "az-tenant",
        "tokenType": "Bearer"
    });
    std::fs::write(&az_path, az_json.to_string()).unwrap();
    let az_tok = read_external_token_file(&az_path, &cfg).unwrap();
    assert_eq!(az_tok.access_token, jwt);
    assert_eq!(az_tok.expires_at, 1_894_708_800);
    assert_eq!(az_tok.tenant_id, "az-tenant");
    assert_eq!(az_tok.auth_mode, "token_file");

    let empty_path = dir.path().join("empty");
    std::fs::write(&empty_path, "\u{feff}   \n").unwrap();
    let err = read_external_token_file(&empty_path, &cfg).unwrap_err();
    assert!(err.to_string().contains("Token file is empty"));
}

#[tokio::test]
async fn test_token_refresh_cmd_auto_refreshes_expiring_token_file() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("access_token");
    let now = chrono::Utc::now().timestamp();

    let soon_jwt =
        make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 60, "oid": "u-1" }), false);
    let fresh_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({ "exp": now + 3600, "oid": "u-1" }),
        false,
    );
    std::fs::write(&token_path, &soon_jwt).unwrap();

    let mut cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        token_refresh_mins: 5,
        ..AppConfig::default()
    };
    #[cfg(windows)]
    {
        cfg.token_refresh_cmd = format!("echo {fresh_jwt}> \"{}\"", token_path.display());
    }
    #[cfg(not(windows))]
    {
        cfg.token_refresh_cmd =
            format!("printf '%s\\n' '{fresh_jwt}' > '{}'", token_path.display());
    }

    let mgr = AuthManager::new(cfg).unwrap();
    assert!(mgr.is_refreshable().await);
    assert_eq!(mgr.valid_access_token().await.unwrap(), fresh_jwt);
    assert_eq!(mgr.current_tokens().await.unwrap().access_token, fresh_jwt);
}

#[tokio::test]
async fn test_token_refresh_cmd_failure_fallback_and_bail() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("access_token");
    let now = chrono::Utc::now().timestamp();

    let soon_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 120 }), false);
    std::fs::write(&token_path, &soon_jwt).unwrap();
    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        token_refresh_mins: 5,
        token_refresh_cmd: "exit 1".to_string(),
        ..AppConfig::default()
    };

    let mgr = AuthManager::new(cfg.clone()).unwrap();
    assert_eq!(mgr.valid_access_token().await.unwrap(), soon_jwt);

    let expired_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now - 60 }), false);
    std::fs::write(&token_path, &expired_jwt).unwrap();
    let err = mgr.valid_access_token().await.unwrap_err();
    assert!(err.to_string().contains("External token refresh failed"));
}

#[tokio::test]
async fn test_expired_external_tokens_return_clear_expiry_error() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("expired_token");
    let now = chrono::Utc::now().timestamp();
    let expired_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now - 120 }), false);
    std::fs::write(&token_path, &expired_jwt).unwrap();

    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        ..AppConfig::default()
    };
    let mgr_file = AuthManager::new(cfg.clone()).unwrap();
    assert!(!mgr_file.is_refreshable().await);
    let msg_file = mgr_file.valid_access_token().await.unwrap_err().to_string();
    assert!(msg_file.contains("Token expired (exp:") && msg_file.contains("auth_mode=token_file"));

    let env_tok = env_access_token_from_str(&expired_jwt, &AppConfig::default()).unwrap();
    assert_eq!(env_tok.auth_mode, "env_token");
    let mgr_env = AuthManager::from_tokens(AppConfig::default(), env_tok);
    let msg_env = mgr_env.valid_access_token().await.unwrap_err().to_string();
    assert!(msg_env.contains("Token expired (exp:") && msg_env.contains("auth_mode=env_token"));
}

#[tokio::test]
async fn test_external_token_skips_keyring_and_persistence() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let cred_path = dir.path().join("should_not_be_created_creds.json");
    let token_path = dir.path().join("ext_token");
    let now = chrono::Utc::now().timestamp();
    let fresh_jwt = make_test_jwt_with_encoder(&serde_json::json!({ "exp": now + 3600 }), false);
    std::fs::write(&token_path, &fresh_jwt).unwrap();

    let cfg = AppConfig {
        token_file: token_path.to_string_lossy().to_string(),
        ..AppConfig::default()
    };
    assert!(should_skip_keyring_on_init(&cfg));

    let ext_tok = read_external_token_file(&token_path, &cfg).unwrap();
    let mgr = AuthManager::from_tokens(cfg, ext_tok).with_token_path(cred_path.clone());
    mgr.update_identity(
        "u-ext".into(),
        "External User".into(),
        Some("ext@example.com".into()),
    )
    .await
    .unwrap();
    assert!(!cred_path.exists());
}

#[test]
fn test_diagnose_access_token_scopes_onenote_permissions() {
    let read_only_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Notes.Read",
            "oid": "u-1"
        }),
        false,
    );
    let diag_read = diagnose_access_token_scopes(&read_only_jwt);
    assert!(diag_read.has_scope_claims);
    assert!(diag_read.can_read_notes);
    assert!(!diag_read.can_write_notes);
    assert!(!diag_read.can_create_notes);
    assert!(diag_read
        .warnings
        .iter()
        .any(|w| w.contains("Notes.ReadWrite")));

    let full_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Notes.Read Notes.ReadWrite Notes.Create offline_access",
            "oid": "u-2"
        }),
        false,
    );
    let diag_full = diagnose_access_token_scopes(&full_jwt);
    assert!(diag_full.has_scope_claims);
    assert!(diag_full.can_read_notes);
    assert!(diag_full.can_write_notes);
    assert!(diag_full.can_create_notes);
    assert!(diag_full.warnings.is_empty());

    let app_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "roles": ["Notes.Read.All", "Group.Read.All"],
            "appid": "app-1"
        }),
        false,
    );
    let diag_app = diagnose_access_token_scopes(&app_jwt);
    assert!(diag_app.can_read_notes);
    assert!(!diag_app.can_write_notes);
    assert!(diag_app.can_read_groups);

    let opaque = diagnose_access_token_scopes("opaque-non-jwt-token");
    assert!(!opaque.has_scope_claims);
    assert!(opaque.warnings.is_empty());
}

#[test]
fn test_explain_graph_permission_error_onenote_403_vs_network() {
    let read_only_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "scp": "User.Read Notes.Read"
        }),
        false,
    );
    let explained_patch = explain_graph_permission_error(
        "Graph API error (PATCH https://graph.microsoft.com/v1.0/me/onenote/pages/p1/content): 403 Forbidden [ErrorAccessDenied]",
        Some(&read_only_jwt),
    )
    .expect("403 on PATCH must be explained");
    assert!(explained_patch.contains("403"));
    assert!(explained_patch.contains("Notes.ReadWrite"));

    let explained_post = explain_graph_permission_error(
        "Graph API error (POST https://graph.microsoft.com/v1.0/me/onenote/sections/s1/pages): 403 Forbidden",
        Some(&read_only_jwt),
    )
    .expect("403 on POST must be explained");
    assert!(explained_post.contains("Notes.Create"));

    assert_eq!(
        explain_graph_permission_error(
            "Graph HTTP request failed (GET http://127.0.0.1:40312/v1.0/me/onenote/notebooks): connection refused",
            Some(&read_only_jwt),
        ),
        None
    );
}

#[tokio::test]
async fn test_shared_teams_token_file_fallback_with_onenote_and_teams_only_scopes() {
    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let teams_tok_path = dir.path().join("shared_teams_token.txt");
    std::fs::write(
        teams_dir.join("config.toml"),
        format!(
            "token_file = \"{}\"\n",
            teams_tok_path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    let now = chrono::Utc::now().timestamp();
    let teams_only_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Chat.ReadWrite"
        }),
        false,
    );
    std::fs::write(&teams_tok_path, &teams_only_jwt).unwrap();

    let onenote_cred_path = dir.path().join("onenote_creds.json");
    let cfg = AppConfig {
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // 1. Teams-only token in teams-cli token_file must NOT be reused
    let mgr_skip = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(onenote_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    assert!(mgr_skip.current_tokens().await.is_none());
    assert!(mgr_skip.valid_access_token().await.is_err());

    // 2. Token with OneNote scopes in teams-cli token_file IS reused with (mtime, len) caching
    let onenote_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Notes.ReadWrite Notes.Create"
        }),
        false,
    );
    std::fs::write(&teams_tok_path, &onenote_jwt).unwrap();
    let tok1 = mgr_skip.current_tokens().await.unwrap();
    assert_eq!(tok1.auth_mode, "shared_teams_token_file");
    assert_eq!(tok1.access_token, onenote_jwt);
    assert_eq!(mgr_skip.valid_access_token().await.unwrap(), onenote_jwt);

    // 3. Updating token file content (even opaque) invalidates (mtime, len) cache
    std::fs::write(&teams_tok_path, "opaque-shared-m365-token-v2").unwrap();
    let tok2 = mgr_skip.current_tokens().await.unwrap();
    assert_eq!(tok2.auth_mode, "shared_teams_token_file");
    assert_eq!(tok2.access_token, "opaque-shared-m365-token-v2");

    // 4. share_m365_auth = false disables fallback completely
    let mut disabled_cfg = cfg;
    disabled_cfg.share_m365_auth = false;
    let mgr_disabled = AuthManager::empty_for_test(disabled_cfg)
        .with_token_path(onenote_cred_path)
        .with_legacy_teams_dir(teams_dir);
    assert!(mgr_disabled.current_tokens().await.is_none());
}

#[tokio::test]
async fn test_shared_teams_session_reuse_and_silent_refresh_upgrade() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let reject_consent = Arc::new(AtomicBool::new(false));
    let reject_clone = reject_consent.clone();
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = refresh_hits.clone();
    let now = chrono::Utc::now().timestamp();
    let upgraded_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Notes.Read Notes.ReadWrite Notes.Create offline_access",
            "oid": "u-shared"
        }),
        false,
    );
    let upgraded_clone = upgraded_jwt.clone();

    let app = Router::new().route(
        "/tid-shared/oauth2/v2.0/token",
        post(move |body: String| {
            let reject = reject_clone.clone();
            let hits = hits_clone.clone();
            let jwt = upgraded_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                assert!(body.contains("grant_type=refresh_token"));
                assert!(body.contains("Notes.ReadWrite"));
                if reject.load(Ordering::SeqCst) {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": "invalid_grant",
                            "error_description": "AADSTS65001: The user or administrator has not consented to use the application."
                        })),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "access_token": jwt,
                            "refresh_token": "rt-upgraded",
                            "expires_in": 3600
                        })),
                    )
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let onenote_cred_path = dir.path().join("onenote-cli").join("credentials.json");

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // 1. Teams session already has Notes.ReadWrite -> reused directly without hitting token endpoint
    let teams_with_notes = StoredTokens {
        access_token: make_test_jwt_with_encoder(
            &serde_json::json!({
                "exp": now + 3600,
                "scp": "User.Read Chat.Read Notes.ReadWrite"
            }),
            false,
        ),
        refresh_token: Some("rt-teams".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        user_id: Some("u-shared".into()),
        user_display_name: Some("Shared User".into()),
        user_email: Some("shared@example.com".into()),
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_with_notes, &teams_dir.join("credentials.json")).unwrap();

    let mgr_reuse = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(onenote_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    let reused_tok = mgr_reuse.valid_access_token().await.unwrap();
    assert_eq!(reused_tok, teams_with_notes.access_token);
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        mgr_reuse.current_tokens().await.unwrap().auth_mode,
        "shared_teams_session"
    );

    // 2. Teams session has only Chat.Read + refresh_token -> silent refresh upgrades & persists to onenote-cli
    let teams_chat_only = StoredTokens {
        access_token: make_test_jwt_with_encoder(
            &serde_json::json!({
                "exp": now + 3600,
                "scp": "User.Read Chat.Read"
            }),
            false,
        ),
        refresh_token: Some("rt-teams".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "tid-shared".into(),
        user_id: Some("u-shared".into()),
        user_display_name: Some("Shared User".into()),
        user_email: Some("shared@example.com".into()),
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_chat_only, &teams_dir.join("credentials.json")).unwrap();

    let mgr_upgrade = AuthManager::empty_for_test(cfg.clone())
        .with_token_path(onenote_cred_path.clone())
        .with_legacy_teams_dir(teams_dir.clone());
    let upgraded = mgr_upgrade.valid_access_token().await.unwrap();
    assert_eq!(upgraded, upgraded_jwt);
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
    let persisted = load_tokens_from_path(&onenote_cred_path).unwrap().unwrap();
    assert_eq!(persisted.access_token, upgraded_jwt);
    assert_eq!(persisted.refresh_token.as_deref(), Some("rt-upgraded"));
    assert_eq!(persisted.auth_mode, "shared_teams_session");

    // 3. Entra consent error -> clean English error instructing user to run `onenote login`
    reject_consent.store(true, Ordering::SeqCst);
    let onenote_cred_path_2 = dir.path().join("onenote-cli-2").join("credentials.json");
    let mgr_fail = AuthManager::empty_for_test(cfg)
        .with_token_path(onenote_cred_path_2)
        .with_legacy_teams_dir(teams_dir);
    let err = mgr_fail.valid_access_token().await.unwrap_err().to_string();
    assert!(err.contains("onenote login"), "unexpected error: {err}");
}

#[test]
fn test_stored_tokens_debug_redacts_secrets() {
    let tok = StoredTokens {
        access_token: "super-secret-access-token".into(),
        refresh_token: Some("super-secret-refresh-token".into()),
        expires_at: 1_900_000_000,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Alice".into()),
        user_email: Some("alice@example.com".into()),
        auth_mode: "pkce".into(),
    };
    let dbg = format!("{tok:?}");
    assert!(!dbg.contains("super-secret-access-token"));
    assert!(!dbg.contains("super-secret-refresh-token"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(dbg.contains("Alice"));
}

#[tokio::test]
async fn test_accept_pkce_callback_ignores_stray_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task =
        tokio::spawn(async move { accept_pkce_callback(&listener, "expected-state-123").await });

    let client = reqwest::Client::new();
    let stray1 = client
        .get(format!("http://{addr}/?foo=bar"))
        .send()
        .await
        .unwrap();
    assert_eq!(stray1.status(), reqwest::StatusCode::BAD_REQUEST);

    let stray2 = client
        .get(format!("http://{addr}/callback?code=wrong&state=bad-state"))
        .send()
        .await
        .unwrap();
    assert_eq!(stray2.status(), reqwest::StatusCode::BAD_REQUEST);

    let ok_resp = client
        .get(format!(
            "http://{addr}/?code=valid-auth-code&state=expected-state-123"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);

    let code = server_task.await.unwrap().unwrap();
    assert_eq!(code, "valid-auth-code");
}

#[tokio::test]
async fn test_from_tokens_is_ephemeral_and_never_persists_to_disk() {
    use axum::{routing::post, Json, Router};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let dir = tempdir().unwrap();
    let config_dir_str = dir.path().to_string_lossy().to_string();
    let _override_guard = EnvVarGuard::set(&[
        ("ONENOTE_CONFIG_DIR", Some(&config_dir_str)),
        ("ONENOTE_DISABLE_KEYRING", Some("1")),
    ]);
    let cred_path = dir.path().join("credentials.json");

    let app = Router::new().route(
        "/tenant-ephemeral/oauth2/v2.0/token",
        post(|| async {
            Json(serde_json::json!({
                "access_token": "ephemeral-refreshed-tok",
                "refresh_token": "ephemeral-new-rt",
                "expires_in": 3600
            }))
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        client_id: "cid-eph".into(),
        tenant_id: "tenant-ephemeral".into(),
        ..AppConfig::default()
    };

    let expired = StoredTokens {
        access_token: "ephemeral-old-tok".into(),
        refresh_token: Some("ephemeral-rt-0".into()),
        expires_at: chrono::Utc::now().timestamp() - 300,
        client_id: "cid-eph".into(),
        tenant_id: "tenant-ephemeral".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };

    let mgr = AuthManager::from_tokens(cfg, expired);
    assert!(mgr.ephemeral);
    assert!(mgr.token_path_override.is_none());

    // Refresh updates in-memory tokens without creating credentials.json on disk.
    let tok = mgr.valid_access_token().await.unwrap();
    assert_eq!(tok, "ephemeral-refreshed-tok");
    assert!(!cred_path.exists());

    let mem = mgr.current_tokens().await.unwrap();
    assert_eq!(mem.access_token, "ephemeral-refreshed-tok");
    assert_eq!(mem.refresh_token.as_deref(), Some("ephemeral-new-rt"));

    // Profile/identity cache update stays in memory and does not persist to disk.
    mgr.update_identity(
        "eph-u1".into(),
        "Ephemeral User".into(),
        Some("eph@example.com".into()),
    )
    .await
    .unwrap();
    assert!(!cred_path.exists());
    let after_identity = mgr.current_tokens().await.unwrap();
    assert_eq!(after_identity.user_id.as_deref(), Some("eph-u1"));
    assert_eq!(
        after_identity.user_display_name.as_deref(),
        Some("Ephemeral User")
    );
    assert_eq!(
        after_identity.user_email.as_deref(),
        Some("eph@example.com")
    );

    // Ephemeral AuthManager also never reads or deletes pre-existing disk credentials.
    save_tokens_to_path(&after_identity, &cred_path).unwrap();
    assert!(mgr.load_from_configured_source().unwrap().is_none());
    mgr.logout().await.unwrap();
    assert!(mgr.current_tokens().await.is_none());
    assert!(cred_path.exists());
}

#[tokio::test]
async fn test_expired_stored_access_token_bails_or_upgrades_shared_m365() {
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let now = chrono::Utc::now().timestamp();

    // 1. Expired non-refreshable stored access_token must bail with clear expiry error (never leak expired token)
    let expired_tok = StoredTokens {
        access_token: "expired-static-token".into(),
        refresh_token: None,
        expires_at: now - 120,
        client_id: "cid".into(),
        tenant_id: "common".into(),
        user_id: Some("u1".into()),
        user_display_name: Some("Tester".into()),
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let mgr_expired = AuthManager::from_tokens(AppConfig::default(), expired_tok.clone());
    let err = mgr_expired
        .valid_access_token()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.to_ascii_lowercase().contains("expired") && err.contains("onenote login"),
        "expected clear expiry error with login hint, got: {err}"
    );

    // 2. When share_m365_auth = true and a refreshable teams-cli token exists,
    // both valid_access_token() and current_tokens() silently upgrade to a valid OneNote token.
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = refresh_hits.clone();
    let upgraded_jwt = make_test_jwt_with_encoder(
        &serde_json::json!({
            "exp": now + 3600,
            "scp": "User.Read Notes.Read Notes.ReadWrite Notes.Create offline_access",
            "oid": "u-upgraded"
        }),
        false,
    );
    let jwt_clone = upgraded_jwt.clone();

    let app = Router::new().route(
        "/common/oauth2/v2.0/token",
        post(move |body: String| {
            let hits = hits_clone.clone();
            let jwt = jwt_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                assert!(body.contains("grant_type=refresh_token"));
                Json(serde_json::json!({
                    "access_token": jwt,
                    "refresh_token": "rt-upgraded",
                    "expires_in": 3600
                }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let teams_tok = StoredTokens {
        access_token: make_test_jwt_with_encoder(
            &serde_json::json!({
                "exp": now + 3600,
                "scp": "User.Read Chat.Read"
            }),
            false,
        ),
        refresh_token: Some("rt-teams-shared".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "common".into(),
        user_id: Some("u-upgraded".into()),
        user_display_name: Some("Shared User".into()),
        user_email: None,
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_tok, &teams_dir.join("credentials.json")).unwrap();

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        share_m365_auth: true,
        ..AppConfig::default()
    };

    // 2a. Expired non-refreshable stored token upgrades via valid_access_token()
    let cred_path_1 = dir.path().join("onenote-1").join("credentials.json");
    let mgr_upgrade_expired = AuthManager::from_tokens(cfg.clone(), expired_tok)
        .with_token_path(cred_path_1)
        .with_legacy_teams_dir(teams_dir.clone());
    let valid_tok = mgr_upgrade_expired.valid_access_token().await.unwrap();
    assert_eq!(valid_tok, upgraded_jwt);

    // 2b. Empty onenote token store upgrades via current_tokens() (for doctor / daemon start)
    let cred_path_2 = dir.path().join("onenote-2").join("credentials.json");
    let mgr_bootstrap_current = AuthManager::empty_for_test(cfg)
        .with_token_path(cred_path_2)
        .with_legacy_teams_dir(teams_dir);
    let cur = mgr_bootstrap_current
        .current_tokens()
        .await
        .expect("current_tokens() must bootstrap refreshable teams-cli token");
    assert_eq!(cur.access_token, upgraded_jwt);
    assert_eq!(cur.auth_mode, "shared_teams_session");
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_shared_teams_session_opaque_msa_token_does_not_loop_refresh() {
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = refresh_hits.clone();
    let opaque_msa_token = "EwB4A8l6BAAU-opaque-personal-msa-token-12345";

    let app = Router::new().route(
        "/consumers/oauth2/v2.0/token",
        post(move |body: String| {
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                assert!(body.contains("grant_type=refresh_token"));
                // Consumer MSA requests must stay on consumer-safe DEFAULT_SCOPES (no .All / Team scopes)
                assert!(!body.contains("Notes.Read.All"));
                assert!(!body.contains("Team.ReadBasic.All"));
                Json(serde_json::json!({
                    "access_token": opaque_msa_token,
                    "refresh_token": "rt-msa-upgraded",
                    "expires_in": 3600
                }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let teams_dir = dir.path().join("teams-cli");
    std::fs::create_dir_all(&teams_dir).unwrap();
    let now = chrono::Utc::now().timestamp();
    let teams_msa_tok = StoredTokens {
        access_token: "EwB4A8l6BAAU-initial-teams-opaque".into(),
        refresh_token: Some("rt-msa-teams".into()),
        expires_at: now + 3600,
        client_id: "cid".into(),
        tenant_id: "consumers".into(),
        user_id: None,
        user_display_name: Some("MSA User".into()),
        user_email: Some("msa@outlook.com".into()),
        auth_mode: "pkce".into(),
    };
    save_tokens_to_path(&teams_msa_tok, &teams_dir.join("credentials.json")).unwrap();

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        share_m365_auth: true,
        ..AppConfig::default()
    };

    let onenote_cred_path = dir.path().join("onenote-cli").join("credentials.json");
    let mgr = AuthManager::empty_for_test(cfg)
        .with_token_path(onenote_cred_path)
        .with_legacy_teams_dir(teams_dir);

    let tok1 = mgr.valid_access_token().await.unwrap();
    let tok2 = mgr.valid_access_token().await.unwrap();
    assert_eq!(tok1, opaque_msa_token);
    assert_eq!(tok2, opaque_msa_token);
    assert_eq!(
        refresh_hits.load(Ordering::SeqCst),
        1,
        "opaque MSA shared_teams_session token must not re-refresh on consecutive calls"
    );
}

#[tokio::test]
async fn test_effective_scopes_for_tenant_and_consent_fallback() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _env_lock = ENV_LOCK.lock().await;
    let _env_guard = EnvVarGuard::clear_auth_env();

    let cfg_default = AppConfig::default();
    let mgr_scopes = AuthManager::empty_for_test(cfg_default);

    // Consumer/common tenants remain consumer-safe
    for tenant in ["common", "consumers", CONSUMER_MSA_TENANT_ID] {
        let s = mgr_scopes.effective_scopes_for_tenant(tenant);
        assert_eq!(s, DEFAULT_SCOPES.join(" "), "tenant={tenant}");
        assert!(!s.contains("Notes.Read.All"));
        assert!(!s.contains("Team.ReadBasic.All"));
    }

    // Explicit org tenants include organizational scopes
    for tenant in [
        "organizations",
        "contoso.onmicrosoft.com",
        "11111111-2222-3333-4444-555555555555",
    ] {
        let s = mgr_scopes.effective_scopes_for_tenant(tenant);
        assert!(s.contains("Notes.Read.All"), "tenant={tenant}: {s}");
        assert!(s.contains("Notes.ReadWrite.All"), "tenant={tenant}: {s}");
        assert!(s.contains("Team.ReadBasic.All"), "tenant={tenant}: {s}");
    }

    // Org refresh falls back to DEFAULT_SCOPES on AADSTS65001 consent error
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let app = Router::new().route(
        "/contoso.onmicrosoft.com/oauth2/v2.0/token",
        post(move |body: String| {
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if body.contains("Team.ReadBasic.All") || body.contains("Notes.Read.All") {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": "invalid_grant",
                            "error_description": "AADSTS65001: Consent required for Team.ReadBasic.All"
                        })),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "access_token": "org-fallback-token",
                            "refresh_token": "rt-fallback",
                            "expires_in": 3600
                        })),
                    )
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        ..AppConfig::default()
    };
    let expired_org = StoredTokens {
        access_token: "old-org-token".into(),
        refresh_token: Some("rt-org".into()),
        expires_at: chrono::Utc::now().timestamp() - 60,
        client_id: "cid".into(),
        tenant_id: "contoso.onmicrosoft.com".into(),
        user_id: Some("u-org".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let mgr_org = AuthManager::from_tokens(cfg, expired_org);
    let refreshed = mgr_org.valid_access_token().await.unwrap();
    assert_eq!(refreshed, "org-fallback-token");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn login_success_page_names_onenote() {
    assert!(LOGIN_SUCCESS_HTML.contains("<title>OneNote CLI Login</title>"));
    assert!(LOGIN_SUCCESS_HTML.contains("Microsoft OneNote CLI Login Complete"));
    assert!(!LOGIN_SUCCESS_HTML.contains("Outlook"));
}
