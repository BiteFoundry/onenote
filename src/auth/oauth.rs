//! OAuth 2.0 login flows (PKCE browser loopback, Device Code, Client Credentials) and HTTP callback server.

use std::{collections::HashMap, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;

use super::external::env_client_secret;
use super::jwt::{parse_jwt_claims, stored_tokens_from_jwt, strip_bearer_prefix};
use super::token_store::is_truthy_env;
use super::{
    AuthManager, DeviceCodeResponse, LoginOptions, OAuthErrorResponse, StoredTokens, TokenResponse,
    DEFAULT_SCOPES, LOGIN_CALLBACK_TIMEOUT_SECS,
};

impl AuthManager {
    pub async fn login(&self, opts: &LoginOptions) -> Result<StoredTokens> {
        let client_id = opts
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.client_id)
            .to_string();
        let tenant_id = opts
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.tenant_id)
            .to_string();

        // 1. Direct Access Token
        if let Some(raw_token) = opts
            .access_token
            .as_deref()
            .map(strip_bearer_prefix)
            .filter(|s| !s.is_empty())
        {
            let mut stored = stored_tokens_from_jwt(
                raw_token,
                None,
                None,
                &client_id,
                &tenant_id,
                "access_token",
            );
            if opts
                .client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.client_id = client_id;
            }
            if opts
                .tenant_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.tenant_id = tenant_id;
            }
            return self.store_tokens(stored).await;
        }

        // 2. Client Credentials (explicit option takes precedence over device_code; env var applies if not device_code)
        if let Some(secret) = opts
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let stored = self
                .login_client_credentials(&client_id, &tenant_id, secret)
                .await?;
            return self.store_tokens(stored).await;
        }

        if !opts.device_code {
            if let Some(secret) = env_client_secret() {
                let stored = self
                    .login_client_credentials(&client_id, &tenant_id, &secret)
                    .await?;
                return self.store_tokens(stored).await;
            }
        }

        // 3. Device Code Flow
        if opts.device_code {
            let stored = self.login_device_code(&client_id, &tenant_id).await?;
            return self.store_tokens(stored).await;
        }

        // 4. Interactive Browser Flow (Authorization Code + PKCE)
        let stored = self
            .login_pkce_loopback(&client_id, &tenant_id, opts.port)
            .await?;
        self.store_tokens(stored).await
    }

    pub(super) async fn login_client_credentials(
        &self,
        client_id: &str,
        tenant_id: &str,
        client_secret: &str,
    ) -> Result<StoredTokens> {
        let token_url = self.token_endpoint(tenant_id);
        let params = [
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "client_credentials"),
            ("scope", "https://graph.microsoft.com/.default"),
        ];
        let resp = self.post_token_form(&token_url, &params).await?;
        let expires_in = resp.expires_in.unwrap_or(3600).max(60);
        Ok(StoredTokens {
            access_token: resp.access_token,
            refresh_token: resp.refresh_token,
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: client_id.to_string(),
            tenant_id: tenant_id.to_string(),
            user_id: None,
            user_display_name: None,
            user_email: None,
            auth_mode: "client_credentials".to_string(),
        })
    }

    pub(super) async fn login_device_code(
        &self,
        client_id: &str,
        tenant_id: &str,
    ) -> Result<StoredTokens> {
        let device_url = self.devicecode_endpoint(tenant_id);
        let token_url = self.token_endpoint(tenant_id);
        let scope = self.effective_scopes_for_tenant(tenant_id);

        let res = self
            .http
            .post(&device_url)
            .form(&[("client_id", client_id), ("scope", scope.as_str())])
            .send()
            .await
            .map_err(|e| crate::http::transport_error(e, "Failed to send Device Code request"))?;

        let mut status = res.status();
        let mut body_text = res.text().await.unwrap_or_default();
        if !status.is_success() && self.config.scopes.is_empty() {
            let fallback_scope = DEFAULT_SCOPES.join(" ");
            let body_lower = body_text.to_ascii_lowercase();
            if scope != fallback_scope
                && (body_lower.contains("aadsts65001")
                    || body_lower.contains("aadsts70011")
                    || body_lower.contains("invalid_scope"))
            {
                let retry_res = self
                    .http
                    .post(&device_url)
                    .form(&[("client_id", client_id), ("scope", fallback_scope.as_str())])
                    .send()
                    .await
                    .map_err(|e| {
                        crate::http::transport_error(
                            e,
                            "Failed to send fallback Device Code request",
                        )
                    })?;
                status = retry_res.status();
                body_text = retry_res.text().await.unwrap_or_default();
            }
        }
        if !status.is_success() {
            bail!(
                "Failed to start Device Code flow ({}): {}",
                status,
                body_text
            );
        }
        let dc: DeviceCodeResponse =
            serde_json::from_str(&body_text).context("Failed to parse Device Code response")?;

        eprintln!("\n[Microsoft OneNote Login - Device Code]");
        eprintln!("Open the following URL in your browser and enter the code:");
        eprintln!("  URL : {}", dc.verification_uri);
        eprintln!("  Code: {}", dc.user_code);
        if let Some(msg) = dc.message.as_deref().filter(|s| !s.trim().is_empty()) {
            eprintln!("  {}", msg.trim());
        }
        eprintln!();

        if should_open_browser() {
            let _ = open::that(&dc.verification_uri);
        }

        let mut interval_secs = dc.interval.unwrap_or(5).max(1);
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(dc.expires_in.max(30) as u64);

        loop {
            if tokio::time::Instant::now() >= deadline {
                bail!("Device Code authentication timed out. Please try again.");
            }
            tokio::time::sleep(Duration::from_secs(interval_secs)).await;

            let poll_res = self
                .http
                .post(&token_url)
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", client_id),
                    ("device_code", dc.device_code.as_str()),
                ])
                .send()
                .await
                .map_err(|e| crate::http::transport_error(e, "Failed to poll Device Code token"))?;

            let poll_status = poll_res.status();
            let poll_text = poll_res.text().await.unwrap_or_default();
            if poll_status.is_success() {
                let tok: TokenResponse =
                    serde_json::from_str(&poll_text).context("Failed to parse token response")?;
                let expires_in = tok.expires_in.unwrap_or(3600).max(60);
                let claims = parse_jwt_claims(&tok.access_token).unwrap_or_default();
                return Ok(StoredTokens {
                    access_token: tok.access_token,
                    refresh_token: tok.refresh_token,
                    expires_at: chrono::Utc::now().timestamp() + expires_in,
                    client_id: client_id.to_string(),
                    tenant_id: tenant_id.to_string(),
                    user_id: claims.user_id,
                    user_display_name: claims.user_display_name,
                    user_email: claims.user_email,
                    auth_mode: "device_code".to_string(),
                });
            }

            let err_body: OAuthErrorResponse =
                serde_json::from_str(&poll_text).unwrap_or(OAuthErrorResponse {
                    error: format!("http_{}", poll_status.as_u16()),
                    error_description: Some(poll_text.clone()),
                });

            match err_body.error.as_str() {
                "authorization_pending" => continue,
                "slow_down" => {
                    interval_secs += 5;
                    continue;
                }
                "expired_token" => {
                    bail!("Device Code has expired. Please try again.");
                }
                "authorization_declined" | "access_denied" => {
                    bail!("Authentication was declined by the user.");
                }
                other => {
                    let desc = err_body.error_description.unwrap_or_default();
                    bail!("Device Code authentication error ({other}): {desc}");
                }
            }
        }
    }

    pub(super) async fn login_pkce_loopback(
        &self,
        client_id: &str,
        tenant_id: &str,
        preferred_port: Option<u16>,
    ) -> Result<StoredTokens> {
        let code_verifier = generate_random_b64(32);
        let code_challenge = compute_pkce_s256(&code_verifier);
        let expected_state = generate_random_b64(16);

        let bind_port = preferred_port.unwrap_or(0);
        let listener = TcpListener::bind(("127.0.0.1", bind_port))
            .await
            .with_context(|| {
                format!("Failed to bind local callback port (127.0.0.1:{bind_port})")
            })?;
        let actual_port = listener.local_addr()?.port();
        let redirect_uri = format!("http://localhost:{actual_port}");
        let scope = self.effective_scopes_for_tenant(tenant_id);

        let mut auth_url = Url::parse(&self.authorize_endpoint(tenant_id))
            .context("Failed to build authorize URL")?;
        auth_url
            .query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_mode", "query")
            .append_pair("scope", &scope)
            .append_pair("state", &expected_state)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");

        eprintln!("\n[Microsoft OneNote Login - Browser Auth (PKCE)]");
        eprintln!("If the browser does not open automatically, copy and open the URL below:");
        eprintln!("{}\n", auth_url.as_str());

        if should_open_browser() {
            let _ = open::that(auth_url.as_str());
        }

        let code = tokio::time::timeout(
            Duration::from_secs(LOGIN_CALLBACK_TIMEOUT_SECS),
            accept_pkce_callback(&listener, &expected_state),
        )
        .await
        .map_err(|_| anyhow!("Timed out waiting for browser login callback (5 minutes)."))??;

        let token_url = self.token_endpoint(tenant_id);
        let params = [
            ("client_id", client_id),
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", code_verifier.as_str()),
            ("scope", scope.as_str()),
        ];
        let tok = self.post_token_form(&token_url, &params).await?;
        let expires_in = tok.expires_in.unwrap_or(3600).max(60);
        let claims = parse_jwt_claims(&tok.access_token).unwrap_or_default();

        Ok(StoredTokens {
            access_token: tok.access_token,
            refresh_token: tok.refresh_token,
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            client_id: client_id.to_string(),
            tenant_id: tenant_id.to_string(),
            user_id: claims.user_id,
            user_display_name: claims.user_display_name,
            user_email: claims.user_email,
            auth_mode: "pkce".to_string(),
        })
    }

    pub(super) fn authorize_endpoint(&self, tenant_id: &str) -> String {
        format!(
            "{}/{}/oauth2/v2.0/authorize",
            self.config.auth_base_url.trim_end_matches('/'),
            tenant_id
        )
    }

    pub(super) fn token_endpoint(&self, tenant_id: &str) -> String {
        format!(
            "{}/{}/oauth2/v2.0/token",
            self.config.auth_base_url.trim_end_matches('/'),
            tenant_id
        )
    }

    pub(super) fn devicecode_endpoint(&self, tenant_id: &str) -> String {
        format!(
            "{}/{}/oauth2/v2.0/devicecode",
            self.config.auth_base_url.trim_end_matches('/'),
            tenant_id
        )
    }

    pub(super) async fn post_token_form(
        &self,
        url: &str,
        params: &[(&str, &str)],
    ) -> Result<TokenResponse> {
        let mut req = self.http.post(url).form(params);
        if let Ok(origin) = std::env::var("ONENOTE_TOKEN_ORIGIN") {
            let trimmed = origin.trim();
            if !trimmed.is_empty() {
                req = req.header("Origin", trimmed);
            }
        }
        let res = req
            .send()
            .await
            .map_err(|e| crate::http::transport_error(e, "Failed to send OAuth token request"))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<OAuthErrorResponse>(&text) {
                let desc = err.error_description.unwrap_or_default();
                bail!("OAuth token error ({} - {}): {}", status, err.error, desc);
            }
            bail!("OAuth token error ({}): {}", status, text);
        }
        serde_json::from_str::<TokenResponse>(&text).context("Failed to parse OAuth token JSON")
    }
}

pub(super) const LOGIN_SUCCESS_HTML: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>OneNote CLI Login</title></head>
<body style="font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;display:flex;justify-content:center;align-items:center;height:100vh;margin:0;background:#f5f5f7;color:#1d1d1f">
  <div style="background:#fff;padding:2.5rem 3rem;border-radius:12px;box-shadow:0 4px 20px rgba(0,0,0,.08);text-align:center">
    <h1 style="margin:0 0 .5rem;color:#0078d4">Microsoft OneNote CLI Login Complete</h1>
    <p style="margin:0;color:#555">Authentication succeeded. You can close this window and return to the terminal.</p>
  </div>
</body>
</html>"#;

/// Computes RFC 7636 PKCE `S256` challenge: `BASE64URL-ENCODE(SHA256(ASCII(code_verifier)))`.
pub fn compute_pkce_s256(code_verifier: &str) -> String {
    let digest = Sha256::digest(code_verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub(super) fn generate_random_b64(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub(super) fn build_auth_http_client() -> Result<reqwest::Client> {
    crate::http::client_builder()?
        .timeout(Duration::from_secs(30))
        .build()
        .context("Failed to initialize HTTP client")
}

/// For constructors that cannot fail. An unusable `ONENOTE_EXTRA_CA_PEM` is reported on stderr
/// here, and `GraphClient::new` (which builds from the same cached settings) returns it as an
/// error, so it is never silently ignored. The fallback keeps the user agent, the timeout and the
/// bundled/OS roots.
pub(super) fn build_auth_http_client_or_warn() -> reqwest::Client {
    build_auth_http_client().unwrap_or_else(|err| {
        eprintln!("Warning: {err:#}");
        reqwest::Client::builder()
            .user_agent(crate::http::USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default()
    })
}

pub(super) fn should_open_browser_with_env(
    is_unix_non_macos: bool,
    no_browser: Option<&str>,
    display: Option<&str>,
    wayland_display: Option<&str>,
    wsl_distro_name: Option<&str>,
) -> bool {
    if is_truthy_env(no_browser) {
        return false;
    }
    if !is_unix_non_macos {
        return true;
    }
    let has_non_empty = |v: Option<&str>| v.map(|s| !s.trim().is_empty()).unwrap_or(false);
    has_non_empty(display) || has_non_empty(wayland_display) || has_non_empty(wsl_distro_name)
}

pub(super) fn should_open_browser() -> bool {
    let no_browser = std::env::var("ONENOTE_NO_BROWSER")
        .ok()
        .or_else(|| std::env::var("TEAMS_NO_BROWSER").ok());
    should_open_browser_with_env(
        cfg!(all(unix, not(target_os = "macos"))),
        no_browser.as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("WSL_DISTRO_NAME").ok().as_deref(),
    )
}

pub(super) async fn accept_pkce_callback(
    listener: &TcpListener,
    expected_state: &str,
) -> Result<String> {
    loop {
        let (mut socket, _) = listener
            .accept()
            .await
            .context("Failed to accept callback connection")?;

        let mut buf = Vec::with_capacity(4096);
        let read_res = tokio::time::timeout(Duration::from_secs(5), async {
            let mut chunk = [0u8; 2048];
            loop {
                let n = socket.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 16384 {
                    break;
                }
            }
            Ok::<(), std::io::Error>(())
        })
        .await;
        if !matches!(read_res, Ok(Ok(()))) {
            let _ = write_http_response(
                &mut socket,
                "408 Request Timeout",
                "<h1>Request Timeout</h1>",
            )
            .await;
            continue;
        }

        let req_text = String::from_utf8_lossy(&buf);
        let first_line = req_text.lines().next().unwrap_or("");
        let target = first_line.split_whitespace().nth(1).unwrap_or("/");

        let parsed = match Url::parse(&format!("http://localhost{target}")) {
            Ok(u) => u,
            Err(_) => {
                let _ =
                    write_http_response(&mut socket, "400 Bad Request", "<h1>Invalid request</h1>")
                        .await;
                continue;
            }
        };

        if !matches!(parsed.path(), "/" | "/callback") {
            let _ = write_http_response(&mut socket, "404 Not Found", "<h1>Not Found</h1>").await;
            continue;
        }

        let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

        if let Some(err) = params.get("error") {
            let desc = params.get("error_description").cloned().unwrap_or_default();
            let html = format!(
                "<!doctype html><html><body style=\"font-family:sans-serif;padding:2rem\"><h2>Login Failed</h2><p>{}: {}</p></body></html>",
                html_escape(err),
                html_escape(&desc)
            );
            let _ = write_http_response(&mut socket, "400 Bad Request", &html).await;
            bail!("Browser OAuth authentication failed ({err}): {desc}");
        }

        let state = params.get("state").map(String::as_str).unwrap_or("");
        if state != expected_state {
            let _ = write_http_response(
                &mut socket,
                "400 Bad Request",
                "<!doctype html><html><body style=\"font-family:sans-serif;padding:2rem\"><h2>State mismatch</h2><p>Security verification (state) did not match.</p></body></html>",
            )
            .await;
            continue;
        }

        let code = match params.get("code").filter(|s| !s.is_empty()) {
            Some(c) => c.clone(),
            None => {
                let _ = write_http_response(
                    &mut socket,
                    "400 Bad Request",
                    "<!doctype html><html><body style=\"font-family:sans-serif;padding:2rem\"><h2>Missing code</h2><p>Authorization code is missing.</p></body></html>",
                )
                .await;
                continue;
            }
        };

        let _ = write_http_response(&mut socket, "200 OK", LOGIN_SUCCESS_HTML).await;
        return Ok(code);
    }
}

pub(super) async fn write_http_response(
    socket: &mut tokio::net::TcpStream,
    status: &str,
    body_html: &str,
) -> Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_html}",
        body_html.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    socket.flush().await?;
    let _ = socket.shutdown().await;
    Ok(())
}

pub(super) fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
