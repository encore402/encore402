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
const MAX_UPSTREAM_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub enum ProxyError {
    InvalidUpstreamUrl(&'static str),
    HttpClientBuild(reqwest::Error),
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUpstreamUrl(reason) => {
                write!(f, "invalid UPSTREAM_FACILITATOR_URL: {reason}")
            }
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
    pub allow_demo_fault_header: bool,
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

        let allow_demo_fault_header = std::env::var("ENCORE_ALLOW_DEMO_FAULT_HEADER")
            .ok()
            .map(|v| parse_bool_flag(&v))
            .unwrap_or(false);

        Self {
            bind_addr,
            upstream_url,
            drop_settle_reply,
            allow_demo_fault_header,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProxyState {
    http: Client,
    upstream_url: String,
    drop_settle_reply: bool,
    allow_demo_fault_header: bool,
}

impl ProxyState {
    pub fn new(
        upstream_url: impl Into<String>,
        drop_settle_reply: bool,
    ) -> Result<Self, ProxyError> {
        Self::with_demo_fault_header(upstream_url, drop_settle_reply, false)
    }

    pub fn with_demo_fault_header(
        upstream_url: impl Into<String>,
        drop_settle_reply: bool,
        allow_demo_fault_header: bool,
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
            allow_demo_fault_header,
        })
    }

    pub fn upstream_url(&self) -> &str {
        &self.upstream_url
    }

    pub fn upstream_host_for_log(&self) -> String {
        reqwest::Url::parse(&self.upstream_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "<invalid>".to_string())
    }

    pub fn drop_settle_reply(&self) -> bool {
        self.drop_settle_reply
    }
}

pub fn validate_upstream_url(raw: &str) -> Result<String, ProxyError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| ProxyError::InvalidUpstreamUrl("must be a valid URL"))?;
    // Prevent userinfo SSRF bypass (e.g. http://localhost:80@evil.com) and query/fragment smuggling.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ProxyError::InvalidUpstreamUrl(
            "URL must not contain embedded userinfo credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ProxyError::InvalidUpstreamUrl(
            "base URL must not contain query or fragment components",
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(ProxyError::InvalidUpstreamUrl("URL must contain a host"));
    };
    let allowed = match parsed.scheme() {
        "https" => true,
        "http" => host == "localhost" || host == "127.0.0.1",
        _ => false,
    };
    if !allowed {
        return Err(ProxyError::InvalidUpstreamUrl(
            "must use https:// or localhost/127.0.0.1 http://",
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_bool_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleFaultMode {
    None,
    DropReply,
    SkipUpstream,
    RejectDisabledSkipUpstream,
}

fn resolve_settle_fault_mode(state: &ProxyState, headers: &HeaderMap) -> SettleFaultMode {
    let header_name = HeaderName::from_static(DROP_SETTLE_REPLY_HEADER);
    let header_val = headers
        .get(&header_name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase());

    if let Some(ref val) = header_val {
        if val == "skip-upstream" {
            if state.allow_demo_fault_header {
                return SettleFaultMode::SkipUpstream;
            }
            // Never silently settle a Demo Negative Control B order when demo faults are disabled.
            return SettleFaultMode::RejectDisabledSkipUpstream;
        }
        if state.allow_demo_fault_header && (parse_bool_flag(val) || val == "drop-reply") {
            return SettleFaultMode::DropReply;
        }
    }
    if state.drop_settle_reply {
        return SettleFaultMode::DropReply;
    }
    SettleFaultMode::None
}

#[cfg(test)]
fn should_drop_settle_reply(state: &ProxyState, headers: &HeaderMap) -> bool {
    resolve_settle_fault_mode(state, headers) == SettleFaultMode::DropReply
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
    let fault_mode = resolve_settle_fault_mode(&state, &headers);
    let url = format!("{}/settle", state.upstream_url);

    // Never log raw payment headers or signed payment payloads.
    match fault_mode {
        SettleFaultMode::RejectDisabledSkipUpstream => {
            warn!("rejected skip-upstream /settle because ENCORE_ALLOW_DEMO_FAULT_HEADER=false");
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "demo_fault_header_disabled",
                    "message": "skip-upstream requires ENCORE_ALLOW_DEMO_FAULT_HEADER=true; refusing to settle Negative Control B"
                })),
            )
                .into_response();
        }
        SettleFaultMode::SkipUpstream => {
            warn!("fault proxy skipped upstream POST /settle (Demo Negative Control B)");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "demo_settle_skipped_before_upstream",
                    "message": "Demo Negative Control B: skipped before upstream /settle so no transfer occurred"
                })),
            )
                .into_response();
        }
        SettleFaultMode::DropReply => {
            match state.http.post(url).json(&body).send().await {
                Ok(mut resp) => {
                    let upstream_status = resp.status().as_u16();
                    // Drain a bounded prefix so upstream finishes settlement, then discard body & txHash.
                    let _ = read_bounded_body(&mut resp).await;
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
        SettleFaultMode::None => {}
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

async fn read_bounded_body(resp: &mut reqwest::Response) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| "upstream read error")? {
        if out.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BODY_BYTES {
            return Err("upstream response exceeded 2 MiB limit");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn forward_upstream_response(mut resp: reqwest::Response) -> Response<Body> {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| HeaderValue::from_str(s).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));

    let bytes = match read_bounded_body(&mut resp).await {
        Ok(b) => b,
        Err(err) => {
            warn!(error = err, "failed reading bounded upstream response body");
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
        assert!(validate_upstream_url("http://localhost:80@evil.com").is_err());
        assert!(validate_upstream_url("https://user:pass@testnet.rail402.dev").is_err());
        assert!(validate_upstream_url("ftp://testnet.rail402.dev").is_err());
    }

    #[test]
    fn drop_settle_reply_respects_global_and_header() {
        let state_off = ProxyState::new("http://127.0.0.1:4099", false).unwrap();
        let state_header_ok =
            ProxyState::with_demo_fault_header("http://127.0.0.1:4099", false, true).unwrap();
        let state_on = ProxyState::new("http://127.0.0.1:4099", true).unwrap();

        let empty = HeaderMap::new();
        assert!(!should_drop_settle_reply(&state_off, &empty));
        assert!(should_drop_settle_reply(&state_on, &empty));

        let mut with_header = HeaderMap::new();
        with_header.insert(
            HeaderName::from_static(DROP_SETTLE_REPLY_HEADER),
            HeaderValue::from_static("true"),
        );
        // Header ignored unless explicitly enabled via ENCORE_ALLOW_DEMO_FAULT_HEADER.
        assert!(!should_drop_settle_reply(&state_off, &with_header));
        assert!(should_drop_settle_reply(&state_header_ok, &with_header));

        let mut with_drop_reply = HeaderMap::new();
        with_drop_reply.insert(
            HeaderName::from_static(DROP_SETTLE_REPLY_HEADER),
            HeaderValue::from_static("drop-reply"),
        );
        assert!(!should_drop_settle_reply(&state_off, &with_drop_reply));
        assert!(should_drop_settle_reply(&state_header_ok, &with_drop_reply));
    }

    #[test]
    fn skip_upstream_honored_only_when_demo_fault_header_allowed() {
        let state_off = ProxyState::new("http://127.0.0.1:4099", false).unwrap();
        let state_global_on_header_off = ProxyState::new("http://127.0.0.1:4099", true).unwrap();
        let state_header_ok =
            ProxyState::with_demo_fault_header("http://127.0.0.1:4099", false, true).unwrap();
        let state_both_on =
            ProxyState::with_demo_fault_header("http://127.0.0.1:4099", true, true).unwrap();

        for raw in ["skip-upstream", "SKIP-UPSTREAM", "  Skip-Upstream  "] {
            let mut headers = HeaderMap::new();
            headers.insert(
                HeaderName::from_static(DROP_SETTLE_REPLY_HEADER),
                HeaderValue::from_str(raw).unwrap(),
            );
            assert_eq!(
                resolve_settle_fault_mode(&state_off, &headers),
                SettleFaultMode::RejectDisabledSkipUpstream
            );
            assert_eq!(
                resolve_settle_fault_mode(&state_global_on_header_off, &headers),
                SettleFaultMode::RejectDisabledSkipUpstream
            );
            assert_eq!(
                resolve_settle_fault_mode(&state_header_ok, &headers),
                SettleFaultMode::SkipUpstream
            );
            assert_eq!(
                resolve_settle_fault_mode(&state_both_on, &headers),
                SettleFaultMode::SkipUpstream
            );
        }
    }

    #[tokio::test]
    async fn settle_skip_upstream_returns_503_without_calling_upstream() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&upstream_hits);
        let upstream_app = Router::new().route(
            "/settle",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, Json(json!({ "success": true })))
                }
            }),
        );
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_app).await;
        });

        let upstream_url = format!("http://{upstream_addr}");

        // 1. Proxy with allow_demo_fault_header = true must short-circuit with 503 and 0 upstream hits.
        let proxy_allowed =
            build_router(ProxyState::with_demo_fault_header(&upstream_url, false, true).unwrap());
        let listener_allowed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_allowed = listener_allowed.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener_allowed, proxy_allowed).await;
        });

        let client = Client::new();
        let resp = client
            .post(format!("http://{addr_allowed}/settle"))
            .header(DROP_SETTLE_REPLY_HEADER, "Skip-Upstream")
            .json(&json!({"test": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body.get("error").and_then(Value::as_str),
            Some("demo_settle_skipped_before_upstream")
        );
        assert_eq!(
            body.get("message").and_then(Value::as_str),
            Some(
                "Demo Negative Control B: skipped before upstream /settle so no transfer occurred"
            )
        );
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);

        // 2. Proxy with allow_demo_fault_header = false must REJECT skip-upstream with 403 and 0 upstream hits
        // so Negative Control B can never be accidentally settled on-chain.
        let proxy_disallowed =
            build_router(ProxyState::with_demo_fault_header(&upstream_url, false, false).unwrap());
        let listener_disallowed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_disallowed = listener_disallowed.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener_disallowed, proxy_disallowed).await;
        });

        let resp2 = client
            .post(format!("http://{addr_disallowed}/settle"))
            .header(DROP_SETTLE_REPLY_HEADER, "skip-upstream")
            .json(&json!({"test": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp2.status(), StatusCode::FORBIDDEN);
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);
    }
}
