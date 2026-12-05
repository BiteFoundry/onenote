use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rand::Rng;
use reqwest::{Method, StatusCode};

use super::{
    ActiveRequest, AutomaticRequestBudgetExhausted, GraphApiError, GraphClient,
    MAX_RETRY_AFTER_SECS, MAX_THROTTLE_RETRIES,
};

#[derive(Clone)]
pub(super) enum RequestBody {
    Empty,
    Json(serde_json::Value),
    Bytes {
        data: Arc<[u8]>,
        content_type: Option<String>,
    },
}

impl GraphClient {
    pub(super) async fn execute_with_retry(
        &self,
        method: Method,
        url: &str,
        body: RequestBody,
        extra_headers: &[(&str, String)],
        use_bearer: bool,
        timeout: Duration,
    ) -> Result<(reqwest::Response, ActiveRequest<'_>)> {
        self.execute(method, url, body, extra_headers, use_bearer, timeout, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute(
        &self,
        method: Method,
        url: &str,
        body: RequestBody,
        extra_headers: &[(&str, String)],
        use_bearer: bool,
        timeout: Duration,
        follow_redirects: bool,
    ) -> Result<(reqwest::Response, ActiveRequest<'_>)> {
        if use_bearer && !crate::graph::media::should_send_bearer(&self.config.graph_base_url, url)
        {
            let parsed = url::Url::parse(url).ok();
            let host = parsed.as_ref().map_or(url, |u| {
                &u[url::Position::BeforeHost..url::Position::AfterPort]
            });
            anyhow::bail!("Refusing to send Graph credentials to an unexpected host: {host}");
        }
        let http = if follow_redirects {
            &self.http
        } else {
            self.operation_http()?
        };
        let retry = follow_redirects || method == Method::GET;
        let mut unauthorized_retried = false;
        let mut throttle_attempt = 0usize;
        let mut gateway_replayed = false;
        let mut transport_retried = false;

        loop {
            let mut token_used = None;
            let mut req = http.request(method.clone(), url).timeout(timeout);

            if use_bearer {
                let token = self.auth.valid_access_token().await?;
                req = req.bearer_auth(&token);
                token_used = Some(token);
            }

            for (name, val) in extra_headers {
                req = req.header(*name, val.as_str());
            }

            match &body {
                RequestBody::Empty => {}
                RequestBody::Json(val) => {
                    req = req.json(val);
                }
                RequestBody::Bytes { data, content_type } => {
                    if let Some(ct) = content_type {
                        req = req.header(reqwest::header::CONTENT_TYPE, ct.as_str());
                    }
                    req = req.body(data.to_vec());
                }
            }

            let permit = self
                .request_semaphore
                .acquire()
                .await
                .context("Graph request semaphore closed")?;
            if let Some(allowance) = &self.request_allowance {
                let now = Instant::now().max(allowance.minimum_time);
                if !allowance.budget.charge(now, allowance.limit) {
                    return Err(AutomaticRequestBudgetExhausted.into());
                }
            }
            self.http_requests_total.fetch_add(1, Ordering::Relaxed);
            let active = self.in_flight_requests.fetch_add(1, Ordering::AcqRel) + 1;
            self.max_in_flight_requests
                .fetch_max(active, Ordering::AcqRel);
            let request = ActiveRequest {
                _permit: permit,
                graph: self,
            };
            let resp = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    drop(request);
                    if method == Method::GET
                        && !transport_retried
                        && (err.is_connect() || err.is_timeout())
                    {
                        transport_retried = true;
                        let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                        tokio::time::sleep(Duration::from_millis(100 + jitter_ms)).await;
                        continue;
                    }
                    return Err(crate::http::transport_error(
                        err,
                        format!("Graph HTTP request failed ({method} {url})"),
                    ));
                }
            };
            let status = resp.status();

            if status == StatusCode::UNAUTHORIZED && use_bearer && !unauthorized_retried {
                unauthorized_retried = true;
                if let Some(failed_tok) = token_used.as_deref() {
                    if self.auth.is_refreshable().await {
                        drop(resp);
                        drop(request);
                        self.auth
                            .refresh_for_failed_token(failed_tok)
                            .await
                            .map_err(|err| GraphApiError {
                                status,
                                method: method.to_string(),
                                url: url.to_string(),
                                detail: format!("401 Unauthorized. Token refresh failed: {err:#}"),
                            })?;
                        continue;
                    } else if self.auth.refresh_for_failed_token(failed_tok).await.is_ok() {
                        continue;
                    }
                }
            }

            if retry
                && should_retry_status(&method, status)
                && throttle_attempt < MAX_THROTTLE_RETRIES
            {
                gateway_replayed |= is_gateway_error(status);
                let delay_secs = parse_retry_after_secs(resp.headers(), throttle_attempt);
                throttle_attempt += 1;
                drop(resp);
                drop(request);
                let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                tokio::time::sleep(
                    Duration::from_secs(delay_secs) + Duration::from_millis(jitter_ms),
                )
                .await;
                continue;
            }

            // A DELETE replayed after a gateway error that finds the resource gone
            // means the first attempt was applied: that is what the caller asked for.
            if method == Method::DELETE
                && gateway_replayed
                && matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
            {
                return Ok((resp, request));
            }

            if !status.is_success() {
                let err_body = resp.text().await.unwrap_or_default();
                let mut detail = format_graph_error(status, &err_body);
                if is_gateway_error(status) && !is_replay_safe(&method) {
                    detail.push_str(" The request may have been applied; check before retrying.");
                }
                return Err(anyhow::Error::new(GraphApiError {
                    status,
                    method: method.to_string(),
                    url: url.to_string(),
                    detail,
                }));
            }

            return Ok((resp, request));
        }
    }
}

pub(super) fn is_gateway_error(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT
    )
}

/// Methods that can be sent again without applying a change twice.
/// `POST` creates and OneNote `PATCH` appends, so neither is.
pub(super) fn is_replay_safe(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE
    )
}

/// Whether a throttling or gateway status is retried for `method`.
/// 429 and 503 are returned before the request is processed, so every method
/// retries. After 502 or 504 the request may already have been applied, so only
/// replay-safe methods retry.
pub(super) fn should_retry_status(method: &Method, status: StatusCode) -> bool {
    match status {
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => true,
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT => is_replay_safe(method),
        _ => false,
    }
}

pub(crate) fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap, attempt: usize) -> u64 {
    if let Some(raw) = headers.get(reqwest::header::RETRY_AFTER) {
        if let Ok(s) = raw.to_str() {
            if let Ok(secs) = s.trim().parse::<u64>() {
                return secs.clamp(1, MAX_RETRY_AFTER_SECS);
            }
        }
    }
    match attempt {
        0 => 1,
        1 => 2,
        _ => 4,
    }
}

pub(super) fn format_graph_error(status: StatusCode, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(err) = val.get("error") {
            let code = err.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let msg = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
            if !code.is_empty() || !msg.is_empty() {
                return format!("{status} [{code}] {msg}");
            }
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        status.to_string()
    } else {
        format!("{status} {trimmed}")
    }
}
