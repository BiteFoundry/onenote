#![allow(unused_imports)]

use std::sync::{Arc, Mutex};

use axum::{
    body::Bytes,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use onenote_cli::{
    auth::{AuthManager, StoredTokens},
    cli,
    config::AppConfig,
    graph::GraphClient,
    mcp,
    models::OnenoteScope,
    serve::{self, AppState as ServeState},
    storage::Storage,
};

use crate::server::*;

#[tokio::test]
async fn e2e_onenote_crud_xhtml_fts5_resource_download() {
    let (base_url, mock_state, server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());

    // 1. Notebooks, sections, pages
    let notebooks = cli::load_onenote_notebooks(&storage, &graph, false, true, false)
        .await
        .unwrap();
    assert_eq!(notebooks.len(), 1);
    assert_eq!(notebooks[0].display_name, "Engineering");

    let (_nb, sections) =
        cli::load_onenote_sections(&storage, &graph, Some("Engineering"), true, false)
            .await
            .unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].display_name, "Specs");

    let (_sec, pages) =
        cli::list_onenote_pages_helper(&storage, &graph, "Engineering/Specs", 20, true, false)
            .await
            .unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].title, "Architecture Spec");

    // 2. Read page detail with parsed blocks, todo, and embedded image resource
    let detail = cli::load_onenote_page_detail(&storage, &graph, "me|page-1", false)
        .await
        .unwrap();
    assert_eq!(detail.summary.title, "Architecture Spec");
    assert!(detail.summary.has_todo);
    assert_eq!(detail.resources.len(), 1);
    assert!(detail.resources[0].is_image);

    // 3. FTS5 search finds cached page body
    let hits = cli::search_onenote_helper(&storage, &graph, "standalone", None, false, 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].page_id, "page-1");

    // 4. Surgical to-do toggle PATCH
    let (after_todo, block_id, completed) =
        cli::toggle_onenote_todo_helper(&storage, &graph, "me|page-1", None, Some(0))
            .await
            .unwrap();
    assert!(completed);
    assert!(block_id.contains("todo-1"));
    assert!(after_todo.raw_xhtml.contains("to-do:completed"));

    // 5. Surgical block update & append
    let after_update = cli::update_onenote_page_helper(
        &storage,
        &graph,
        "me|page-1",
        None,
        Some("Updated Block Copy"),
        Some("p:{body-1}"),
    )
    .await
    .unwrap();
    assert!(after_update.body_plain.contains("Updated Block Copy"));

    let after_append =
        cli::append_onenote_page_helper(&storage, &graph, "me|page-1", "Appended Section", &[])
            .await
            .unwrap();
    assert!(after_append.body_plain.contains("Appended Section"));

    // 6. Resource download returns canonical `{ ok, path, file_name, mime_type, size_bytes, is_image }`
    let (_d, _idx, dl) =
        cli::download_onenote_resource_helper(&cfg, &storage, &graph, "me|page-1", Some(0), None)
            .await
            .unwrap();
    assert!(dl.ok);
    assert!(dl.is_image);
    assert_eq!(dl.mime_type, "image/png");
    assert!(dl.size_bytes > 0);
    assert!(std::path::Path::new(&dl.path).is_file());

    // 7. Create notebook, section, page, and delete page
    let created_nb = graph
        .create_onenote_notebook(&OnenoteScope::Me, "Personal")
        .await
        .unwrap();
    assert_eq!(created_nb.display_name, "Personal");

    let (_sec2, created_page) = cli::create_onenote_page_helper(
        &storage,
        &graph,
        "Specs",
        "Created E2E Page",
        "## Notes\n- [ ] Verify CI",
        Vec::new(),
        Some(0),
    )
    .await
    .unwrap();
    let del_key = cli::delete_onenote_page_helper(&storage, &graph, &created_page.page_key)
        .await
        .unwrap();
    assert_eq!(del_key, created_page.page_key);
    assert!(mock_state
        .deleted_pages
        .lock()
        .unwrap()
        .contains(&created_page.id));

    server.abort();
}

#[tokio::test]
async fn e2e_http_serve_and_mcp_tools() {
    let (base_url, mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());

    // --- Part A: HTTP API (`onenote serve`) ---
    let state = Arc::new(ServeState {
        config: cfg.clone(),
        graph: graph.clone(),
        storage: storage.clone(),
        api_key: Some("secret-key".to_string()),
        mcp_allow_write: false,
        mcp_max_output_chars: None,
    });
    let app = serve::build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = listener.local_addr().unwrap();
    let api_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();
    let health: Value = http
        .get(format!("http://{api_addr}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["service"], "onenote-cli");

    // Unauthorized without API key
    let unauth = http
        .get(format!("http://{api_addr}/v1/onenote/notebooks"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authorized notebooks, sections, pages, resource download
    let nb_resp: Value = http
        .get(format!(
            "http://{api_addr}/v1/onenote/notebooks?refresh=true"
        ))
        .header("x-api-key", "secret-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nb_resp["notebooks"].as_array().unwrap().len(), 1);

    let dl_resp: Value = http
        .post(format!(
            "http://{api_addr}/v1/onenote/pages/me%7Cpage-1/resources/download"
        ))
        .header("Authorization", "Bearer secret-key")
        .json(&json!({ "index": 0 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dl_resp["ok"], true);
    assert_eq!(dl_resp["is_image"], true);
    assert_eq!(dl_resp["mime_type"], "image/png");
    assert!(dl_resp["size_bytes"].as_u64().unwrap() > 0);
    assert!(dl_resp["path"].as_str().is_some());
    assert!(dl_resp["file_name"].as_str().is_some());

    let original_pages = mock.pages.lock().unwrap().clone();
    let original_xhtml = mock.page_xhtml.lock().unwrap().clone();
    let unsupported = http
        .post(format!("http://{api_addr}/v1/onenote/pages"))
        .header("Authorization", "Bearer secret-key")
        .json(&json!({ "section": "me|sec-1", "title": "Subpage", "level": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(unsupported.status(), StatusCode::BAD_REQUEST);
    let error: Value = unsupported.json().await.unwrap();
    assert!(error["error"].as_str().unwrap().contains("top-level"));

    let unsupported = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "create_page", "arguments": {
                "section": "me|sec-1", "title": "Subpage", "level": 2
            }}
        }),
    )
    .await
    .unwrap();
    assert_eq!(unsupported["result"]["isError"], true);
    assert!(unsupported["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("top-level"));
    assert_eq!(*mock.pages.lock().unwrap(), original_pages);
    assert_eq!(*mock.page_xhtml.lock().unwrap(), original_xhtml);
    assert!(mock.patches_received.lock().unwrap().is_empty());

    // --- Part B: MCP JSON-RPC 2.0 server ---
    let init = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    )
    .await
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "onenote-cli");

    let listed = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
    )
    .await
    .unwrap();
    let tool_names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "whoami",
        "list_notebooks",
        "list_sections",
        "list_pages",
        "get_page",
        "create_notebook",
        "create_section",
        "rename_section",
        "create_page",
        "append_page",
        "update_block",
        "update_page",
        "toggle_todo",
        "delete_page",
        "search_pages",
        "download_resource",
    ] {
        assert!(
            tool_names.contains(&expected),
            "missing required MCP tool: {expected}"
        );
    }

    let patch_start = mock.patches_received.lock().unwrap().len();
    for (requested, expected, writes) in [
        (Some(true), true, 1),
        (Some(true), true, 1),
        (Some(false), false, 2),
        (None, true, 3),
    ] {
        let mut arguments =
            json!({ "page": "me|page-1", "block_id": "p:{todo-1}", "compact": false });
        if let Some(state) = requested {
            arguments["completed"] = json!(state);
        }
        let response = mcp::handle_request_value(
            &cfg,
            &graph,
            &storage,
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "toggle_todo", "arguments": arguments }
            }),
        )
        .await
        .unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        let value = &response["result"]["structuredContent"];
        assert_eq!(value["completed"], expected);
        assert_eq!(
            value["page"]["body_markdown"]
                .as_str()
                .unwrap()
                .contains("- [x]"),
            expected
        );
        assert_eq!(
            mock.patches_received.lock().unwrap().len() - patch_start,
            writes
        );
    }

    // Call MCP `download_resource` and check canonical JSON fields
    let mcp_dl = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "download_resource",
                "arguments": { "page": "me|page-1", "index": 0 }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(mcp_dl["result"]["isError"], false);
    let sc = &mcp_dl["result"]["structuredContent"];
    assert_eq!(sc["ok"], true);
    assert_eq!(sc["is_image"], true);
    assert_eq!(sc["mime_type"], "image/png");
    assert!(sc["size_bytes"].as_u64().unwrap() > 0);
    assert!(std::path::Path::new(sc["path"].as_str().unwrap()).is_file());

    // Call MCP `search_pages`
    let mcp_search = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "search_pages",
                "arguments": { "query": "Architecture" }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(mcp_search["result"]["isError"], false);
    assert!(!mcp_search["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap()
        .is_empty());

    // Call MCP `delete_page` without confirm: true -> must return isError: true
    let mcp_del_guard = mcp::handle_request_value(
        &cfg,
        &graph,
        &storage,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "delete_page",
                "arguments": { "page": "me|page-1", "confirm": false }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(mcp_del_guard["result"]["isError"], true);

    api_server.abort();
    graph_server.abort();
}

#[tokio::test]
async fn e2e_cli_zero_ttl_fetches_fresh_and_cached_flag_uses_cache() {
    let (base_url, mock_state, server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url.clone(), dir.path());
    assert_eq!(cfg.cli_cache_ttl_secs, 0);

    // 1. A `0` TTL override (refresh = false, cached = false) fetches 1 notebook
    let first =
        cli::load_onenote_notebooks_with_cache(&storage, &graph, false, false, false, false)
            .await
            .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(*mock_state.notebook_list_hits.lock().unwrap(), 1);

    // 2. Add a 2nd personal notebook on MockGraph; next default call MUST fetch fresh without --refresh
    mock_state.notebooks.lock().unwrap().push(json!({
        "id": "nb-2",
        "displayName": "Product Specs",
        "isDefault": false,
        "isShared": false,
        "userRole": "Owner",
        "createdDateTime": "2026-11-19T00:00:00Z",
        "lastModifiedDateTime": "2026-11-19T10:00:00Z"
    }));
    let second =
        cli::load_onenote_notebooks_with_cache(&storage, &graph, false, false, false, false)
            .await
            .unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!(*mock_state.notebook_list_hits.lock().unwrap(), 2);

    // 3. Add a 3rd notebook on MockGraph; --cached returns cached 2 immediately without hitting Graph
    mock_state.notebooks.lock().unwrap().push(json!({
        "id": "nb-3",
        "displayName": "Design Notes",
        "isDefault": false,
        "isShared": false,
        "userRole": "Owner"
    }));
    let from_cache =
        cli::load_onenote_notebooks_with_cache(&storage, &graph, false, false, false, true)
            .await
            .unwrap();
    assert_eq!(from_cache.len(), 2);
    assert_eq!(*mock_state.notebook_list_hits.lock().unwrap(), 2);

    // 4. --cached on an EMPTY cache falls back to Graph (unlike --offline which stays network-free)
    let empty_storage = Storage::open_in_memory().unwrap();
    let offline_empty =
        cli::load_onenote_notebooks_with_cache(&empty_storage, &graph, false, false, true, false)
            .await
            .unwrap();
    assert!(offline_empty.is_empty());
    assert_eq!(*mock_state.notebook_list_hits.lock().unwrap(), 2);

    let cached_fallback =
        cli::load_onenote_notebooks_with_cache(&empty_storage, &graph, false, false, false, true)
            .await
            .unwrap();
    assert_eq!(cached_fallback.len(), 3);
    assert_eq!(*mock_state.notebook_list_hits.lock().unwrap(), 3);

    // 5. Non-zero TTL serves personal cache, while --include-teams still fetches group notebooks!
    mock_state.joined_teams.lock().unwrap().push(json!({
        "id": "grp-1",
        "displayName": "Platform Team"
    }));
    mock_state.group_notebooks.lock().unwrap().insert(
        "grp-1".to_string(),
        vec![json!({
            "id": "nb-team-1",
            "displayName": "Platform Team Notebook",
            "isDefault": false,
            "isShared": true,
            "userRole": "Contributor"
        })],
    );

    let mut ttl_cfg = cfg.clone();
    ttl_cfg.cli_cache_ttl_secs = 300;
    let ttl_tokens = StoredTokens {
        access_token: "e2e-test-token".to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: Some("user-1".to_string()),
        user_display_name: Some("Alice Engineer".to_string()),
        user_email: Some("alice@contoso.com".to_string()),
        auth_mode: "access_token".to_string(),
    };
    let ttl_auth = AuthManager::from_tokens(ttl_cfg.clone(), ttl_tokens);
    let ttl_graph = GraphClient::new(ttl_cfg, ttl_auth)
        .unwrap()
        .with_my_user_id("user-1");
    let ttl_storage = Storage::open_in_memory().unwrap();

    // Fetch personal notebooks (populates personal cursor only)
    let personal_nbs = cli::load_onenote_notebooks(&ttl_storage, &ttl_graph, false, false, false)
        .await
        .unwrap();
    assert_eq!(personal_nbs.len(), 3);
    let hits_after_personal = *mock_state.notebook_list_hits.lock().unwrap();

    // Repeat personal call within TTL -> cache hit (no extra Graph request)
    let personal_cached =
        cli::load_onenote_notebooks(&ttl_storage, &ttl_graph, false, false, false)
            .await
            .unwrap();
    assert_eq!(personal_cached.len(), 3);
    assert_eq!(
        *mock_state.notebook_list_hits.lock().unwrap(),
        hits_after_personal
    );

    // Now request --include-teams -> must fetch group notebooks instead of returning personal-only cache
    let with_teams = cli::load_onenote_notebooks(&ttl_storage, &ttl_graph, true, false, false)
        .await
        .unwrap();
    assert_eq!(with_teams.len(), 4);
    assert!(with_teams.iter().any(|n| n.id == "nb-team-1"));
    assert_eq!(
        *mock_state.notebook_list_hits.lock().unwrap(),
        hits_after_personal + 1
    );

    server.abort();
}

/// NEW-01: the HTTP API must not be reachable from a web page (cross-origin
/// requests, DNS rebinding) and must not act without the API key.
#[tokio::test]
async fn e2e_http_serve_guard_blocks_cross_site_and_rebinding() {
    let (base_url, mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());
    let state = |api_key: Option<&str>| {
        Arc::new(ServeState {
            config: cfg.clone(),
            graph: graph.clone(),
            storage: storage.clone(),
            api_key: api_key.map(str::to_string),
            mcp_allow_write: false,
            mcp_max_output_chars: None,
        })
    };
    async fn spawn_api(app: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }
    let http = reqwest::Client::new();

    // --- Default (loopback) guard with a key ---
    let (addr, keyed_server) = spawn_api(serve::build_router(state(Some("secret-key")))).await;

    // (a) Preflight from a foreign origin gets no CORS grant.
    let preflight = http
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/v1/onenote/pages/me%7Cpage-1"),
        )
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "DELETE")
        .header("Access-Control-Request-Headers", "authorization")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::FORBIDDEN);
    assert!(preflight
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    // (b) DNS rebinding: an attacker-controlled Host is refused, key or not.
    for host in ["evil.example", "127.0.0.1.evil.example:8793"] {
        let rebound = http
            .get(format!("http://{addr}/v1/onenote/notebooks"))
            .header("Host", host)
            .header("x-api-key", "secret-key")
            .send()
            .await
            .unwrap();
        assert_eq!(rebound.status(), StatusCode::MISDIRECTED_REQUEST, "{host}");
        let body: Value = rebound.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }
    let rebound_health = http
        .get(format!("http://{addr}/health"))
        .header("Host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound_health.status(), StatusCode::MISDIRECTED_REQUEST);

    // (c) A "simple" cross-site GET is refused even with a valid key, and
    // never reaches Graph.
    let hits_before = *mock.notebook_list_hits.lock().unwrap();
    let cross_site = http
        .get(format!("http://{addr}/v1/onenote/notebooks?refresh=true"))
        .header("Origin", "https://evil.example")
        .header("x-api-key", "secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
    assert!(cross_site
        .headers()
        .get("access-control-allow-origin")
        .is_none());
    assert_eq!(*mock.notebook_list_hits.lock().unwrap(), hits_before);

    // (d) Destructive call without (or with a wrong) key: 401, nothing deleted.
    for key in [None, Some("secret-kez"), Some("")] {
        let mut request = http.delete(format!("http://{addr}/v1/onenote/pages/me%7Cpage-1"));
        if let Some(key) = key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert!(mock.deleted_pages.lock().unwrap().is_empty());

    // (e) /health stays key-free for a valid Host (IP and name).
    let health = http
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert!(health
        .headers()
        .get("access-control-allow-origin")
        .is_none());
    let health_by_name = http
        .get(format!("http://{addr}/health"))
        .header("Host", format!("LOCALHOST:{}", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(health_by_name.status(), StatusCode::OK);
    keyed_server.abort();

    // An empty configured key must not mean "no key".
    let (addr, empty_key_server) = spawn_api(serve::build_router(state(Some("")))).await;
    let empty = http
        .get(format!("http://{addr}/v1/onenote/notebooks"))
        .header("x-api-key", "")
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::UNAUTHORIZED);
    empty_key_server.abort();

    // A keyless router (`--allow-keyless`) keeps the Host and Origin checks.
    let (addr, keyless_server) = spawn_api(serve::build_router(state(None))).await;
    let keyless_ok = http
        .get(format!("http://{addr}/v1/onenote/notebooks"))
        .send()
        .await
        .unwrap();
    assert_eq!(keyless_ok.status(), StatusCode::OK);
    let keyless_rebound = http
        .get(format!("http://{addr}/v1/onenote/notebooks"))
        .header("Host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(keyless_rebound.status(), StatusCode::MISDIRECTED_REQUEST);
    let keyless_cross_site = http
        .delete(format!("http://{addr}/v1/onenote/pages/me%7Cpage-1"))
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(keyless_cross_site.status(), StatusCode::FORBIDDEN);
    assert!(mock.deleted_pages.lock().unwrap().is_empty());
    keyless_server.abort();

    // (f) `--cors-origin` echoes exactly the configured origin and nothing else.
    let guard = serve::ServeGuard::new(
        "127.0.0.1",
        &["notes.corp.example".to_string()],
        &["https://app.example.com".to_string()],
    )
    .unwrap();
    let (addr, cors_server) = spawn_api(serve::build_router_with_guard(
        state(Some("secret-key")),
        guard,
    ))
    .await;
    let allowed = http
        .get(format!("http://{addr}/v1/onenote/notebooks"))
        .header("Origin", "https://app.example.com")
        .header("x-api-key", "secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(
        allowed.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    let allowed_preflight = http
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/v1/onenote/pages/me%7Cpage-1"),
        )
        .header("Origin", "https://app.example.com")
        .header("Access-Control-Request-Method", "DELETE")
        .send()
        .await
        .unwrap();
    assert!(
        allowed_preflight.status().is_success(),
        "expected 2xx CORS preflight status, got {}",
        allowed_preflight.status()
    );
    assert_eq!(
        allowed_preflight.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert!(allowed_preflight.headers()["access-control-allow-methods"]
        .to_str()
        .unwrap()
        .contains("DELETE"));
    // The allowed origin still needs the key.
    let allowed_no_key = http
        .get(format!("http://{addr}/v1/onenote/notebooks"))
        .header("Origin", "https://app.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_no_key.status(), StatusCode::UNAUTHORIZED);
    let other_origin = http
        .get(format!("http://{addr}/health"))
        .header("Origin", "https://app.example.com.evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(other_origin.status(), StatusCode::FORBIDDEN);
    let extra_host = http
        .get(format!("http://{addr}/health"))
        .header("Host", "notes.corp.example:8793")
        .send()
        .await
        .unwrap();
    assert_eq!(extra_host.status(), StatusCode::OK);
    cors_server.abort();

    graph_server.abort();
}

async fn spawn_serve(state: ServeState) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let app = serve::build_router(Arc::new(state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

/// `POST /mcp` with the headers a Streamable HTTP client sends.
async fn post_mcp(
    addr: std::net::SocketAddr,
    api_key: Option<&str>,
    message: Value,
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("http://{addr}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .json(&message);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

fn tool_call(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
}

fn listed_tools(reply: &Value) -> Vec<String> {
    reply["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn e2e_http_mcp_is_read_only_by_default_without_desktop_tools_or_host_paths() {
    let (base_url, mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());
    let state = |api_key: Option<&str>, mcp_allow_write: bool| ServeState {
        config: cfg.clone(),
        graph: graph.clone(),
        storage: storage.clone(),
        api_key: api_key.map(str::to_string),
        mcp_allow_write,
        mcp_max_output_chars: None,
    };
    let (read_addr, read_server) = spawn_serve(state(Some("secret-key"), false)).await;
    let (write_addr, write_server) = spawn_serve(state(None, true)).await;
    let key = Some("secret-key");

    // `/mcp` sits behind the same API key as the REST routes.
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "e2e", "version": "1" }
        }
    });
    let (status, _) = post_mcp(read_addr, None, initialize.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, init) = post_mcp(read_addr, key, initialize).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        init["result"]["serverInfo"]["name"], "onenote-cli",
        "{init}"
    );

    // Read-only by default; the desktop COM tools are never offered or callable.
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
    let read_tools = listed_tools(&post_mcp(read_addr, key, list.clone()).await.1);
    assert!(read_tools.iter().any(|t| t == "get_page"), "{read_tools:?}");
    for hidden in [
        "create_notebook",
        "create_page",
        "desktop_set_page_level",
        "desktop_rename_section",
    ] {
        assert!(
            !read_tools.iter().any(|t| t == hidden),
            "{hidden} is listed"
        );
    }
    let (_, blocked) = post_mcp(
        read_addr,
        key,
        tool_call(3, "create_notebook", json!({ "name": "Nope" })),
    )
    .await;
    assert_eq!(blocked["result"]["isError"], true, "{blocked}");
    let blocked_text = blocked["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        blocked_text.contains("read-only") && blocked_text.contains("--mcp-allow-write"),
        "{blocked}"
    );
    assert_eq!(mock.notebooks.lock().unwrap().len(), 1);

    // The eager handler checks explicit keys before it reaches Graph.
    let (_, bad_key) = post_mcp(
        read_addr,
        key,
        tool_call(4, "get_page", json!({ "page": "group:|page-1" })),
    )
    .await;
    assert_eq!(bad_key["result"]["isError"], true, "{bad_key}");
    assert!(bad_key["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Invalid OneNote scope ID"));
    let (_, page) = post_mcp(
        read_addr,
        key,
        tool_call(5, "get_page", json!({ "page": "me|page-1" })),
    )
    .await;
    assert_eq!(page["result"]["isError"], false, "{page}");

    // `--mcp-allow-write` adds write tools, but never desktop tools or server paths.
    let write_tools = listed_tools(&post_mcp(write_addr, None, list).await.1);
    assert!(write_tools.iter().any(|t| t == "create_page"));
    assert!(
        !write_tools.iter().any(|t| t.starts_with("desktop_")),
        "{write_tools:?}"
    );
    let (_, desktop) = post_mcp(
        write_addr,
        None,
        tool_call(
            6,
            "desktop_rename_section",
            json!({ "section": "me|sec-1", "name": "Renamed" }),
        ),
    )
    .await;
    assert!(desktop["error"]["message"].is_string(), "{desktop}");
    let (_, images) = post_mcp(
        write_addr,
        None,
        tool_call(
            7,
            "create_page",
            json!({
                "section": "me|sec-1", "title": "With image", "markdown": "x",
                "image_paths": ["C:/secret.png"]
            }),
        ),
    )
    .await;
    assert_eq!(images["result"]["isError"], true, "{images}");
    assert_eq!(*mock.page_post_hits.lock().unwrap(), 0);
    let (_, out_dir) = post_mcp(
        write_addr,
        None,
        tool_call(
            8,
            "download_resource",
            json!({ "page": "me|page-1", "index": 0, "out_dir": "C:/Windows/Temp" }),
        ),
    )
    .await;
    assert_eq!(out_dir["result"]["isError"], true, "{out_dir}");
    let (_, download) = post_mcp(
        write_addr,
        None,
        tool_call(
            9,
            "download_resource",
            json!({ "page": "me|page-1", "index": 0 }),
        ),
    )
    .await;
    let saved = &download["result"]["structuredContent"];
    let file_name = saved["file_name"]
        .as_str()
        .unwrap_or_else(|| panic!("{download}"));
    assert_eq!(saved["path"], file_name);
    assert!(dir.path().join(file_name).is_file());

    read_server.abort();
    write_server.abort();
    graph_server.abort();
}

#[tokio::test]
async fn e2e_create_returns_the_remote_object_when_the_cache_write_fails() {
    let (base_url, _mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());
    let (addr, server) = spawn_serve(ServeState {
        config: cfg,
        graph,
        storage: storage.clone(),
        api_key: None,
        mcp_allow_write: true,
        mcp_max_output_chars: None,
    })
    .await;
    let http = reqwest::Client::new();
    let create = |path: &str, body: Value| {
        let request = http
            .post(format!("http://{addr}/v1/onenote/{path}"))
            .json(&body);
        async move {
            let response = request.send().await.unwrap();
            (response.status(), response.json::<Value>().await.unwrap())
        }
    };

    // Track 0: a clean create carries no `warnings` field.
    let (status, notebook) = create("notebooks", json!({ "name": "Clean" })).await;
    assert_eq!(status, StatusCode::OK, "{notebook}");
    assert_eq!(notebook["notebook"]["id"], "nb-new");
    assert!(notebook.get("warnings").is_none(), "{notebook}");
    let (status, section) = create(
        "sections",
        json!({ "notebook": "me|nb-1", "name": "Clean" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{section}");
    assert!(section.get("warnings").is_none(), "{section}");

    // Graph created the object, so a failed cache write is a warning: an error would
    // invite a retry that creates a duplicate.
    storage
        .conn()
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_nb_insert BEFORE INSERT ON onenote_notebooks
                 BEGIN SELECT RAISE(ABORT, 'cache write blocked'); END;
             CREATE TRIGGER no_nb_update BEFORE UPDATE ON onenote_notebooks
                 BEGIN SELECT RAISE(ABORT, 'cache write blocked'); END;
             CREATE TRIGGER no_sec_insert BEFORE INSERT ON onenote_sections
                 BEGIN SELECT RAISE(ABORT, 'cache write blocked'); END;
             CREATE TRIGGER no_sec_update BEFORE UPDATE ON onenote_sections
                 BEGIN SELECT RAISE(ABORT, 'cache write blocked'); END;",
        )
        .unwrap();
    for (path, body, field) in [
        ("notebooks", json!({ "name": "Second" }), "notebook"),
        (
            "sections",
            json!({ "notebook": "me|nb-1", "name": "Second" }),
            "section",
        ),
    ] {
        let (status, created) = create(path, body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert!(created[field]["id"].is_string(), "{created}");
        let warnings = created["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{created}");
        assert!(warnings[0]
            .as_str()
            .unwrap()
            .contains("local cache was not updated"));
    }
    let (_, over_mcp) = post_mcp(
        addr,
        None,
        tool_call(1, "create_notebook", json!({ "name": "Third" })),
    )
    .await;
    let result = &over_mcp["result"]["structuredContent"];
    assert_eq!(result["notebook"]["id"], "nb-new", "{over_mcp}");
    assert_eq!(
        result["warnings"].as_array().unwrap().len(),
        1,
        "{over_mcp}"
    );

    server.abort();
    graph_server.abort();
}

#[tokio::test]
async fn e2e_http_patch_replaces_text_inside_one_block() {
    let (base_url, mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (cfg, graph, storage) = make_test_runtime(base_url, dir.path());
    let (addr, server) = spawn_serve(ServeState {
        config: cfg,
        graph,
        storage,
        api_key: None,
        mcp_allow_write: false,
        mcp_max_output_chars: None,
    })
    .await;
    let http = reqwest::Client::new();
    let url = format!("http://{addr}/v1/onenote/pages/me%7Cpage-1");

    let response = http
        .patch(&url)
        .json(&json!({
            "block_id": "p:{body-1}",
            "replace_text": "for details",
            "with_text": "for every detail"
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = mock
        .patches_received
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert!(sent.contains(r#""target":"p:{body-1}""#), "{sent}");
    assert!(sent.contains("for every detail"), "{sent}");
    assert!(sent.contains("https://docs.example.com/onenote"), "{sent}");

    let half = http
        .patch(&url)
        .json(&json!({ "block_id": "p:{body-1}", "replace_text": "for details" }))
        .send()
        .await
        .unwrap();
    assert_eq!(half.status(), StatusCode::BAD_REQUEST);
    assert_eq!(mock.patches_received.lock().unwrap().len(), 1);

    server.abort();
    graph_server.abort();
}

#[tokio::test]
async fn e2e_explicit_keys_fetch_one_entity_without_pruning_siblings() {
    use onenote_cli::{models::OnenoteNotebook, resolver};

    let (base_url, mock, graph_server) = spawn_mock_graph().await;
    let dir = tempfile::tempdir().unwrap();
    let (_cfg, graph, storage) = make_test_runtime(base_url, dir.path());
    let sibling = OnenoteNotebook {
        notebook_key: "me|nb-old".into(),
        id: "nb-old".into(),
        scope: OnenoteScope::Me,
        display_name: "Archive".into(),
        color: None,
        is_default: false,
        is_shared: false,
        user_role: None,
        created_at: None,
        last_modified_at: None,
        created_by: None,
        web_url: None,
    };
    storage
        .upsert_onenote_notebooks(std::slice::from_ref(&sibling))
        .unwrap();
    let cached_keys = || {
        let mut keys: Vec<String> = storage
            .list_onenote_notebooks()
            .unwrap()
            .into_iter()
            .map(|nb| nb.notebook_key)
            .collect();
        keys.sort();
        keys
    };
    let single_gets = || mock.single_get_hits.lock().unwrap().clone();

    // Cold miss, cache hit, forced refresh: one GET each time Graph is needed.
    for (force_refresh, gets) in [(false, 1), (false, 1), (true, 2)] {
        let nb = resolver::resolve_notebook_with_refresh(
            &graph,
            &storage,
            "me|nb-1",
            false,
            force_refresh,
        )
        .await
        .unwrap();
        assert_eq!(nb.notebook_key, "me|nb-1");
        assert_eq!(single_gets().len(), gets);
    }
    assert_eq!(cached_keys(), ["me|nb-1", "me|nb-old"]);
    assert_eq!(*mock.notebook_list_hits.lock().unwrap(), 0);

    // A section comes from one GET and must belong to the requested notebook.
    let section = resolver::resolve_section_with_refresh(
        &graph,
        &storage,
        "me|sec-1",
        Some("me|nb-1"),
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(section.section_key, "me|sec-1");
    assert_eq!(single_gets().last().unwrap(), "sections/sec-1");
    let err = resolver::resolve_section_with_refresh(
        &graph,
        &storage,
        "me|sec-1",
        Some("me|nb-old"),
        false,
        false,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("is not in notebook"), "{err}");
    assert_eq!(*mock.notebook_list_hits.lock().unwrap(), 0);

    // Offline misses stay local; a title containing `|` still uses name matching.
    let gets_before = single_gets().len();
    let empty = Storage::open_in_memory().unwrap();
    let err = resolver::resolve_notebook_with_refresh(&graph, &empty, "me|nb-1", true, false)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("No cached OneNote notebooks"),
        "{err}"
    );
    mock.notebooks
        .lock()
        .unwrap()
        .push(json!({ "id": "nb-pipe", "displayName": "Q1 | Plans" }));
    let piped =
        resolver::resolve_notebook_with_refresh(&graph, &storage, "Q1 | Plans", false, false)
            .await
            .unwrap();
    assert_eq!(piped.id, "nb-pipe");
    assert_eq!(*mock.notebook_list_hits.lock().unwrap(), 1);
    assert_eq!(single_gets().len(), gets_before);

    graph_server.abort();
}
