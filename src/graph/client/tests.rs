use super::transport::should_retry_status;
use super::*;
use crate::auth::AuthManager;
use crate::config::AppConfig;
use reqwest::Method;
use std::time::Duration;

#[test]
fn test_resolve_url_relative_and_absolute() {
    let cfg = AppConfig {
        graph_base_url: "https://graph.microsoft.com/v1.0/".to_string(),
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        crate::auth::StoredTokens {
            access_token: "t".into(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            client_id: "c".into(),
            tenant_id: "t".into(),
            user_id: None,
            user_display_name: None,
            user_email: None,
            auth_mode: "access_token".into(),
        },
    );
    let client = GraphClient::new(cfg, auth).unwrap();
    assert_eq!(
        client.resolve_url("/me"),
        "https://graph.microsoft.com/v1.0/me"
    );
    assert_eq!(
        client.resolve_url("me/messages"),
        "https://graph.microsoft.com/v1.0/me/messages"
    );
    assert_eq!(
        client.resolve_url("https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"),
        "https://graph.microsoft.com/v1.0/me/messages?$skiptoken=abc"
    );
    assert_eq!(
        client.resolve_url("http://127.0.0.1:8080/next"),
        "http://127.0.0.1:8080/next"
    );
}

#[test]
fn test_retry_after_header_parsing() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert_eq!(parse_retry_after_secs(&headers, 0), 1);
    assert_eq!(parse_retry_after_secs(&headers, 1), 2);
    assert_eq!(parse_retry_after_secs(&headers, 2), 4);

    headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 7);
}

#[tokio::test]
async fn test_graph_resilience_401_429_and_batch_chunking() {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tempfile::tempdir;

    let copy_calls = Arc::new(AtomicUsize::new(0));
    let copy_hits = copy_calls.clone();
    let throttle_calls = Arc::new(AtomicUsize::new(0));
    let throttle_clone = throttle_calls.clone();
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let batch_clone = batch_calls.clone();

    let app = Router::new()
        .route(
            "/tid/oauth2/v2.0/token",
            post(|| async {
                Json(serde_json::json!({
                    "access_token": "fresh-token",
                    "refresh_token": "rt-2",
                    "expires_in": 3600
                }))
            }),
        )
        .route(
            "/v1.0/me",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer fresh-token" {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "id": "u-1",
                            "displayName": "Alice",
                            "mail": "alice@example.com",
                            "jobTitle": "Staff Engineer",
                            "department": "Core"
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({
                            "error": { "code": "InvalidAuthenticationToken", "message": "expired" }
                        })),
                    )
                }
            }),
        )
        .route(
            "/v1.0/me/onenote/pages/p/copyToSection",
            post(move |headers: HeaderMap| {
                let call = copy_hits.fetch_add(1, Ordering::SeqCst);
                async move {
                    if call == 0 {
                        assert_eq!(headers["authorization"], "Bearer stale-token");
                        StatusCode::UNAUTHORIZED
                    } else {
                        assert_eq!(headers["authorization"], "Bearer fresh-token");
                        StatusCode::ACCEPTED
                    }
                }
            }),
        )
        .route(
            "/v1.0/throttled",
            get(move || {
                let calls = throttle_clone.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("Retry-After", "1")],
                            Json(serde_json::json!({ "error": { "code": "TooManyRequests" } })),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "ok": true })),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1.0/$batch",
            post(move |Json(body): Json<serde_json::Value>| {
                let calls = batch_clone.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let reqs = body["requests"].as_array().unwrap();
                    assert!(reqs.len() <= 20);
                    let responses: Vec<serde_json::Value> = reqs
                        .iter()
                        .map(|r| {
                            serde_json::json!({
                                "id": r["id"],
                                "status": 200,
                                "body": { "echo": r["url"] }
                            })
                        })
                        .collect();
                    Json(serde_json::json!({ "responses": responses }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = tempdir().unwrap();
    let cfg = AppConfig {
        auth_base_url: format!("http://{addr}"),
        graph_base_url: format!("http://{addr}/v1.0"),
        tenant_id: "tid".into(),
        ..AppConfig::default()
    };

    let tok = crate::auth::StoredTokens {
        access_token: "stale-token".into(),
        refresh_token: Some("rt-1".into()),
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "pkce".into(),
    };
    let copy_auth = AuthManager::from_tokens(cfg.clone(), tok.clone())
        .with_token_path(dir.path().join("copy-creds.json"));
    let copy_client = GraphClient::new(cfg.clone(), copy_auth).unwrap();
    copy_client
        .start_operation(
            "/me/onenote/pages/p/copyToSection",
            serde_json::json!({"id":"target"}),
        )
        .await
        .unwrap();
    assert_eq!(copy_calls.load(Ordering::SeqCst), 2);
    let auth =
        AuthManager::from_tokens(cfg.clone(), tok).with_token_path(dir.path().join("creds.json"));
    let client = GraphClient::new(cfg, auth).unwrap();

    let me = client.get_me().await.unwrap();
    assert_eq!(me.id, "u-1");
    assert_eq!(me.display_name, "Alice");
    assert_eq!(me.email.as_deref(), Some("alice@example.com"));
    assert_eq!(me.job_title.as_deref(), Some("Staff Engineer"));
    assert_eq!(me.department.as_deref(), Some("Core"));

    let val: serde_json::Value = client.get_json("/throttled").await.unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(throttle_calls.load(Ordering::SeqCst), 2);

    let sub_reqs: Vec<BatchSubRequest> = (0..25)
        .map(|i| BatchSubRequest {
            id: i.to_string(),
            method: "GET".into(),
            url: format!("/items/{i}"),
            body: None,
            headers: None,
        })
        .collect();
    let batch_resps = client.batch(&sub_reqs).await.unwrap();
    assert_eq!(batch_resps.len(), 25);
    assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn test_retry_after_cap_at_30_secs() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, "3600".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 30);

    headers.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
    assert_eq!(parse_retry_after_secs(&headers, 0), 1);
}

#[tokio::test]
async fn test_502_504_retries_and_single_flight_resolve_my_user_id() {
    use axum::{http::StatusCode, routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let gateway_calls = Arc::new(AtomicUsize::new(0));
    let gw_clone = gateway_calls.clone();
    let me_calls = Arc::new(AtomicUsize::new(0));
    let me_clone = me_calls.clone();

    let app = Router::new()
        .route(
            "/v1.0/gateway-flaky",
            get(move || {
                let calls = gw_clone.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    match n {
                        0 => (
                            StatusCode::BAD_GATEWAY,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "error": { "code": "BadGateway" } })),
                        ),
                        1 => (
                            StatusCode::GATEWAY_TIMEOUT,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "error": { "code": "GatewayTimeout" } })),
                        ),
                        _ => (
                            StatusCode::OK,
                            [("Retry-After", "0")],
                            Json(serde_json::json!({ "ok": true })),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1.0/me",
            get(move || {
                let calls = me_clone.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Json(serde_json::json!({
                        "id": "single-flight-u1",
                        "displayName": "Single Flight",
                        "mail": "sf@example.com"
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: None,
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tok);
    let client = GraphClient::new(cfg, auth).unwrap();

    let gw_res: serde_json::Value = client.get_json("/gateway-flaky").await.unwrap();
    assert_eq!(gw_res["ok"], true);
    assert_eq!(gateway_calls.load(Ordering::SeqCst), 3);

    let (r1, r2, r3, r4) = tokio::join!(
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
        client.resolve_my_user_id(),
    );
    assert_eq!(r1.as_deref(), Some("single-flight-u1"));
    assert_eq!(r2.as_deref(), Some("single-flight-u1"));
    assert_eq!(r3.as_deref(), Some("single-flight-u1"));
    assert_eq!(r4.as_deref(), Some("single-flight-u1"));
    assert_eq!(me_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_get_bytes_with_limit_rejects_oversized_response() {
    use axum::{routing::get, Router};

    let app = Router::new().route("/v1.0/big", get(|| async { vec![b'x'; 2048] }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: 9_999_999_999,
        client_id: "c".into(),
        tenant_id: "t".into(),
        user_id: Some("u1".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let auth = AuthManager::from_tokens(cfg.clone(), tok);
    let client = GraphClient::new(cfg, auth).unwrap();

    let err = client
        .get_bytes_with_limit("/big", true, 1024)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds in-memory limit"));
}

#[test]
fn retry_decision_depends_on_status_and_method() {
    for method in [Method::GET, Method::HEAD, Method::PUT, Method::DELETE] {
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::BAD_GATEWAY,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(should_retry_status(&method, status), "{method} {status}");
        }
    }
    for method in [Method::POST, Method::PATCH] {
        assert!(should_retry_status(&method, StatusCode::TOO_MANY_REQUESTS));
        assert!(!should_retry_status(
            &method,
            StatusCode::SERVICE_UNAVAILABLE
        ));
        assert!(
            !should_retry_status(&method, StatusCode::BAD_GATEWAY),
            "{method}"
        );
        assert!(
            !should_retry_status(&method, StatusCode::GATEWAY_TIMEOUT),
            "{method}"
        );
    }
    assert!(!should_retry_status(
        &Method::GET,
        StatusCode::INTERNAL_SERVER_ERROR
    ));
    assert!(!should_retry_status(&Method::GET, StatusCode::NOT_FOUND));
}

#[tokio::test]
async fn gateway_errors_are_not_replayed_for_post_and_patch() {
    use axum::{
        http::StatusCode as HttpStatus,
        routing::{delete, get, patch, post},
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    type MockResponse = (
        HttpStatus,
        [(&'static str, &'static str); 1],
        Json<serde_json::Value>,
    );
    type MockFuture = std::pin::Pin<Box<dyn std::future::Future<Output = MockResponse> + Send>>;

    // Each route fails its first request with the given status, then succeeds.
    fn counted(
        hits: &Arc<AtomicUsize>,
        first: HttpStatus,
        then: HttpStatus,
    ) -> impl Fn() -> MockFuture + Clone + Send + 'static {
        let hits = hits.clone();
        move || {
            let hits = hits.clone();
            Box::pin(async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                let status = if n == 0 { first } else { then };
                (
                    status,
                    [("Retry-After", "0")],
                    Json(
                        serde_json::json!({ "ok": true, "error": { "code": "Mock", "message": "mock" } }),
                    ),
                )
            })
        }
    }

    let post_503 = Arc::new(AtomicUsize::new(0));
    let patch_503 = Arc::new(AtomicUsize::new(0));
    let get_503 = Arc::new(AtomicUsize::new(0));
    let post_504 = Arc::new(AtomicUsize::new(0));
    let post_429 = Arc::new(AtomicUsize::new(0));
    let patch_502 = Arc::new(AtomicUsize::new(0));
    let get_502 = Arc::new(AtomicUsize::new(0));
    let delete_504 = Arc::new(AtomicUsize::new(0));
    let delete_404 = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1.0/unavailable",
            post(counted(
                &post_503,
                HttpStatus::SERVICE_UNAVAILABLE,
                HttpStatus::OK,
            ))
            .patch(counted(
                &patch_503,
                HttpStatus::SERVICE_UNAVAILABLE,
                HttpStatus::OK,
            ))
            .get(counted(
                &get_503,
                HttpStatus::SERVICE_UNAVAILABLE,
                HttpStatus::OK,
            )),
        )
        .route(
            "/v1.0/post-504",
            post(counted(
                &post_504,
                HttpStatus::GATEWAY_TIMEOUT,
                HttpStatus::OK,
            )),
        )
        .route(
            "/v1.0/post-429",
            post(counted(
                &post_429,
                HttpStatus::TOO_MANY_REQUESTS,
                HttpStatus::OK,
            )),
        )
        .route(
            "/v1.0/patch-502",
            patch(counted(&patch_502, HttpStatus::BAD_GATEWAY, HttpStatus::OK)),
        )
        .route(
            "/v1.0/get-502",
            get(counted(&get_502, HttpStatus::BAD_GATEWAY, HttpStatus::OK)),
        )
        .route(
            "/v1.0/delete-504",
            delete(counted(
                &delete_504,
                HttpStatus::GATEWAY_TIMEOUT,
                HttpStatus::NOT_FOUND,
            )),
        )
        .route(
            "/v1.0/delete-404",
            delete(counted(
                &delete_404,
                HttpStatus::NOT_FOUND,
                HttpStatus::NOT_FOUND,
            )),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "retry-test-token".into(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u-1".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let client = GraphClient::new(cfg.clone(), AuthManager::from_tokens(cfg, tok)).unwrap();
    let body = serde_json::json!({ "title": "x" });

    let (post_gw, post_throttled, patch_gw, get_gw, delete_gw, delete_plain) = tokio::join!(
        client.post_json::<_, serde_json::Value>("/post-504", &body),
        client.post_json::<_, serde_json::Value>("/post-429", &body),
        client.patch_json("/patch-502", &body),
        client.get_json::<serde_json::Value>("/get-502"),
        client.delete_req("/delete-504"),
        client.delete_req("/delete-404"),
    );

    let post_err = client
        .post_json::<_, serde_json::Value>("/unavailable", &body)
        .await
        .unwrap_err();
    let patch_err = client.patch_json("/unavailable", &body).await.unwrap_err();
    for err in [post_err, patch_err] {
        assert!(format!("{err:#}").contains("The request may have been applied"));
    }
    assert_eq!(post_503.load(Ordering::SeqCst), 1);
    assert_eq!(patch_503.load(Ordering::SeqCst), 1);
    assert_eq!(
        client
            .get_json::<serde_json::Value>("/unavailable")
            .await
            .unwrap()["ok"],
        true
    );
    assert_eq!(get_503.load(Ordering::SeqCst), 2);

    // POST + 504: one request, an error, and the hint that it may have been applied.
    let err = post_gw.unwrap_err();
    assert_eq!(post_504.load(Ordering::SeqCst), 1);
    assert!(
        format!("{err:#}").contains("The request may have been applied; check before retrying."),
        "unexpected error: {err:#}"
    );
    // PATCH + 502: the same.
    let err = patch_gw.unwrap_err();
    assert_eq!(patch_502.load(Ordering::SeqCst), 1);
    assert!(format!("{err:#}").contains("The request may have been applied"));

    // POST + 429 was rejected before processing: retried and succeeds.
    assert_eq!(post_throttled.unwrap()["ok"], true);
    assert_eq!(post_429.load(Ordering::SeqCst), 2);
    // GET + 502: retried as before.
    assert_eq!(get_gw.unwrap()["ok"], true);
    assert_eq!(get_502.load(Ordering::SeqCst), 2);

    // DELETE replayed after 504 that finds the resource gone has succeeded...
    delete_gw.unwrap();
    assert_eq!(delete_504.load(Ordering::SeqCst), 2);
    // ...while a plain 404 on the first attempt is still an error without the hint.
    let err = delete_plain.unwrap_err();
    assert_eq!(delete_404.load(Ordering::SeqCst), 1);
    assert!(!format!("{err:#}").contains("may have been applied"));

    server.abort();
}

#[tokio::test]
async fn foreign_next_link_is_refused_before_sending_credentials() {
    use axum::{routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    // A host on a different port that must never see the bearer token.
    let foreign_hits = Arc::new(AtomicUsize::new(0));
    let foreign_counter = foreign_hits.clone();
    let foreign = Router::new().fallback(move || {
        let counter = foreign_counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Json(serde_json::json!({ "value": [] }))
        }
    });
    let foreign_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let foreign_addr = foreign_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(foreign_listener, foreign).await;
    });

    let next_link = format!("http://{foreign_addr}/v1.0/me/onenote/notebooks?page=2");
    let graph = Router::new().route(
        "/v1.0/me/onenote/notebooks",
        get(move || {
            let next_link = next_link.clone();
            async move {
                Json(serde_json::json!({
                    "value": [{ "id": "nb-1", "displayName": "One" }],
                    "@odata.nextLink": next_link,
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, graph).await;
    });

    let cfg = AppConfig {
        graph_base_url: format!("http://{addr}/v1.0"),
        ..AppConfig::default()
    };
    let tok = crate::auth::StoredTokens {
        access_token: "secret-token".into(),
        refresh_token: None,
        expires_at: chrono::Utc::now().timestamp() + 3600,
        client_id: "cid".into(),
        tenant_id: "tid".into(),
        user_id: Some("u-1".into()),
        user_display_name: None,
        user_email: None,
        auth_mode: "access_token".into(),
    };
    let client = GraphClient::new(cfg.clone(), AuthManager::from_tokens(cfg, tok)).unwrap();

    let err = client
        .list_onenote_notebooks(&crate::models::OnenoteScope::Me)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("Refusing to send Graph credentials"),
        "unexpected error: {err:#}"
    );
    assert_eq!(foreign_hits.load(Ordering::SeqCst), 0);
}
