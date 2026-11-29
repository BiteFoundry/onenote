//! One-click GitHub Release self-updater (`onenote update`) with SHA-256 verification
//! and safe Windows NTFS running-executable replacement.
//!
//! Core release lookup, verification, extraction, and atomic replacement logic lives in
//! [`bitefoundry_runtime::updater`]; this module supplies OneNote's [`UpdaterConfig`] and
//! corporate-CA-aware [`reqwest::Client`].

use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
pub use bitefoundry_runtime::updater::cleanup_stale_old_binary;
use bitefoundry_runtime::updater::UpdaterConfig;

use crate::models::UpdateCheckResult;

fn updater_config() -> UpdaterConfig {
    UpdaterConfig::new(
        "onenote",
        "onenote-cli",
        env!("CARGO_PKG_VERSION"),
        "BiteFoundry/onenote",
        [
            "ONENOTE_GITHUB_TOKEN",
            "TEAMS_GITHUB_TOKEN",
            "GH_TOKEN",
            "GITHUB_TOKEN",
        ],
    )
}

fn build_http_client() -> Result<reqwest::Client> {
    crate::http::client_builder()?
        .timeout(Duration::from_secs(60))
        .build()
        .context("Failed to create HTTP client")
}

fn attach_tls_hint(err: anyhow::Error) -> anyhow::Error {
    if let Some(hint) = crate::http::tls_hint_for(&err) {
        let msg = format!("{err}\nhint: {hint}");
        err.context(msg)
    } else {
        err
    }
}

/// Checks GitHub Releases (`repo` = `"BiteFoundry/onenote"`) for a newer version and optionally
/// replaces the current binary.
pub async fn check_or_apply_update(
    repo: &str,
    check_only: bool,
    force: bool,
) -> Result<UpdateCheckResult> {
    let cfg = updater_config();
    let client = build_http_client()?;
    bitefoundry_runtime::updater::check_or_apply_update_with_client(
        &cfg, &client, repo, check_only, force,
    )
    .await
    .map_err(attach_tls_hint)
}

/// Testable entry point allowing an overridden GitHub API base URL (e.g. mock `axum` server in E2E tests).
pub async fn check_or_apply_update_with_api_base(
    api_base_url: &str,
    repo: &str,
    check_only: bool,
    force: bool,
) -> Result<UpdateCheckResult> {
    let cfg = updater_config();
    let client = build_http_client()?;
    bitefoundry_runtime::updater::check_or_apply_update_with_api_base(
        &cfg,
        Some(&client),
        api_base_url,
        repo,
        check_only,
        force,
    )
    .await
    .map_err(attach_tls_hint)
}

/// Testable entry point operating against a specific executable path and GitHub API base URL.
pub async fn check_or_apply_update_at(
    api_base_url: &str,
    repo: &str,
    check_only: bool,
    force: bool,
    binary_path: &Path,
    token: Option<String>,
) -> Result<UpdateCheckResult> {
    let cfg = updater_config();
    let client = build_http_client()?;
    bitefoundry_runtime::updater::check_or_apply_update_at(
        &cfg,
        Some(&client),
        api_base_url,
        repo,
        check_only,
        force,
        binary_path,
        token,
    )
    .await
    .map_err(attach_tls_hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{header, HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
        Json, Router,
    };
    use bitefoundry_runtime::updater::{append_ext_suffix, select_platform_asset_for, GitHubAsset};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    #[test]
    fn test_platform_asset_selection_for_onenote() {
        let cfg = updater_config();
        let assets = vec![
            GitHubAsset {
                name: "onenote-0.2.0-x86_64-pc-windows-msvc.zip".into(),
                size: 100,
                url: String::new(),
                browser_download_url: String::new(),
            },
            GitHubAsset {
                name: "onenote.exe".into(),
                size: 200,
                url: String::new(),
                browser_download_url: String::new(),
            },
            GitHubAsset {
                name: "onenote-0.2.0-aarch64-apple-darwin.tar.gz".into(),
                size: 300,
                url: String::new(),
                browser_download_url: String::new(),
            },
            GitHubAsset {
                name: "onenote-0.2.0-x86_64-unknown-linux-gnu.tar.gz".into(),
                size: 400,
                url: String::new(),
                browser_download_url: String::new(),
            },
        ];
        assert_eq!(
            select_platform_asset_for(&cfg, &assets, "0.2.0", "windows", "x86_64")
                .unwrap()
                .name,
            "onenote.exe"
        );
        assert_eq!(
            select_platform_asset_for(&cfg, &assets, "0.2.0", "macos", "aarch64")
                .unwrap()
                .name,
            "onenote-0.2.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            select_platform_asset_for(&cfg, &assets, "0.2.0", "linux", "x86_64")
                .unwrap()
                .name,
            "onenote-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
        );
    }

    #[derive(Clone)]
    struct MockReleaseState {
        base_url: String,
        tag_name: String,
        asset_name: String,
        asset_bytes: Arc<Vec<u8>>,
        sums_text: String,
        required_token: Option<String>,
    }

    async fn mock_latest_release(
        State(state): State<MockReleaseState>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        if let Some(expected_tok) = &state.required_token {
            let expected_hdr = format!("Bearer {expected_tok}");
            let got = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());
            if got != Some(expected_hdr.as_str()) {
                return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
            }
        }
        let body = serde_json::json!({
            "tag_name": state.tag_name,
            "html_url": format!("{}/BiteFoundry/onenote/releases/tag/{}", state.base_url, state.tag_name),
            "assets": [
                {
                    "name": state.asset_name,
                    "size": state.asset_bytes.len() as u64,
                    "url": format!("{}/assets/binary", state.base_url),
                    "browser_download_url": format!("{}/download/{}", state.base_url, state.asset_name)
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": state.sums_text.len() as u64,
                    "url": format!("{}/assets/sums", state.base_url),
                    "browser_download_url": format!("{}/download/SHA256SUMS.txt", state.base_url)
                }
            ]
        });
        Json(body).into_response()
    }

    async fn mock_binary_api(
        State(state): State<MockReleaseState>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        if headers.get(header::ACCEPT).and_then(|v| v.to_str().ok())
            != Some("application/octet-stream")
        {
            return (StatusCode::BAD_REQUEST, "missing octet-stream accept").into_response();
        }
        (StatusCode::OK, (*state.asset_bytes).clone()).into_response()
    }

    async fn mock_sums_api(State(state): State<MockReleaseState>) -> impl IntoResponse {
        (StatusCode::OK, state.sums_text.clone()).into_response()
    }

    async fn mock_binary_browser(State(state): State<MockReleaseState>) -> impl IntoResponse {
        (StatusCode::OK, (*state.asset_bytes).clone()).into_response()
    }

    #[tokio::test]
    async fn test_mock_github_release_check_and_atomic_old_replacement() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let new_binary = b"NEW-ONENOTE-BINARY-V9.9.9".to_vec();
        let asset_name = if cfg!(windows) {
            "onenote.exe"
        } else {
            "onenote"
        }
        .to_string();
        let digest = crate::hex_encode(Sha256::digest(&new_binary));
        let sums_text = format!("{digest}  {asset_name}\n");

        let state = MockReleaseState {
            base_url: base_url.clone(),
            tag_name: "v9.9.9".to_string(),
            asset_name: asset_name.clone(),
            asset_bytes: Arc::new(new_binary.clone()),
            sums_text,
            required_token: Some("secret-gh-token".to_string()),
        };

        let app = Router::new()
            .route(
                "/repos/BiteFoundry/onenote/releases/latest",
                get(mock_latest_release),
            )
            .route("/assets/binary", get(mock_binary_api))
            .route("/assets/sums", get(mock_sums_api))
            .route("/download/SHA256SUMS.txt", get(mock_sums_api))
            .route(&format!("/download/{asset_name}"), get(mock_binary_browser))
            .with_state(state);

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = tempfile::tempdir().unwrap();
        let fake_exe = tmp.path().join(&asset_name);
        std::fs::write(&fake_exe, b"OLD-ONENOTE-BINARY-V0.1.0").unwrap();

        let check_res = check_or_apply_update_at(
            &base_url,
            "BiteFoundry/onenote",
            true,
            false,
            &fake_exe,
            Some("secret-gh-token".to_string()),
        )
        .await
        .unwrap();
        assert!(check_res.update_available);
        assert!(!check_res.updated);
        assert_eq!(check_res.latest_version, "9.9.9");
        assert_eq!(
            std::fs::read(&fake_exe).unwrap(),
            b"OLD-ONENOTE-BINARY-V0.1.0"
        );

        let apply_res = check_or_apply_update_at(
            &base_url,
            "BiteFoundry/onenote",
            false,
            false,
            &fake_exe,
            Some("secret-gh-token".to_string()),
        )
        .await
        .unwrap();
        assert!(apply_res.updated);
        assert_eq!(apply_res.asset_name.as_deref(), Some(asset_name.as_str()));
        assert_eq!(std::fs::read(&fake_exe).unwrap(), new_binary);
        let old_exe = append_ext_suffix(&fake_exe, ".old");
        if cfg!(unix) {
            assert!(!old_exe.exists());
        } else {
            assert_eq!(
                std::fs::read(&old_exe).unwrap(),
                b"OLD-ONENOTE-BINARY-V0.1.0"
            );
        }
        assert!(!append_ext_suffix(&fake_exe, ".new").exists());

        server.abort();
    }

    #[tokio::test]
    async fn test_mock_github_release_checksum_mismatch_aborts_before_replace() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let asset_name = if cfg!(windows) {
            "onenote.exe"
        } else {
            "onenote"
        }
        .to_string();
        let state = MockReleaseState {
            base_url: base_url.clone(),
            tag_name: "v9.9.9".to_string(),
            asset_name: asset_name.clone(),
            asset_bytes: Arc::new(b"CORRUPTED-BYTES".to_vec()),
            sums_text: format!(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  {asset_name}\n"
            ),
            required_token: None,
        };

        let app = Router::new()
            .route(
                "/repos/BiteFoundry/onenote/releases/latest",
                get(mock_latest_release),
            )
            .route("/assets/binary", get(mock_binary_api))
            .route("/assets/sums", get(mock_sums_api))
            .route("/download/SHA256SUMS.txt", get(mock_sums_api))
            .route(&format!("/download/{asset_name}"), get(mock_binary_browser))
            .with_state(state);

        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = tempfile::tempdir().unwrap();
        let fake_exe = tmp.path().join(&asset_name);
        std::fs::write(&fake_exe, b"ORIGINAL-SAFE-BINARY").unwrap();

        let err = check_or_apply_update_at(
            &base_url,
            "BiteFoundry/onenote",
            false,
            false,
            &fake_exe,
            None,
        )
        .await
        .unwrap_err();
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("SHA-256"),
            "unexpected error: {err_chain}"
        );
        assert_eq!(std::fs::read(&fake_exe).unwrap(), b"ORIGINAL-SAFE-BINARY");
        assert!(!append_ext_suffix(&fake_exe, ".old").exists());

        server.abort();
    }
}
