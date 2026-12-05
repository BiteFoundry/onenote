use std::sync::Arc;

use axum::http::{header, StatusCode};
use bitefoundry_serve::{constant_time_eq, generate_session_token, is_loopback_host_header};
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::{config::AppConfig, graph::GraphClient, storage::Storage};

#[test]
fn guard_new_adds_bind_extra_hosts_and_exact_origins() {
    let guard = ServeGuard::new(
        "0.0.0.0",
        &["Notes.Corp.Example".to_string(), "::1".to_string()],
        &["https://App.Example.com/".to_string()],
    )
    .unwrap();
    assert!(guard.allowed_hosts.contains(&"0.0.0.0".to_string()));
    assert!(guard
        .allowed_hosts
        .contains(&"notes.corp.example".to_string()));
    assert!(guard.allowed_hosts.contains(&"[::1]".to_string()));
    assert_eq!(
        guard.allowed_origins,
        vec!["https://app.example.com".to_string()]
    );

    assert!(ServeGuard::loopback().allowed_origins.is_empty());

    for bad in [
        "*",
        "https://*.example.com",
        "app.example.com",
        "https://a.example/path",
        "file:///x",
    ] {
        assert!(
            ServeGuard::new("127.0.0.1", &[], &[bad.to_string()]).is_err(),
            "--cors-origin {bad} must be rejected"
        );
    }
}

#[test]
fn loopback_host_and_constant_time_eq_delegate_to_bitefoundry_serve() {
    for ok in [
        "127.0.0.1:8793",
        "localhost:8793",
        "LOCALHOST",
        "[::1]:8793",
        "localhost.",
    ] {
        assert!(is_loopback_host_header(ok), "{ok} should be allowed");
    }
    for bad in [
        "evil.example:8793",
        "127.0.0.1.evil.example",
        "localhost.evil.example:8793",
        "evil-localhost",
        "",
    ] {
        assert!(!is_loopback_host_header(bad), "{bad} should be refused");
    }

    assert!(constant_time_eq(b"secret-key", b"secret-key"));
    assert!(!constant_time_eq(b"secret-key", b"secret-kez"));
    assert!(!constant_time_eq(b"secret-key", b"secret"));
    assert!(!constant_time_eq(b"", b"secret"));
    assert!(constant_time_eq(b"", b""));
}

#[test]
fn key_policy_generates_a_key_on_loopback_by_default() {
    assert_eq!(
        resolve_key_policy("127.0.0.1", true, None, None, false).unwrap(),
        KeyPolicy::Generated
    );
    assert_eq!(
        resolve_key_policy("127.0.0.1", true, None, None, true).unwrap(),
        KeyPolicy::Keyless
    );
    assert_eq!(
        resolve_key_policy("127.0.0.1", true, Some(" abc "), None, false).unwrap(),
        KeyPolicy::Provided("abc".to_string())
    );
    assert_eq!(
        resolve_key_policy("127.0.0.1", true, None, Some("from-env"), false).unwrap(),
        KeyPolicy::Provided("from-env".to_string())
    );
    // The flag wins over the environment.
    assert_eq!(
        resolve_key_policy("127.0.0.1", true, Some("flag"), Some("env"), false).unwrap(),
        KeyPolicy::Provided("flag".to_string())
    );
}

#[test]
fn key_policy_requires_a_key_off_loopback() {
    for allow_keyless in [false, true] {
        let err = resolve_key_policy("0.0.0.0", false, None, None, allow_keyless)
            .unwrap_err()
            .to_string();
        assert!(err.contains("non-loopback"), "{err}");
        assert!(err.contains("ONENOTE_API_KEY"), "{err}");
    }
    assert_eq!(
        resolve_key_policy("0.0.0.0", false, Some("k"), None, false).unwrap(),
        KeyPolicy::Provided("k".to_string())
    );
}

#[test]
fn key_policy_rejects_empty_and_conflicting_keys() {
    assert!(resolve_key_policy("127.0.0.1", true, Some(""), None, false).is_err());
    assert!(resolve_key_policy("127.0.0.1", true, Some("   "), None, false).is_err());
    assert!(resolve_key_policy("127.0.0.1", true, None, Some(""), false).is_err());
    assert!(resolve_key_policy("127.0.0.1", true, Some(""), Some("env"), false).is_err());
    assert!(resolve_key_policy("127.0.0.1", true, Some("k"), None, true).is_err());
}

#[test]
fn generated_session_tokens_are_unique_and_64_hex_chars() {
    let a = generate_session_token();
    let b = generate_session_token();
    assert_ne!(a, b);
    assert_eq!(a.len(), 64);
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
}

fn seeded_storage() -> Storage {
    use crate::models::{
        OnenoteNotebook, OnenotePageDetail, OnenotePageSummary, OnenoteScope, OnenoteSection,
    };
    let storage = Storage::open_in_memory().unwrap();
    let nb = OnenoteNotebook {
        notebook_key: "me|nb-1".to_string(),
        id: "nb-1".to_string(),
        scope: OnenoteScope::Me,
        display_name: "Engineering".to_string(),
        color: Some("blue".to_string()),
        is_default: true,
        is_shared: false,
        user_role: Some("Owner".to_string()),
        created_at: Some("2026-01-01T00:00:00Z".to_string()),
        last_modified_at: Some("2026-01-02T00:00:00Z".to_string()),
        created_by: Some("Alice".to_string()),
        web_url: Some("https://onedrive.live.com/nb-1".to_string()),
    };
    let sec = OnenoteSection {
        section_key: "me|sec-1".to_string(),
        id: "sec-1".to_string(),
        scope: OnenoteScope::Me,
        notebook_id: Some("nb-1".to_string()),
        notebook_name: Some("Engineering".to_string()),
        parent_section_group_id: None,
        parent_section_group_name: None,
        display_name: "Specs".to_string(),
        color: None,
        is_default: true,
        pages_url: None,
        created_at: Some("2026-01-01T00:00:00Z".to_string()),
        last_modified_at: Some("2026-01-02T00:00:00Z".to_string()),
        web_url: None,
    };
    let detail = OnenotePageDetail {
        summary: OnenotePageSummary {
            page_key: "me|page-1".to_string(),
            id: "page-1".to_string(),
            scope: OnenoteScope::Me,
            section_id: "sec-1".to_string(),
            section_name: Some("Specs".to_string()),
            notebook_id: Some("nb-1".to_string()),
            notebook_name: Some("Engineering".to_string()),
            title: "Architecture Spec".to_string(),
            level: 0,
            order: 0,
            created_at: Some("2026-01-01T00:00:00Z".to_string()),
            last_modified_at: Some("2026-01-02T00:00:00Z".to_string()),
            content_url: None,
            web_url: None,
            preview_text: Some("System architecture overview".to_string()),
            has_todo: false,
        },
        raw_xhtml: "<html><body><p>System architecture overview</p></body></html>".to_string(),
        body_markdown: "# Architecture Spec\nSystem architecture overview".to_string(),
        body_plain: "Architecture Spec\nSystem architecture overview".to_string(),
        blocks: Vec::new(),
        resources: Vec::new(),
        primary_div_id: None,
        synced_at: Some("2026-01-02T00:05:00Z".to_string()),
    };
    storage.upsert_onenote_notebooks(&[nb]).unwrap();
    storage.upsert_onenote_sections(&[sec]).unwrap();
    storage.upsert_onenote_page_detail(&detail).unwrap();
    storage
}

async fn spawn_test_server(
    api_key: Option<&str>,
    guard: ServeGuard,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let cfg = AppConfig::default();
    let auth = crate::auth::AuthManager::empty_for_test(cfg.clone());
    let graph = GraphClient::new(cfg.clone(), auth)
        .unwrap()
        .with_my_user_id("test-user");
    let storage = seeded_storage();
    let state = Arc::new(AppState {
        config: cfg,
        graph,
        storage,
        api_key: api_key.map(str::to_string),
        mcp_allow_write: false,
        mcp_max_output_chars: None,
    });
    let app = build_router_with_guard(state, guard);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

#[tokio::test]
async fn http_health_returns_200_even_with_api_key_enabled() {
    let (addr, server) = spawn_test_server(Some("secret-token"), ServeGuard::loopback()).await;
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["service"], "onenote-cli");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));

    server.abort();
}

#[tokio::test]
async fn http_offline_cache_reads_return_seeded_json() {
    let (addr, server) = spawn_test_server(None, ServeGuard::loopback()).await;
    let client = reqwest::Client::new();

    let nb_resp = client
        .get(format!("http://{addr}/v1/onenote/notebooks?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(nb_resp.status(), StatusCode::OK);
    let nb_body: Value = nb_resp.json().await.unwrap();
    assert_eq!(nb_body["ok"], true);
    let notebooks = nb_body["notebooks"].as_array().unwrap();
    assert_eq!(notebooks.len(), 1);
    assert_eq!(notebooks[0]["notebook_key"], "me|nb-1");
    assert_eq!(notebooks[0]["display_name"], "Engineering");

    let sec_resp = client
        .get(format!("http://{addr}/v1/onenote/sections?offline=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(sec_resp.status(), StatusCode::OK);
    let sec_body: Value = sec_resp.json().await.unwrap();
    assert_eq!(sec_body["ok"], true);
    assert_eq!(sec_body["sections"][0]["section_key"], "me|sec-1");

    let search_resp = client
        .get(format!("http://{addr}/v1/onenote/search?q=Architecture"))
        .send()
        .await
        .unwrap();
    assert_eq!(search_resp.status(), StatusCode::OK);
    let search_body: Value = search_resp.json().await.unwrap();
    assert_eq!(search_body["ok"], true);
    assert_eq!(search_body["hits"][0]["page_key"], "me|page-1");

    server.abort();
}

#[tokio::test]
async fn http_bearer_and_api_key_auth_enforced() {
    let (addr, server) = spawn_test_server(Some("top-secret-42"), ServeGuard::loopback()).await;
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/v1/onenote/notebooks?offline=true");

    let missing = client.get(&url).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    let missing_body: Value = missing.json().await.unwrap();
    assert_eq!(missing_body["ok"], false);

    let wrong = client
        .get(&url)
        .header(header::AUTHORIZATION, "Bearer wrong-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let valid_bearer = client
        .get(&url)
        .header(header::AUTHORIZATION, "Bearer top-secret-42")
        .send()
        .await
        .unwrap();
    assert_eq!(valid_bearer.status(), StatusCode::OK);
    let bearer_body: Value = valid_bearer.json().await.unwrap();
    assert_eq!(bearer_body["ok"], true);

    let valid_x_key = client
        .get(&url)
        .header("x-api-key", "top-secret-42")
        .send()
        .await
        .unwrap();
    assert_eq!(valid_x_key.status(), StatusCode::OK);

    server.abort();
}

#[tokio::test]
async fn http_guard_rejects_foreign_origin_host_and_sec_fetch_site() {
    let guard =
        ServeGuard::new("127.0.0.1", &[], &["https://trusted.example".to_string()]).unwrap();
    let (addr, server) = spawn_test_server(None, guard).await;
    let client = reqwest::Client::new();

    // Foreign Origin -> 403 Forbidden
    let bad_origin = client
        .get(format!("http://{addr}/health"))
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let bad_origin_body: Value = bad_origin.json().await.unwrap();
    assert_eq!(bad_origin_body["ok"], false);

    // Sec-Fetch-Site: cross-site without an explicitly allowed Origin -> 403 Forbidden
    let cross_site = client
        .get(format!("http://{addr}/v1/onenote/notebooks?offline=true"))
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    // Foreign Host (DNS rebinding guard) -> 421 Misdirected Request
    let bad_host = client
        .get(format!("http://{addr}/health"))
        .header(header::HOST, "evil.example:8793")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::MISDIRECTED_REQUEST);
    let bad_host_body: Value = bad_host.json().await.unwrap();
    assert_eq!(bad_host_body["ok"], false);

    // Configured Origin -> 200 OK with exact echoed Access-Control-Allow-Origin
    let good_origin = client
        .get(format!("http://{addr}/health"))
        .header(header::ORIGIN, "https://trusted.example")
        .send()
        .await
        .unwrap();
    assert_eq!(good_origin.status(), StatusCode::OK);
    assert_eq!(
        good_origin
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("https://trusted.example")
    );

    server.abort();
}

#[tokio::test]
async fn http_unknown_route_returns_404_and_unversioned_alias_works() {
    let (addr, server) = spawn_test_server(Some("alias-key"), ServeGuard::loopback()).await;
    let client = reqwest::Client::new();

    let unknown_root = client
        .get(format!("http://{addr}/does-not-exist"))
        .header(header::AUTHORIZATION, "Bearer alias-key")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_root.status(), StatusCode::NOT_FOUND);

    let unknown_v1 = client
        .get(format!("http://{addr}/v1/onenote/does-not-exist"))
        .header(header::AUTHORIZATION, "Bearer alias-key")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_v1.status(), StatusCode::NOT_FOUND);

    let alias_ok = client
        .get(format!("http://{addr}/onenote/notebooks?offline=true"))
        .header(header::AUTHORIZATION, "Bearer alias-key")
        .send()
        .await
        .unwrap();
    assert_eq!(alias_ok.status(), StatusCode::OK);
    let alias_body: Value = alias_ok.json().await.unwrap();
    assert_eq!(alias_body["ok"], true);
    assert_eq!(alias_body["notebooks"].as_array().unwrap().len(), 1);

    server.abort();
}
