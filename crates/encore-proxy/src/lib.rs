use std::fmt;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CONTENT_TYPE, HeaderName};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use reqwest::Client;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use tracing::{info, warn};

pub const DEFAULT_PROXY_BIND_ADDR: &str = "0.0.0.0:4021";
pub const DEFAULT_UPSTREAM_FACILITATOR_URL: &str = "https://testnet.rail402.dev";
pub const DROP_SETTLE_REPLY_HEADER: &str = "x-encore-drop-settle-reply";

#[derive(Debug)]
pub enum ProxyError {
    InvalidUpstreamUrl(String),
    HttpClientBuild(reqwest::Error),
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUpstreamUrl(url) => write!(
                f,
                "invalid UPSTREAM_FACILITATOR_URL '{url}': must start with https://, http://localhost, or http://127.0.0.1"
            ),
            Self::HttpClientBuild(err) => write!(f, "failed to build HTTP client: {err}"),
        }
    }
}

impl std::error::Error for ProxyError {}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub bind_addr: String,
    pub upstream_url: String,
    pub drop_settle_reply: bool,
}

impl ProxyConfig {
    pub fn from_env() -> Self {
        let bind_addr = std::env::var("PROXY_BIND_ADDR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PROXY_BIND_ADDR.to_string());

        let upstream_url = std::env::var("UPSTREAM_FACILITATOR_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_UPSTREAM_FACILITATOR_URL.to_string());

        let drop_settle_reply = std::env::var("ENCORE_DROP_SETTLE_REPLY")
            .ok()
            .map(|v| parse_bool_flag(&v))
            .unwrap_or(false);

        Self {
            bind_addr,
            upstream_url,
            drop_settle_reply,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProxyState {
    http: Client,
    upstream_url: String,
    drop_settle_reply: bool,
}

impl ProxyState {
    pub fn new(
        upstream_url: impl Into<String>,
        drop_settle_reply: bool,
    ) -> Result<Self, ProxyError> {
        let normalized = validate_upstream_url(&upstream_url.into())?;

        // Never follow redirects so signed payment payloads cannot be leaked to third-party origins.
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(ProxyError::HttpClientBuild)?;

        Ok(Self {
            http,
            upstream_url: normalized,
            drop_settle_reply,
        })
    }

    pub fn upstream_url(&self) -> &str {
        &self.upstream_url
    }

    pub fn drop_settle_reply(&self) -> bool {
        self.drop_settle_reply
    }
}

pub fn validate_upstream_url(raw: &str) -> Result<String, ProxyError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let valid_https = trimmed.starts_with("https://") && trimmed.len() > "https://".len();
    let valid_localhost = has_valid_host_prefix(trimmed, "http://localhost");
    let valid_loopback = has_valid_host_prefix(trimmed, "http://127.0.0.1");

    if !(valid_https || valid_localhost || valid_loopback) {
        return Err(ProxyError::InvalidUpstreamUrl(raw.to_string()));
    }
    Ok(trimmed.to_string())
}

fn has_valid_host_prefix(url: &str, prefix: &str) -> bool {
    match url.strip_prefix(prefix) {
        Some("") => true,
        Some(rest) => rest.starts_with(':') || rest.starts_with('/'),
        None => false,
    }
}

fn parse_bool_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes"
    )
}

fn should_drop_settle_reply(state: &ProxyState, headers: &HeaderMap) -> bool {
    if state.drop_settle_reply {
        return true;
    }
    let header_name = HeaderName::from_static(DROP_SETTLE_REPLY_HEADER);
    headers
        .get(&header_name)
        .and_then(|val| val.to_str().ok())
        .map(parse_bool_flag)
        .unwrap_or(false)
}

pub fn build_router(state: ProxyState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/supported", get(proxy_supported))
        .route("/verify", post(proxy_verify))
        .route("/settle", post(proxy_settle))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "service": "encore-proxy",
            "status": "ok"
        })),
    )
}

async fn proxy_supported(State(state): State<ProxyState>) -> Response<Body> {
    let url = format!("{}/supported", state.upstream_url);
    match state.http.get(url).send().await {
        Ok(resp) => forward_upstream_response(resp).await,
        Err(err) => {
            warn!(error = %err, "upstream GET /supported failed");
            upstream_error_response("Failed to reach upstream facilitator /supported")
        }
    }
}

async fn proxy_verify(State(state): State<ProxyState>, Json(body): Json<Value>) -> Response<Body> {
    let url = format!("{}/verify", state.upstream_url);
    // Never log raw payment headers or signed payment payloads.
    match state.http.post(url).json(&body).send().await {
        Ok(resp) => {
            info!(status = resp.status().as_u16(), "proxied POST /verify");
            forward_upstream_response(resp).await
        }
        Err(err) => {
            warn!(error = %err, "upstream POST /verify failed");
            upstream_error_response("Failed to reach upstream facilitator /verify")
        }
    }
}

async fn proxy_settle(
    State(state): State<ProxyState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response<Body> {
    let drop_reply = should_drop_settle_reply(&state, &headers);
    let url = format!("{}/settle", state.upstream_url);

    // Never log raw payment headers or signed payment payloads.
    if drop_reply {
        match state.http.post(url).json(&body).send().await {
            Ok(resp) => {
                let upstream_status = resp.status().as_u16();
                // Ensure upstream finishes sending the settlement response, then discard body & txHash
                // without inspecting, logging, or forwarding them.
                let _discarded = resp.bytes().await;
                warn!(
                    upstream_status,
                    "fault proxy dropped /settle response after upstream transmission; txHash withheld"
                );
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "fault proxy upstream POST /settle transport error while drop mode enabled"
                );
            }
        }

        return (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({
                "error": "settlement_reply_dropped_by_fault_proxy",
                "message": "Simulated network drop after settlement transmission; txHash withheld."
            })),
        )
            .into_response();
    }

    match state.http.post(url).json(&body).send().await {
        Ok(resp) => {
            info!(status = resp.status().as_u16(), "proxied POST /settle");
            forward_upstream_response(resp).await
        }
        Err(err) => {
            warn!(error = %err, "upstream POST /settle failed");
            upstream_error_response("Failed to reach upstream facilitator /settle")
        }
    }
}

async fn forward_upstream_response(resp: reqwest::Response) -> Response<Body> {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| HeaderValue::from_str(s).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            warn!(error = %err, "failed reading upstream response body");
            return upstream_error_response("Failed to read upstream facilitator response");
        }
    };

    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, content_type);
    response
}

fn upstream_error_response(message: &str) -> Response<Body> {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": "upstream_facilitator_error",
            "message": message
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowed_upstream_urls() {
        assert_eq!(
            validate_upstream_url("https://testnet.rail402.dev/").unwrap(),
            "https://testnet.rail402.dev"
        );
        assert_eq!(
            validate_upstream_url("http://127.0.0.1:4099/").unwrap(),
            "http://127.0.0.1:4099"
        );
        assert_eq!(
            validate_upstream_url("http://localhost:4099").unwrap(),
            "http://localhost:4099"
        );
        assert!(validate_upstream_url("http://evil.example.com").is_err());
        assert!(validate_upstream_url("http://localhost.evil.com").is_err());
        assert!(validate_upstream_url("ftp://testnet.rail402.dev").is_err());
    }

    #[test]
    fn drop_settle_reply_respects_global_and_header() {
        let state_off = ProxyState::new("http://127.0.0.1:4099", false).unwrap();
        let state_on = ProxyState::new("http://127.0.0.1:4099", true).unwrap();

        let empty = HeaderMap::new();
        assert!(!should_drop_settle_reply(&state_off, &empty));
        assert!(should_drop_settle_reply(&state_on, &empty));

        let mut with_header = HeaderMap::new();
        with_header.insert(
            HeaderName::from_static(DROP_SETTLE_REPLY_HEADER),
            HeaderValue::from_static("true"),
        );
        assert!(should_drop_settle_reply(&state_off, &with_header));
    }
}
