use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use bitefoundry_runtime::daemon::{
    connect_ipc, dir_short_hash, ipc_roundtrip, read_json_or_clean, read_limited_line,
    select_unix_socket_path, select_unix_socket_path_with_xdg, write_json_line,
    write_secret_file_atomic, AuthenticatedRequest, DaemonPaths, DaemonRequest, DaemonResponse,
    DaemonRuntimeInfo, ScopeMatchPolicy, DEFAULT_MAX_IPC_FRAME_BYTES,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    sync::{mpsc, watch},
};

use super::*;

struct TestDaemonHarness {
    _dir: tempfile::TempDir,
    paths: DaemonPaths,
    focus_rx: watch::Receiver<FocusTarget>,
    nudge_rx: mpsc::UnboundedReceiver<SyncCommand>,
    engine_event_tx: mpsc::UnboundedSender<CoreEvent>,
    handle: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl TestDaemonHarness {
    async fn start(user_id: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = daemon_paths_for(dir.path());
        let (focus_tx, focus_rx) = watch::channel(FocusTarget::default());
        let (nudge_tx, nudge_rx) = mpsc::unbounded_channel::<SyncCommand>();
        let (engine_event_tx, engine_event_rx) = mpsc::unbounded_channel::<CoreEvent>();
        let sync_ctrl = SyncController::from_channels(focus_tx, nudge_tx);

        let task_paths = paths.clone();
        let uid = user_id.map(str::to_string);
        let storage = Storage::open_in_memory().unwrap();
        let handle = tokio::spawn(async move {
            run_daemon_with_engine(task_paths, uid, storage, sync_ctrl, engine_event_rx, false)
                .await
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if paths.state_file.exists() && is_daemon_alive_fast_at(&paths, user_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Self {
            _dir: dir,
            paths,
            focus_rx,
            nudge_rx,
            engine_event_tx,
            handle: Some(handle),
        }
    }

    async fn wait_exit(&mut self) -> Result<()> {
        if let Some(handle) = self.handle.take() {
            handle.await??;
        }
        Ok(())
    }
}

impl Drop for TestDaemonHarness {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

#[tokio::test]
async fn daemon_lifecycle_status_and_graceful_shutdown() {
    let mut harness = TestDaemonHarness::start(Some("user-1")).await;
    assert_eq!(
        harness.paths.state_file.file_name().unwrap(),
        "onenote-daemon.json"
    );
    assert_eq!(
        harness.paths.lock_file.file_name().unwrap(),
        "onenote-daemon.lock"
    );

    assert!(is_daemon_alive_fast_at(&harness.paths, Some("user-1")));
    assert!(is_daemon_alive_fast_at(&harness.paths, None));
    assert!(!is_daemon_alive_fast_at(&harness.paths, Some("other-user")));

    let status = query_daemon_status_at(&harness.paths).await.unwrap();
    assert!(status.running);
    assert_eq!(status.pid, Some(std::process::id()));
    assert_eq!(status.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(status.user_id.as_deref(), Some("user-1"));
    assert_eq!(status.attached_clients, 0);

    #[cfg(windows)]
    {
        assert_eq!(status.transport.as_deref(), Some("pipe"));
        assert!(status
            .endpoint
            .as_deref()
            .unwrap()
            .starts_with(r"\\.\pipe\onenote-cli-daemon-"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&harness.paths.state_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        if status.transport.as_deref() == Some("unix") {
            assert!(status
                .endpoint
                .as_deref()
                .unwrap()
                .ends_with("onenote-daemon.sock"));
        }
    }

    let stopped = stop_daemon_at(&harness.paths).await.unwrap();
    assert!(stopped);
    harness.wait_exit().await.unwrap();

    assert!(!harness.paths.state_file.exists());
    assert!(!is_daemon_alive_fast_at(&harness.paths, Some("user-1")));
    let after = query_daemon_status_at(&harness.paths).await.unwrap();
    assert!(!after.running);
}

#[tokio::test]
async fn daemon_rejects_wrong_secret_token() {
    let mut harness = TestDaemonHarness::start(Some("user-sec")).await;
    let info = read_json_or_clean::<DaemonRuntimeInfo>(&harness.paths.state_file).unwrap();
    assert_eq!(info.secret.len(), 64);

    let stream = connect_ipc(
        &ipc_transport_config(),
        &info.transport,
        &info.endpoint,
        Duration::from_millis(500),
    )
    .await
    .unwrap();
    let (read_half, mut write_half) = tokio::io::split(stream);
    let bad_frame = AuthenticatedRequest::<(), ()> {
        secret: "0".repeat(64),
        request: DaemonRequest::Status,
    };
    write_json_line(&mut write_half, &bad_frame).await.unwrap();

    let mut lines = BufReader::new(read_half).lines();
    let resp_line = lines.next_line().await.unwrap().unwrap();
    let resp: DaemonResponse<CoreEvent> = serde_json::from_str(&resp_line).unwrap();
    assert!(matches!(resp, DaemonResponse::Error { ref message } if message == "unauthorized"));

    let status = query_daemon_status_at(&harness.paths).await.unwrap();
    assert!(status.running);

    assert!(stop_daemon_at(&harness.paths).await.unwrap());
    harness.wait_exit().await.unwrap();
}

#[tokio::test]
async fn tui_attach_broadcast_and_disconnect_keeps_daemon_alive() {
    let mut harness = TestDaemonHarness::start(Some("user-tui")).await;
    let cfg = AppConfig::default();

    let mut conn = try_connect_tui_at(&cfg, &harness.paths, Some("user-tui"))
        .await
        .expect("should attach to running daemon");
    assert!(conn.status.running);
    assert_eq!(conn.status.attached_clients, 1);

    let first_cmd = tokio::time::timeout(Duration::from_secs(1), harness.nudge_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(first_cmd, SyncCommand::NotifyUserActivity));

    let live_status = query_daemon_status_at(&harness.paths).await.unwrap();
    assert_eq!(live_status.attached_clients, 1);

    conn.sync_ctrl.request(SyncCommand::RefreshAll);
    let forwarded_cmd = tokio::time::timeout(Duration::from_secs(1), harness.nudge_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(forwarded_cmd, SyncCommand::RefreshAll));

    conn.sync_ctrl.set_focus(FocusTarget {
        notebook_key: Some("me|nb-1".to_string()),
        section_key: Some("me|sec-1".to_string()),
        page_key: Some("me|p-1".to_string()),
    });
    tokio::time::timeout(Duration::from_secs(1), harness.focus_rx.changed())
        .await
        .unwrap()
        .unwrap();
    let focus = harness.focus_rx.borrow().clone();
    assert_eq!(focus.section_key.as_deref(), Some("me|sec-1"));
    assert_eq!(focus.page_key.as_deref(), Some("me|p-1"));

    harness
        .engine_event_tx
        .send(CoreEvent::SyncStateChanged {
            busy: true,
            summary: "Syncing".to_string(),
        })
        .unwrap();
    harness
        .engine_event_tx
        .send(CoreEvent::OnenoteHierarchyUpdated {
            notebooks: vec![crate::models::OnenoteNotebook {
                notebook_key: "me|nb-1".to_string(),
                id: "nb-1".to_string(),
                scope: crate::models::OnenoteScope::Me,
                display_name: "Personal".to_string(),
                color: None,
                is_default: true,
                is_shared: false,
                user_role: None,
                created_at: None,
                last_modified_at: None,
                created_by: None,
                web_url: None,
            }],
            section_groups: Vec::new(),
            sections: Vec::new(),
        })
        .unwrap();

    let ev1 = tokio::time::timeout(Duration::from_secs(1), conn.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev1,
        CoreEvent::SyncStateChanged { busy: true, .. }
    ));

    let ev2 = tokio::time::timeout(Duration::from_secs(1), conn.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev2,
        CoreEvent::OnenoteHierarchyUpdated { ref notebooks, .. } if notebooks.len() == 1
    ));

    let updated_status = query_daemon_status_at(&harness.paths).await.unwrap();
    assert!(updated_status.sync_busy);
    assert_eq!(updated_status.sync_summary, "Syncing");
    assert!(updated_status.last_sync_at.is_some());

    conn.sync_ctrl.request(SyncCommand::Shutdown);
    drop(conn);

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut detached = false;
    while Instant::now() < deadline {
        let st = query_daemon_status_at(&harness.paths).await.unwrap();
        if st.running && st.attached_clients == 0 {
            detached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(detached, "daemon should remain running with 0 clients");
    assert!(
        harness.focus_rx.borrow().section_key.is_none(),
        "focus must be cleared when last TUI client detaches"
    );

    assert!(
        nudge_daemon_at(&harness.paths, Some(SyncCommand::RefreshHierarchy), None)
            .await
            .unwrap()
    );
    let nudged = tokio::time::timeout(Duration::from_secs(1), harness.nudge_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(nudged, SyncCommand::RefreshHierarchy));

    assert!(stop_daemon_at(&harness.paths).await.unwrap());
    harness.wait_exit().await.unwrap();
}

#[tokio::test]
async fn stale_daemon_json_is_auto_cleaned_by_probe_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let paths = daemon_paths_for(dir.path());

    let dead_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };

    let stale = DaemonRuntimeInfo {
        pid: 999_999,
        version: env!("CARGO_PKG_VERSION").to_string(),
        transport: "tcp".to_string(),
        endpoint: format!("127.0.0.1:{dead_port}"),
        secret: "a".repeat(64),
        scope: Some("stale-user".to_string()),
        started_at_unix: 1_700_000_000,
        started_at: "2023-11-14T22:13:20Z".to_string(),
        extra: serde_json::Value::Null,
    };
    write_secret_file_atomic(
        &paths.state_file,
        &serde_json::to_vec_pretty(&stale).unwrap(),
    )
    .unwrap();
    assert!(paths.state_file.exists());

    assert!(!is_daemon_alive_fast_at(&paths, Some("stale-user")));
    #[cfg(not(windows))]
    assert!(!paths.state_file.exists());

    #[cfg(windows)]
    {
        let stale_pipe = DaemonRuntimeInfo {
            transport: "pipe".to_string(),
            endpoint: r"\\.\pipe\onenote-cli-daemon-dead00000000".to_string(),
            ..stale.clone()
        };
        write_secret_file_atomic(
            &paths.state_file,
            &serde_json::to_vec_pretty(&stale_pipe).unwrap(),
        )
        .unwrap();
        assert!(!is_daemon_alive_fast_at(&paths, Some("stale-user")));
        assert!(!paths.state_file.exists());
    }

    write_secret_file_atomic(
        &paths.state_file,
        &serde_json::to_vec_pretty(&stale).unwrap(),
    )
    .unwrap();
    assert!(paths.state_file.exists());

    let status = query_daemon_status_at(&paths).await.unwrap();
    assert!(!status.running);
    assert!(!paths.state_file.exists());

    write_secret_file_atomic(&paths.state_file, b"{corrupt json").unwrap();
    assert!(!is_daemon_alive_fast_at(&paths, None));
    assert!(!paths.state_file.exists());
}

#[tokio::test]
async fn single_instance_guard_exits_cleanly_when_already_running() {
    let mut harness = TestDaemonHarness::start(Some("user-dup")).await;

    let (focus_tx, _focus_rx) = watch::channel(FocusTarget::default());
    let (nudge_tx, _nudge_rx) = mpsc::unbounded_channel();
    let (_ev_tx, ev_rx) = mpsc::unbounded_channel();
    let dup_ctrl = SyncController::from_channels(focus_tx, nudge_tx);

    let dup_res = run_daemon_with_engine(
        harness.paths.clone(),
        Some("user-dup".into()),
        Storage::open_in_memory().unwrap(),
        dup_ctrl,
        ev_rx,
        false,
    )
    .await;
    assert!(dup_res.is_ok());

    assert!(
        query_daemon_status_at(&harness.paths)
            .await
            .unwrap()
            .running
    );

    assert!(stop_daemon_at(&harness.paths).await.unwrap());
    harness.wait_exit().await.unwrap();
}

#[tokio::test]
async fn ipc_roundtrip_preserves_state_file_on_read_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let paths = daemon_paths_for(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();

    let stall_server = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(stream);
        }
    });

    let info = DaemonRuntimeInfo {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        transport: "tcp".to_string(),
        endpoint,
        secret: "b".repeat(64),
        scope: Some("slow-user".to_string()),
        started_at_unix: 1_700_000_000,
        started_at: "2023-11-14T22:13:20Z".to_string(),
        extra: serde_json::Value::Null,
    };
    write_secret_file_atomic(
        &paths.state_file,
        &serde_json::to_vec_pretty(&info).unwrap(),
    )
    .unwrap();

    let resp = ipc_roundtrip::<(), (), ()>(
        &paths,
        &ipc_transport_config(),
        DaemonRequest::Status,
        Duration::from_millis(80),
    )
    .await
    .unwrap();
    assert!(resp.is_none());
    assert!(
        paths.state_file.exists(),
        "read timeout must NOT delete live onenote-daemon.json"
    );

    stall_server.abort();
}

#[tokio::test]
async fn read_limited_line_rejects_oversized_frame() {
    let oversized = vec![b'x'; DEFAULT_MAX_IPC_FRAME_BYTES + 16];
    let mut reader = BufReader::new(std::io::Cursor::new(oversized));
    let err = read_limited_line(&mut reader).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let valid = b"{\"ok\":true}\n{\"ok\":false}\n";
    let mut valid_reader = BufReader::new(std::io::Cursor::new(valid));
    assert_eq!(
        read_limited_line(&mut valid_reader)
            .await
            .unwrap()
            .as_deref(),
        Some("{\"ok\":true}")
    );
    assert_eq!(
        read_limited_line(&mut valid_reader)
            .await
            .unwrap()
            .as_deref(),
        Some("{\"ok\":false}")
    );
    assert_eq!(read_limited_line(&mut valid_reader).await.unwrap(), None);
}

#[tokio::test]
async fn test_initial_bootstrap_403_records_last_error_in_daemon_status() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use serde_json::json;

    use crate::auth::StoredTokens;

    let app = Router::new()
        .route(
            "/v1.0/me/onenote/notebooks",
            get(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": {
                            "code": "AccessDenied",
                            "message": "Forbidden"
                        }
                    })),
                )
            }),
        )
        .route(
            "/v1.0/me/joinedTeams",
            get(|| async { Json(json!({ "value": [] })) }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let paths = daemon_paths_for(dir.path());
    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tokens = StoredTokens {
        access_token: "daemon-403-test-token".to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: Some("user-403".to_string()),
        user_display_name: Some("Forbidden User".to_string()),
        user_email: None,
        auth_mode: "access_token".to_string(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tokens);
    let graph = GraphClient::new(cfg.clone(), auth).unwrap();
    let storage = Storage::open_in_memory().unwrap();

    let daemon_paths = paths.clone();
    let daemon_cfg = cfg.clone();
    let daemon_handle = tokio::spawn(async move {
        run_daemon_inner(
            daemon_cfg,
            daemon_paths,
            graph,
            storage,
            Some("user-403".to_string()),
            true,
            false,
        )
        .await
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut recorded_err: Option<String> = None;
    while Instant::now() < deadline {
        if paths.state_file.exists() {
            if let Ok(status) = query_daemon_status_at(&paths).await {
                if status.running && status.last_error.is_some() {
                    recorded_err = status.last_error;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let err_text = recorded_err.expect("daemon status should record last_error on 403 bootstrap");
    assert!(
        err_text.contains("Insufficient Graph permissions (403)"),
        "expected 403 permission guidance in last_error, got: {err_text}"
    );

    let mut conn = try_connect_tui_at(&cfg, &paths, Some("user-403"))
        .await
        .expect("TUI should attach to running daemon");
    let replayed = tokio::time::timeout(Duration::from_secs(1), conn.events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        replayed,
        CoreEvent::SyncError(ref msg) if msg.contains("Insufficient Graph permissions (403)")
    ));
    drop(conn);

    assert!(stop_daemon_at(&paths).await.unwrap());
    let _ = daemon_handle.await;
    server_handle.abort();
}

#[test]
fn user_compatibility_requires_a_known_daemon_user_when_the_caller_has_one() {
    let policy = ScopeMatchPolicy::RequireDaemonScopeWhenExpected;
    assert!(policy.matches(Some("user-1"), Some("user-1")));
    assert!(policy.matches(Some(" user-1 "), Some("user-1")));
    assert!(!policy.matches(Some("user-1"), Some("user-2")));
    // A daemon in the anonymous bucket is not the caller's daemon.
    assert!(!policy.matches(Some("user-1"), None));
    assert!(!policy.matches(Some("user-1"), Some("  ")));
    // A caller that does not know its user accepts any daemon.
    assert!(policy.matches(None, Some("user-1")));
    assert!(policy.matches(None, None));
    assert!(policy.matches(Some(""), None));
}

#[tokio::test]
async fn daemon_selects_the_same_cache_as_the_cli_for_tokens_without_a_user_id() {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::get,
        Json, Router,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::auth::StoredTokens;
    use crate::config::{db_path, EnvVarGuard, TEST_ENV_LOCK};

    let _lock = TEST_ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_string_lossy().into_owned();
    let _env = EnvVarGuard::set(&[("ONENOTE_DATA_DIR", Some(&data_dir))]);

    let me_hits = Arc::new(AtomicUsize::new(0));
    let hits = me_hits.clone();
    let app = Router::new().route(
        "/v1.0/me",
        get(move |headers: HeaderMap| {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let known = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    == Some("Bearer tok-known");
                if known {
                    (StatusCode::OK, Json(json!({ "id": "user-from-me" })))
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        Json(
                            json!({ "error": { "code": "AccessDenied", "message": "Forbidden" } }),
                        ),
                    )
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tokens = |access_token: &str, user_id: Option<&str>| StoredTokens {
        access_token: access_token.to_string(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".to_string(),
        tenant_id: "tid".to_string(),
        user_id: user_id.map(str::to_string),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".to_string(),
    };

    let auth = AuthManager::from_tokens(cfg.clone(), tokens("tok-known", None));
    let (graph, daemon_user) = daemon_cache_identity(&cfg, auth.clone()).await.unwrap();
    assert_eq!(daemon_user.as_deref(), Some("user-from-me"));
    assert_eq!(graph.my_user_id(), Some("user-from-me"));
    assert_eq!(me_hits.load(Ordering::SeqCst), 1);

    let cli_graph = GraphClient::new(cfg.clone(), auth.clone()).unwrap();
    let (cli_user, _) = crate::graph::resolve_cache_user_id(
        &auth,
        &cli_graph,
        crate::graph::IdentityMode::LocalOnly,
    )
    .await
    .unwrap();
    assert_eq!(cli_user, daemon_user);
    assert_eq!(
        db_path(cli_user.as_deref()),
        db_path(daemon_user.as_deref())
    );
    assert_ne!(db_path(daemon_user.as_deref()), db_path(None));
    let (_, again) = daemon_cache_identity(&cfg, auth).await.unwrap();
    assert_eq!(again.as_deref(), Some("user-from-me"));
    assert_eq!(me_hits.load(Ordering::SeqCst), 1);

    let unknown = AuthManager::from_tokens(cfg.clone(), tokens("tok-unknown", None));
    let err = daemon_cache_identity(&cfg, unknown).await.err().unwrap();
    assert!(
        format!("{err:#}").contains("Cannot select a cache for the current token"),
        "unexpected error: {err:#}"
    );

    let before = me_hits.load(Ordering::SeqCst);
    let direct = AuthManager::from_tokens(cfg.clone(), tokens("tok-direct", Some("user-direct")));
    let (_, direct_user) = daemon_cache_identity(&cfg, direct).await.unwrap();
    assert_eq!(direct_user.as_deref(), Some("user-direct"));
    assert_eq!(me_hits.load(Ordering::SeqCst), before);

    server.abort();
}

#[test]
fn unix_socket_path_isolates_long_profiles_in_xdg_and_tmp_using_canonical_hash() {
    let ipc_cfg = ipc_transport_config();
    let short = Path::new("/tmp/short-cfg");
    assert_eq!(
        select_unix_socket_path_with_xdg(&ipc_cfg, short, Some("/run/user/1000")),
        short.join("onenote-daemon.sock")
    );

    let dir = tempfile::tempdir().unwrap();
    let deep = "a".repeat(85);
    let profile_a = dir.path().join(&deep).join("profile-a");
    let profile_b = dir.path().join(&deep).join("profile-b");

    let xdg_a = select_unix_socket_path_with_xdg(&ipc_cfg, &profile_a, Some("/run/user/1000"));
    let xdg_b = select_unix_socket_path_with_xdg(&ipc_cfg, &profile_b, Some("/run/user/1000"));
    assert_ne!(
        xdg_a, xdg_b,
        "distinct long-path profiles must not collide in XDG_RUNTIME_DIR"
    );
    let hash_a = dir_short_hash(&profile_a);
    let hash_b = dir_short_hash(&profile_b);
    assert_ne!(hash_a, hash_b);
    assert_eq!(
        xdg_a,
        PathBuf::from("/run/user/1000")
            .join("onenote-cli")
            .join(format!("daemon-{hash_a}.sock"))
    );
    assert_eq!(
        xdg_b,
        PathBuf::from("/run/user/1000")
            .join("onenote-cli")
            .join(format!("daemon-{hash_b}.sock"))
    );

    let tmp_a = select_unix_socket_path_with_xdg(&ipc_cfg, &profile_a, None);
    assert_eq!(
        tmp_a,
        PathBuf::from(format!("/tmp/onenote-cli-{hash_a}/onenote-daemon.sock"))
    );
    let huge_xdg = format!("/{}", "r".repeat(80));
    assert_eq!(
        select_unix_socket_path_with_xdg(&ipc_cfg, &profile_a, Some(&huge_xdg)),
        tmp_a
    );

    let via_env = select_unix_socket_path(&ipc_cfg, &profile_a);
    assert!(via_env.to_string_lossy().contains(&hash_a));
}
