use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, RETRY_AFTER, SET_COOKIE,
};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, Response, StatusCode, Uri};
use axum::response::IntoResponse;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::{DateTime, Utc};
use encore_db::{
    DbError, LockReceiptResult, NewPaymentReservation, NewPendingReceipt, ReceiptRecord,
    ReserveReservationResult, TenantApiKeyRecord, TenantRecord, is_demo_wallet_provider,
    max_active_api_keys_for_provider,
};
use encore_receipt::{
    OwnershipChallenge, ReceiptStatus, canonical_challenge_message, compute_job_result_bytes,
    compute_request_fingerprint, compute_request_fingerprint_v2, compute_sha256_hex,
    fingerprint_matches, job_compute_units, normalize_content_type, verify_challenge_signature,
};
use encore_stellar::xdr_auth::VerifiedTransferAuth;
use encore_stellar::{
    ExecutionMode, IdempotencyExtension, PaymentPayload, PaymentRequirements,
    PaymentRequirementsExtensions, PaymentRequirementsExtra, ResourceInfo, STELLAR_TESTNET_NETWORK,
    STELLAR_TESTNET_USDC_SAC, SettleRequest, SettleResponse, StellarError, StellarRpcClient,
    decode_transaction_envelope, extract_exact_transfer, verify_usdc_payment_funding,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{error, info, warn};

use crate::SellerState;
use crate::tenant_auth::{
    SESSION_TTL_SECONDS, SessionClaims, build_logout_cookie, build_session_cookie,
    canonical_siws_message, extract_api_key_header, extract_session_cookie,
    generate_ephemeral_guest_wallet, generate_tenant_api_key, hash_api_key, sign_session_token,
    validate_stellar_g_address, verify_session_token, verify_siws_signature,
};

const PAYMENT_SIGNATURE_HEADER: &str = "payment-signature";
const PAYMENT_REQUIRED_HEADER: &str = "payment-required";
const PAYMENT_RESPONSE_HEADER: &str = "payment-response";
const PAYMENT_ID_HEADER: &str = "x-payment-id";
const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
const ENCORE_PAYMENT_ID_HEADER: &str = "x-encore-payment-id";
const ENCORE_DIGEST_HEADER: &str = "x-encore-digest";
const ENCORE_REPLAY_HEADER: &str = "x-encore-replay";
const ENCORE_EXECUTION_MODE_HEADER: &str = "x-encore-execution-mode";
const ENCORE_IDEMPOTENCY_MODE_HEADER: &str = "x-encore-idempotency-mode";
const ENCORE_PROFILE_HEADER: &str = "x-encore-profile";
const DROP_SETTLE_REPLY_HEADER: &str = "x-encore-drop-settle-reply";

const RECOVERY_CHALLENGE_TTL_SECONDS: i64 = 120;
const TENANT_AUTH_CHALLENGE_TTL_SECONDS: i64 = 180;
const UNKNOWN_DO_NOT_REPAY_MESSAGE: &str = "Settlement status unknown — do not pay again";
const MAX_DEMO_PROXY_BODY_BYTES: usize = 2 * 1024 * 1024;
const DEMO_STATUS_TIMEOUT: Duration = Duration::from_secs(10);
const DEMO_RUN_TIMEOUT: Duration = Duration::from_secs(90);
const DEMO_RECOVER_TIMEOUT: Duration = Duration::from_secs(30);

const DEMO_INDEX_HTML: &str = include_str!("../../../apps/demo/index.html");
const DEMO_DASHBOARD_HTML: &str = include_str!("../../../apps/demo/dashboard.html");
const DEMO_DOCS_HTML: &str = include_str!("../../../apps/demo/docs.html");
const DEMO_PITCH_HTML: &str = include_str!("../../../apps/demo/pitch.html");
const DEMO_STYLES_CSS: &str = include_str!("../../../apps/demo/styles.css");
const DEMO_APP_JS: &str = include_str!("../../../apps/demo/app.js");
const DEMO_LANDING_MOTION_JS: &str = include_str!("../../../apps/demo/landing-motion.js");
const DEMO_ICON_SVG: &str = include_str!("../../../apps/demo/encore402-icon.svg");
const DEMO_SDK_MJS: &str = include_str!("../../../sdk/js/encore402.mjs");

#[derive(Debug, Clone, Copy)]
struct PaidEndpointSpec {
    path: &'static str,
    description: &'static str,
    execution_mode: ExecutionMode,
    compute_units: u64,
    body_limit_bytes: u64,
}

#[derive(Debug, Clone)]
struct PaidComputeInput {
    rpc: StellarRpcClient,
    payment_id: String,
    request_fingerprint: String,
    request_body: Vec<u8>,
}

#[derive(Debug, Clone)]
struct PaidRequestContext {
    headers: HeaderMap,
    body: Bytes,
    request_fingerprint: String,
    legacy_request_fingerprint: Option<String>,
    effective_compute_units: u64,
    spec: PaidEndpointSpec,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaymentRequiredResponse {
    x402_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    resource: ResourceInfo,
    accepts: Vec<PaymentRequirements>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PublicReceiptResponse {
    payment_id: String,
    status: String,
    payer: String,
    recipient: String,
    network: String,
    asset_contract: String,
    amount_stroops: i64,
    auth_nonce: i64,
    signature_expiration_ledger: i64,
    start_ledger: i64,
    execution_mode: String,
    compute_units: i32,
    payload_ready: bool,
    payload_sha256: String,
    settled_tx_hash: Option<String>,
    settled_ledger: Option<i64>,
    settled_op_index: Option<i32>,
    compute_count: i32,
    recovery_count: i32,
    last_error: Option<String>,
    payload_available: bool,
    status_history: serde_json::Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    payload_expires_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct RecoveryChallengeRequest {
    pub payment_id: String,
}

#[derive(Debug, Serialize)]
struct RecoveryChallengeResponse {
    challenge_nonce: String,
    payment_id: String,
    payer_address: String,
    domain: String,
    expires_at_unix: i64,
    canonical_message: String,
}

#[derive(Debug, Deserialize)]
pub struct RecoveryClaimRequest {
    pub payment_id: String,
    pub challenge_nonce: String,
    pub signature_b64: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoRunRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Only for mode="body_mismatch" on POST /api/jobs: reuse this paid POST
    /// idempotency key for the 422 attempt when the demo buyer still holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_id: Option<String>,
    /// Client-generated idempotency id for the async demo job. If the
    /// POST transport drops, the client polls this id instead of
    /// re-running. Never forwarded to the demo buyer.
    #[serde(default, skip_serializing)]
    pub run_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoRecoverRequest {
    pub payment_id: String,
}

#[derive(Debug, Serialize)]
struct PublicTenantResponse {
    tenant_id: String,
    wallet_address: String,
    wallet_provider: String,
    is_demo_user: bool,
    max_active_api_keys: i64,
    display_name: String,
    seller_pay_to: String,
    payload_retention_seconds: i64,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct PublicApiKeyResponse {
    key_id: String,
    label: String,
    key_prefix: String,
    created_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct AuthChallengeRequest {
    pub wallet_address: String,
}

#[derive(Debug, Serialize)]
struct AuthChallengeResponse {
    nonce: String,
    wallet_address: String,
    domain: String,
    expires_at_unix: i64,
    message: String,
}

#[derive(Debug, Deserialize)]
pub struct AuthVerifyRequest {
    pub wallet_address: String,
    pub nonce: String,
    pub signature_b64: String,
    #[serde(default)]
    pub wallet_provider: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct AuthGuestRequest {
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTenantSettingsRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub seller_pay_to: Option<String>,
    #[serde(default)]
    pub payload_retention_seconds: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateApiKeyRequest {
    pub label: String,
}

pub async fn demo_index(method: Method) -> Response<Body> {
    serve_embedded_static(method, "text/html; charset=utf-8", DEMO_INDEX_HTML)
}

pub async fn demo_dashboard(method: Method) -> Response<Body> {
    serve_embedded_static(method, "text/html; charset=utf-8", DEMO_DASHBOARD_HTML)
}

pub async fn demo_docs(method: Method) -> Response<Body> {
    serve_embedded_static(method, "text/html; charset=utf-8", DEMO_DOCS_HTML)
}

pub async fn demo_pitch(method: Method) -> Response<Body> {
    serve_embedded_static(method, "text/html; charset=utf-8", DEMO_PITCH_HTML)
}

pub async fn demo_styles(method: Method) -> Response<Body> {
    serve_embedded_static(method, "text/css; charset=utf-8", DEMO_STYLES_CSS)
}

pub async fn demo_app_js(method: Method) -> Response<Body> {
    serve_embedded_static(method, "application/javascript; charset=utf-8", DEMO_APP_JS)
}

pub async fn demo_landing_motion_js(method: Method) -> Response<Body> {
    serve_embedded_static(
        method,
        "application/javascript; charset=utf-8",
        DEMO_LANDING_MOTION_JS,
    )
}

pub async fn demo_icon_svg(method: Method) -> Response<Body> {
    serve_embedded_static(method, "image/svg+xml", DEMO_ICON_SVG)
}

pub async fn demo_sdk_mjs(method: Method) -> Response<Body> {
    serve_embedded_static(
        method,
        "application/javascript; charset=utf-8",
        DEMO_SDK_MJS,
    )
}

fn serve_embedded_static(
    method: Method,
    content_type: &'static str,
    contents: &'static str,
) -> Response<Body> {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(contents)
    };

    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    resp.headers_mut().insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if let Ok(len_val) = HeaderValue::from_str(&contents.len().to_string()) {
        resp.headers_mut().insert(CONTENT_LENGTH, len_val);
    }
    resp
}

pub(crate) struct EvidenceBundle {
    pub(crate) manifest: Value,
    pub(crate) regression_summary: Option<Value>,
    pub(crate) regression_trials: Option<Value>,
    pub(crate) post_evidence: Option<Value>,
}

/// Strip committed POST evidence (evidence/post_jobs.json) to the public
/// summary the UI/MCP render: counts plus per-case name/statuses/passed.
/// Full case details stay in the committed file for encore_verify.
pub(crate) fn summarize_post_evidence(raw: &Value) -> Value {
    let cases = raw
        .get("cases")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|case| {
                    json!({
                        "case": case.get("case").cloned().unwrap_or(Value::Null),
                        "payment_id": case.get("payment_id").cloned().unwrap_or(Value::Null),
                        "passed": case.get("passed").cloned().unwrap_or(Value::Null),
                        "http_statuses": case.get("http_statuses").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "endpoint": raw.get("endpoint").cloned().unwrap_or(Value::Null),
        "network": raw.get("network").cloned().unwrap_or(Value::Null),
        "started_at": raw.get("started_at").cloned().unwrap_or(Value::Null),
        "finished_at": raw.get("finished_at").cloned().unwrap_or(Value::Null),
        "total_cases": raw.get("total_cases").cloned().unwrap_or(Value::Null),
        "passed_cases": raw.get("passed_cases").cloned().unwrap_or(Value::Null),
        "all_passed": raw.get("all_passed").cloned().unwrap_or(Value::Null),
        "cases": cases,
        "source_file": "evidence/post_jobs.json",
        "verify_command": "cargo run --bin encore_verify -- --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json",
    })
}

pub(crate) enum EvidenceLoadError {
    NotFound,
    ReadFailed(std::io::Error),
    InvalidJson(serde_json::Error),
}

pub(crate) async fn load_evidence_bundle(
    evidence_dir: &str,
) -> Result<EvidenceBundle, EvidenceLoadError> {
    let dir = PathBuf::from(evidence_dir);
    let manifest_path = dir.join("manifest.json");

    let manifest_bytes = match tokio::fs::read(&manifest_path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(EvidenceLoadError::NotFound);
        }
        Err(err) => return Err(EvidenceLoadError::ReadFailed(err)),
    };

    let manifest_slice = manifest_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(&manifest_bytes);
    let manifest: Value =
        serde_json::from_slice(manifest_slice).map_err(EvidenceLoadError::InvalidJson)?;

    let regression_path = dir.join("regression_20x.json");
    let regression_json = match tokio::fs::read(&regression_path).await {
        Ok(bytes) => {
            let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            serde_json::from_slice::<Value>(slice).ok()
        }
        Err(_) => None,
    };
    let regression_summary = regression_json
        .as_ref()
        .and_then(|val| val.get("summary").cloned());
    let regression_trials = regression_json
        .as_ref()
        .and_then(|val| val.get("trials").cloned());

    let post_path = dir.join("post_jobs.json");
    let post_evidence = match tokio::fs::read(&post_path).await {
        Ok(bytes) => {
            let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            serde_json::from_slice::<Value>(slice)
                .ok()
                .map(|raw| summarize_post_evidence(&raw))
        }
        Err(_) => None,
    };

    Ok(EvidenceBundle {
        manifest,
        regression_summary,
        regression_trials,
        post_evidence,
    })
}

pub async fn get_evidence_manifest(State(state): State<SellerState>) -> Response<Body> {
    load_evidence_manifest_response(&state.config.evidence_dir).await
}

async fn load_evidence_manifest_response(evidence_dir: &str) -> Response<Body> {
    let bundle = match load_evidence_bundle(evidence_dir).await {
        Ok(bundle) => bundle,
        Err(EvidenceLoadError::NotFound) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "evidence_manifest_not_found",
                    "message": "Historical evidence manifest is not available"
                })),
            )
                .into_response();
        }
        Err(EvidenceLoadError::ReadFailed(err)) => {
            warn!(error = %err, "failed to read evidence manifest");
            return internal_error_response("Failed to read historical evidence manifest");
        }
        Err(EvidenceLoadError::InvalidJson(err)) => {
            warn!(error = %err, "evidence manifest is not valid JSON");
            return internal_error_response("Historical evidence manifest is invalid JSON");
        }
    };

    (
        StatusCode::OK,
        Json(json!({
            "manifest": bundle.manifest,
            "regression_summary": bundle.regression_summary,
            "regression_trials": bundle.regression_trials,
            "post_evidence": bundle.post_evidence
        })),
    )
        .into_response()
}

pub async fn demo_status(State(state): State<SellerState>) -> Response<Body> {
    let base_url = match require_demo_buyer_url(&state) {
        Ok(url) => url,
        Err(resp) => return resp,
    };

    let url = format!("{base_url}/healthz");
    match state
        .http
        .get(&url)
        .timeout(DEMO_STATUS_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) => forward_demo_buyer_response(resp).await,
        Err(err) => {
            warn!(error = %err, "demo buyer GET /healthz failed");
            demo_buyer_bad_gateway("Failed to reach demo buyer service")
        }
    }
}

/// Tenant-ownership gate for body_mismatch reuse: a cached paid POST result
/// must never be disclosed to a different tenant (or anonymously) just
/// because the caller knows its payment_id. Anonymous demo receipts
/// (tenant_id = None) stay reusable; tenant-owned ones require the owner.
pub(crate) async fn check_body_mismatch_reuse_ownership(
    state: &SellerState,
    req: &DemoRunRequest,
    caller_tenant_id: Option<&str>,
) -> Result<(), (StatusCode, Value)> {
    if req.mode.as_deref() != Some("body_mismatch") {
        return Ok(());
    }
    let Some(payment_id) = req
        .payment_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(());
    };
    match state.db.get_receipt(payment_id).await {
        Ok(Some(rec)) => {
            if let Some(owner) = rec.tenant_id.as_deref()
                && Some(owner) != caller_tenant_id
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    json!({
                        "error": "forbidden_receipt",
                        "payment_id": payment_id,
                        "message": "Receipt belongs to a different tenant workspace"
                    }),
                ));
            }
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(err) => {
            error!(payment_id, error = %err, "body-mismatch ownership DB check failed");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": "database_error",
                    "message": "Failed to verify receipt ownership"
                }),
            ))
        }
    }
}

fn validate_demo_run_id(raw: &str) -> Option<String> {
    let id = raw.trim();
    if (8..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(id.to_string())
    } else {
        None
    }
}

/// Starts a live demo run as an asynchronous job and returns 202
/// immediately. The previous synchronous handler held this request open
/// for the entire Testnet execution; a transport drop in that window
/// (proxy close / client IncompleteRead) looked like a failed run in
/// the UI while the server kept processing and settling. The client
/// supplies an idempotent `run_id` and polls `GET /api/demo/run/{id}`;
/// replaying the POST with the same id never executes twice.
pub async fn demo_run(
    State(state): State<SellerState>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(req): Json<DemoRunRequest>,
) -> Response<Body> {
    let peer = extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let client_ip = extract_client_ip_with_peer(&headers, peer);

    let run_id = match req.run_id.as_deref() {
        Some(raw) => match validate_demo_run_id(raw) {
            Some(id) => id,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "invalid_run_id",
                        "message": "run_id must be 8..=128 chars of [A-Za-z0-9_-]"
                    })),
                )
                    .into_response();
            }
        },
        None => uuid::Uuid::new_v4().to_string(),
    };

    // Idempotent replay first: a lost POST response must not consume
    // rate-limit budget or execute again.
    if state.demo_jobs.get(&run_id).is_some() {
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "run_id": run_id,
                "run_status": "running",
                "poll_url": format!("/api/demo/run/{run_id}"),
                "message": "Demo run already accepted; poll poll_url for the result. Do not re-run."
            })),
        )
            .into_response();
    }

    if let Err(retry_after_seconds) = state.demo_run_limiter.check_and_record(&client_ip) {
        return rate_limit_exceeded_response("/api/demo/run", retry_after_seconds);
    }

    if let Err(resp) = require_demo_buyer_url(&state) {
        return resp;
    }

    // Resolve optional authenticated tenant session or API key so live demo runs attach to the caller's private ledger.
    let session_tenant_id = match resolve_cookie_or_api_key_tenant(&state, &headers).await {
        Ok(Some(auth)) => Some(auth.tenant.tenant_id),
        Ok(None) => None,
        Err(err) => {
            warn!(error = %err, "failed to resolve optional tenant session during /api/demo/run");
            None
        }
    };

    if !state
        .demo_jobs
        .insert_running(&run_id, session_tenant_id.clone())
    {
        // Idempotent replay (or store full): never execute twice for one
        // run_id. The client polls the existing job.
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "run_id": run_id,
                "run_status": "running",
                "poll_url": format!("/api/demo/run/{run_id}"),
                "message": "Demo run already accepted; poll poll_url for the result. Do not re-run."
            })),
        )
            .into_response();
    }

    let job_state = state.clone();
    let job_run_id = run_id.clone();
    tokio::spawn(async move {
        let (status, body) = match execute_demo_run_for_tenant(
            &job_state,
            &client_ip,
            session_tenant_id.as_deref(),
            req,
            true,
        )
        .await
        {
            Ok(result) => (result.status, result.body),
            Err((status, body)) => (status, body),
        };
        job_state
            .demo_jobs
            .complete(&job_run_id, status.as_u16(), body);
    });

    (
        StatusCode::ACCEPTED,
        Json(json!({
            "run_id": run_id,
            "run_status": "running",
            "poll_url": format!("/api/demo/run/{run_id}"),
            "message": "Demo run accepted; poll poll_url for the result."
        })),
    )
        .into_response()
}

pub async fn demo_run_status(
    State(state): State<SellerState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
) -> Response<Body> {
    let Some(entry) = state.demo_jobs.get(&run_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "demo_run_not_found",
                "run_id": run_id,
                "message": "Unknown or expired demo run id"
            })),
        )
            .into_response();
    };

    if let Some(owner) = entry.owner_tenant_id.as_deref() {
        let caller = match resolve_cookie_or_api_key_tenant(&state, &headers).await {
            Ok(Some(auth)) => Some(auth.tenant.tenant_id),
            _ => None,
        };
        if caller.as_deref() != Some(owner) {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "demo_run_not_found",
                    "run_id": run_id,
                    "message": "Unknown or expired demo run id"
                })),
            )
                .into_response();
        }
    }

    if entry.completed {
        (
            StatusCode::OK,
            Json(json!({
                "run_id": run_id,
                "run_status": "completed",
                "result_status": entry.result_status,
                "result": entry.result.unwrap_or(Value::Null),
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::ACCEPTED,
            Json(json!({
                "run_id": run_id,
                "run_status": "running",
                "poll_url": format!("/api/demo/run/{run_id}"),
            })),
        )
            .into_response()
    }
}

pub async fn demo_recover(
    State(state): State<SellerState>,
    Json(req): Json<DemoRecoverRequest>,
) -> Response<Body> {
    let payment_id = req.payment_id.trim();
    if payment_id.is_empty()
        || payment_id.len() > 128
        || payment_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_payment_id",
                "message": "payment_id must be 1..=128 non-whitespace printable characters"
            })),
        )
            .into_response();
    }

    let base_url = match require_demo_buyer_url(&state) {
        Ok(url) => url,
        Err(resp) => return resp,
    };

    let forward_body = DemoRecoverRequest {
        payment_id: payment_id.to_string(),
    };
    let url = format!("{base_url}/recover");
    match state
        .http
        .post(&url)
        .timeout(DEMO_RECOVER_TIMEOUT)
        .json(&forward_body)
        .send()
        .await
    {
        Ok(resp) => forward_demo_buyer_response(resp).await,
        Err(err) => {
            warn!(error = %err, "demo buyer POST /recover failed");
            demo_buyer_bad_gateway("Failed to execute recovery via demo buyer")
        }
    }
}

pub(crate) struct DemoRunExecResult {
    pub(crate) status: StatusCode,
    pub(crate) body: Value,
    pub(crate) attachment_failures: Vec<String>,
}

/// Shared execution core used by MCP (`encore_run_testnet_recovery`) and Google A2A
/// (`tasks/send` / `message/send` with `action = "run_testnet_recovery"`).
/// Enforces the same per-caller rate limit, bounded response read, and tenant receipt attachment
/// as the human dashboard `POST /api/demo/run` endpoint.
pub(crate) async fn execute_demo_run_for_tenant(
    state: &SellerState,
    rate_limit_key: &str,
    tenant_id: Option<&str>,
    req: DemoRunRequest,
    rate_limit_already_recorded: bool,
) -> Result<DemoRunExecResult, (StatusCode, Value)> {
    if !rate_limit_already_recorded
        && let Err(retry_after_seconds) = state.demo_run_limiter.check_and_record(rate_limit_key)
    {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "error": "rate_limit_exceeded",
                "retry_after_seconds": retry_after_seconds,
                "message": format!("Too many live Testnet executions; retry after {retry_after_seconds}s")
            }),
        ));
    }

    check_body_mismatch_reuse_ownership(state, &req, tenant_id).await?;

    let base_url = match state.config.demo_buyer_url.as_deref() {
        Some(url) if !url.is_empty() => url,
        _ => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "error": "demo_buyer_not_configured",
                    "message": "Live Stellar Testnet buyer service is not configured on this instance"
                }),
            ));
        }
    };

    let url = format!("{base_url}/run");
    let mut resp = state
        .http
        .post(&url)
        .timeout(DEMO_RUN_TIMEOUT)
        .json(&req)
        .send()
        .await
        .map_err(|err| {
            warn!(error = %err, "agent live demo buyer POST /run failed");
            (
                StatusCode::BAD_GATEWAY,
                json!({
                    "error": "demo_buyer_unreachable",
                    "message": "Failed to execute live Testnet settlement via demo buyer"
                }),
            )
        })?;

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let bytes = read_bounded_demo_body(&mut resp).await.map_err(|reason| {
        warn!(
            reason,
            "agent failed reading bounded demo buyer response body"
        );
        (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": "demo_buyer_invalid_response",
                "message": "Demo buyer response exceeded bounds or could not be read"
            }),
        )
    })?;

    let mut attachment_failures = Vec::new();
    if let Some(tid) = tenant_id {
        for payment_id in extract_demo_run_payment_ids(&bytes) {
            if let Err(err) = state.db.attach_receipt_to_tenant(&payment_id, tid).await {
                warn!(
                    payment_id = %payment_id,
                    tenant_id = %tid,
                    error = %err,
                    "failed to attach agent live run receipt to tenant"
                );
                attachment_failures.push(payment_id);
            }
        }
    }

    let body_json: Value = serde_json::from_slice(&bytes).map_err(|err| {
        warn!(error = %err, "demo buyer POST /run returned non-JSON payload");
        (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": "demo_buyer_invalid_json",
                "message": "Demo buyer returned a non-JSON response"
            }),
        )
    })?;

    Ok(DemoRunExecResult {
        status,
        body: body_json,
        attachment_failures,
    })
}

/// Shared recovery/claim execution core used by MCP (`encore_recover_payment`) and Google A2A
/// (`tasks/send` / `message/send` with `action = "recover_payment"`).
pub(crate) async fn execute_demo_recover(
    state: &SellerState,
    payment_id: &str,
) -> Result<(StatusCode, Value), (StatusCode, Value)> {
    let trimmed = payment_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            json!({
                "error": "invalid_payment_id",
                "message": "payment_id must be 1..=128 non-whitespace printable characters"
            }),
        ));
    }

    let base_url = match state.config.demo_buyer_url.as_deref() {
        Some(url) if !url.is_empty() => url,
        _ => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "error": "demo_buyer_not_configured",
                    "message": "Live Stellar Testnet buyer service is not configured on this instance"
                }),
            ));
        }
    };

    let forward_body = DemoRecoverRequest {
        payment_id: trimmed.to_string(),
    };
    let url = format!("{base_url}/recover");
    let mut resp = state
        .http
        .post(&url)
        .timeout(DEMO_RECOVER_TIMEOUT)
        .json(&forward_body)
        .send()
        .await
        .map_err(|err| {
            warn!(error = %err, "agent live demo buyer POST /recover failed");
            (
                StatusCode::BAD_GATEWAY,
                json!({
                    "error": "demo_buyer_unreachable",
                    "message": "Failed to execute recovery via demo buyer"
                }),
            )
        })?;

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let bytes = read_bounded_demo_body(&mut resp).await.map_err(|reason| {
        warn!(
            reason,
            "agent failed reading bounded demo recover response body"
        );
        (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": "demo_buyer_invalid_response",
                "message": "Demo buyer recovery response exceeded bounds or could not be read"
            }),
        )
    })?;

    let body_json: Value = serde_json::from_slice(&bytes).map_err(|err| {
        warn!(error = %err, "demo buyer POST /recover returned non-JSON payload");
        (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": "demo_buyer_invalid_json",
                "message": "Demo buyer recovery returned a non-JSON response"
            }),
        )
    })?;

    Ok((status, body_json))
}

fn require_demo_buyer_url(state: &SellerState) -> Result<&str, Response<Body>> {
    match state.config.demo_buyer_url.as_deref() {
        Some(url) if !url.is_empty() => Ok(url),
        _ => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "demo_buyer_not_configured"
            })),
        )
            .into_response()),
    }
}

async fn read_bounded_demo_body(resp: &mut reqwest::Response) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| "demo buyer read error")? {
        if out.len().saturating_add(chunk.len()) > MAX_DEMO_PROXY_BODY_BYTES {
            return Err("demo buyer response exceeded 2 MiB limit");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn forward_demo_buyer_response(mut resp: reqwest::Response) -> Response<Body> {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| HeaderValue::from_str(s).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));

    let bytes = match read_bounded_demo_body(&mut resp).await {
        Ok(b) => b,
        Err(reason) => {
            warn!(reason, "failed reading bounded demo buyer response body");
            return demo_buyer_bad_gateway("Demo buyer response could not be read");
        }
    };

    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, content_type);
    response
}

fn demo_buyer_bad_gateway(message: &str) -> Response<Body> {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": "demo_buyer_unavailable",
            "message": message
        })),
    )
        .into_response()
}

pub async fn healthz() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "service": "encore-seller",
            "status": "ok"
        })),
    )
}

pub async fn get_fee_stats(
    State(state): State<SellerState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let spec = PaidEndpointSpec {
        path: "/api/fee-stats",
        description: "Live Stellar Testnet Soroban fee stats snapshot (0.01 USDC)",
        execution_mode: ExecutionMode::ComputeBeforeSettle,
        compute_units: 1,
        body_limit_bytes: 0,
    };
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let request_fingerprint = compute_request_fingerprint_v2(
        method.as_str(),
        uri.path(),
        uri.query(),
        content_type.as_deref(),
        &[],
    );
    let legacy_request_fingerprint =
        Some(compute_request_fingerprint("GET", uri.path(), uri.query()));
    let context = PaidRequestContext {
        headers,
        body: Bytes::new(),
        request_fingerprint,
        legacy_request_fingerprint,
        effective_compute_units: spec.compute_units,
        spec,
    };

    handle_paid_request(state, context, |input| async move {
        let stats = input
            .rpc
            .get_fee_stats()
            .await
            .map_err(|err| format!("failed to fetch Stellar fee stats: {err}"))?;
        serde_json::to_vec(&json!({
            "endpoint": "/api/fee-stats",
            "network": STELLAR_TESTNET_NETWORK,
            "capturedAt": Utc::now().to_rfc3339(),
            "feeStats": stats,
        }))
        .map_err(|err| format!("failed to serialize fee stats: {err}"))
    })
    .await
}

pub async fn get_ledger_head(
    State(state): State<SellerState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let spec = PaidEndpointSpec {
        path: "/api/ledger-head",
        description: "Live Stellar Testnet latest ledger head snapshot (0.01 USDC)",
        execution_mode: ExecutionMode::ComputeBeforeSettle,
        compute_units: 1,
        body_limit_bytes: 0,
    };
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let request_fingerprint = compute_request_fingerprint_v2(
        method.as_str(),
        uri.path(),
        uri.query(),
        content_type.as_deref(),
        &[],
    );
    let legacy_request_fingerprint =
        Some(compute_request_fingerprint("GET", uri.path(), uri.query()));
    let context = PaidRequestContext {
        headers,
        body: Bytes::new(),
        request_fingerprint,
        legacy_request_fingerprint,
        effective_compute_units: spec.compute_units,
        spec,
    };

    handle_paid_request(state, context, |input| async move {
        let head = input
            .rpc
            .get_latest_ledger()
            .await
            .map_err(|err| format!("failed to fetch Stellar latest ledger: {err}"))?;
        serde_json::to_vec(&json!({
            "endpoint": "/api/ledger-head",
            "network": STELLAR_TESTNET_NETWORK,
            "capturedAt": Utc::now().to_rfc3339(),
            "ledgerHead": head,
        }))
        .map_err(|err| format!("failed to serialize ledger head: {err}"))
    })
    .await
}

pub async fn create_job(
    State(state): State<SellerState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }

    let body_limit = state.config.paid_post_body_limit_bytes;
    if let Some(content_length) = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        && content_length > body_limit
    {
        return payload_too_large_response(body_limit);
    }
    let body_bytes = match axum::body::to_bytes(body, body_limit).await {
        Ok(bytes) => bytes,
        Err(_) => return payload_too_large_response(body_limit),
    };
    if body_bytes.len() > body_limit {
        return payload_too_large_response(body_limit);
    }

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    if normalize_content_type(content_type.as_deref()) != "application/json" {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({
                "error": "unsupported_media_type",
                "message": "Paid POST /api/jobs requires Content-Type: application/json"
            })),
        )
            .into_response();
    }
    if let Err(err) = serde_json::from_slice::<Value>(&body_bytes) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_json_body",
                "message": format!("Request body must be valid bounded JSON: {err}")
            })),
        )
            .into_response();
    }

    let spec = PaidEndpointSpec {
        path: "/api/jobs",
        description: "Deterministic paid job result with body-bound idempotency (0.01 USDC)",
        execution_mode: ExecutionMode::SettleBeforeCompute,
        compute_units: 64,
        body_limit_bytes: body_limit as u64,
    };
    let effective_compute_units = job_compute_units(body_bytes.len());
    let request_fingerprint = compute_request_fingerprint_v2(
        method.as_str(),
        uri.path(),
        uri.query(),
        content_type.as_deref(),
        &body_bytes,
    );
    let context = PaidRequestContext {
        headers,
        body: body_bytes,
        request_fingerprint,
        legacy_request_fingerprint: None,
        effective_compute_units,
        spec,
    };

    handle_paid_request(state, context, |input| async move {
        compute_job_result_bytes(
            &input.payment_id,
            &input.request_fingerprint,
            &input.request_body,
        )
    })
    .await
}

fn payload_too_large_response(limit: usize) -> Response<Body> {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(json!({
            "error": "payload_too_large",
            "message": format!("Paid POST request body exceeds the {limit}-byte limit"),
            "body_limit_bytes": limit
        })),
    )
        .into_response()
}

async fn handle_paid_request<F, Fut>(
    state: SellerState,
    context: PaidRequestContext,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let idempotency_mode = state.facilitator_compat.idempotency_mode.as_str();
    let execution_mode = context.spec.execution_mode.as_str();
    let mut resp = handle_paid_request_inner(state, context, compute_payload).await;
    let headers = resp.headers_mut();
    if let Ok(value) = HeaderValue::from_str(idempotency_mode) {
        headers.insert(
            HeaderName::from_static(ENCORE_IDEMPOTENCY_MODE_HEADER),
            value,
        );
    }
    if let Ok(value) = HeaderValue::from_str(execution_mode) {
        headers.insert(HeaderName::from_static(ENCORE_EXECUTION_MODE_HEADER), value);
    }
    headers.insert(
        HeaderName::from_static(ENCORE_PROFILE_HEADER),
        HeaderValue::from_static(encore_stellar::IDEMPOTENCY_PROFILE_ID),
    );
    resp
}

async fn handle_paid_request_inner<F, Fut>(
    state: SellerState,
    context: PaidRequestContext,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let PaidRequestContext {
        headers,
        body,
        request_fingerprint,
        legacy_request_fingerprint,
        effective_compute_units,
        spec,
    } = context;

    if effective_compute_units == 0
        || effective_compute_units > spec.compute_units
        || effective_compute_units > state.config.max_compute_units_per_payment
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "compute_budget_exceeded",
                "message": "Request exceeds the declared compute budget for this endpoint",
                "compute_units": effective_compute_units,
                "endpoint_compute_budget": spec.compute_units,
                "max_compute_units_per_payment": state.config.max_compute_units_per_payment
            })),
        )
            .into_response();
    }

    let resource = ResourceInfo {
        url: format!("https://{}{}", state.config.domain, spec.path),
        description: spec.description.to_string(),
        mime_type: "application/json".to_string(),
    };

    let idempotency_extension = IdempotencyExtension::new(
        spec.execution_mode,
        spec.body_limit_bytes,
        effective_compute_units,
    );
    let requirements = PaymentRequirements {
        scheme: "exact".to_string(),
        network: STELLAR_TESTNET_NETWORK.to_string(),
        amount: state.config.price_stroops.to_string(),
        asset: STELLAR_TESTNET_USDC_SAC.to_string(),
        pay_to: state.config.seller_pay_to.clone(),
        max_timeout_seconds: 60,
        extra: PaymentRequirementsExtra {
            are_fees_sponsored: true,
            extensions: Some(PaymentRequirementsExtensions {
                idempotency: Some(idempotency_extension),
            }),
        },
    };

    // Never log raw PAYMENT-SIGNATURE header values.
    let Some(raw_sig_header) = headers
        .get(HeaderName::from_static(PAYMENT_SIGNATURE_HEADER))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return payment_required_response(&resource, &requirements, None);
    };

    let payment_id = match extract_idempotency_key(&headers) {
        Ok(id) => id,
        Err((code, reason)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": code,
                    "message": reason
                })),
            )
                .into_response();
        }
    };

    // 1. Decode base64 PAYMENT-SIGNATURE -> PaymentPayload -> VerifiedTransferAuth.
    let payment_payload = match decode_payment_signature(raw_sig_header) {
        Ok(payload) => payload,
        Err(reason) => {
            return payment_required_response(&resource, &requirements, Some(reason));
        }
    };

    if payment_payload.x402_version != 2 {
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!(
                "unsupported x402Version {}; expected 2",
                payment_payload.x402_version
            )),
        );
    }

    let envelope = match decode_transaction_envelope(&payment_payload.payload.transaction) {
        Ok(env) => env,
        Err(err) => {
            return payment_required_response(
                &resource,
                &requirements,
                Some(format!("invalid transaction XDR: {err}")),
            );
        }
    };

    let auth = match extract_exact_transfer(&envelope) {
        Ok(parsed) => parsed,
        Err(err) => {
            return payment_required_response(
                &resource,
                &requirements,
                Some(format!("invalid transfer authorization: {err}")),
            );
        }
    };

    // 2. Validate exact asset contract, recipient, and amount.
    if auth.contract_id != STELLAR_TESTNET_USDC_SAC {
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!(
                "unexpected asset contract {}; expected {}",
                auth.contract_id, STELLAR_TESTNET_USDC_SAC
            )),
        );
    }
    if auth.to != state.config.seller_pay_to {
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!(
                "unexpected recipient {}; expected {}",
                auth.to, state.config.seller_pay_to
            )),
        );
    }
    if auth.amount != i128::from(state.config.price_stroops) {
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!(
                "unexpected transfer amount {}; expected {}",
                auth.amount, state.config.price_stroops
            )),
        );
    }

    // Fast-path idempotency check before calling /verify or computing again.
    match state.db.get_receipt(&payment_id).await {
        Ok(Some(existing)) => {
            if !fingerprint_matches(
                &existing.request_fingerprint,
                &request_fingerprint,
                legacy_request_fingerprint.as_deref(),
            ) || existing.payer_address != auth.from
            {
                return idempotency_key_reuse_response(
                    &payment_id,
                    &existing.status,
                    &existing.request_fingerprint,
                    &request_fingerprint,
                );
            }
            return existing_paid_request_response(
                &state,
                existing,
                spec,
                &headers,
                compute_payload,
            )
            .await;
        }
        Ok(None) => {}
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "database lookup failed");
            return internal_error_response("Database lookup failed");
        }
    }

    // 3. Call facilitator POST /verify before computing or locking.
    match state
        .facilitator
        .verify(&payment_payload, &requirements)
        .await
    {
        Ok(verify_resp) => {
            if !verify_resp.is_valid {
                let reason = verify_resp
                    .invalid_message
                    .or(verify_resp.invalid_reason)
                    .unwrap_or_else(|| "facilitator rejected payment authorization".to_string());
                return payment_required_response(&resource, &requirements, Some(reason));
            }
            if let Some(ref verified_payer) = verify_resp.payer
                && verified_payer != &auth.from
            {
                return payment_required_response(
                    &resource,
                    &requirements,
                    Some("facilitator payer mismatch".to_string()),
                );
            }
        }
        Err(StellarError::FacilitatorHttp { status, body }) if (400..500).contains(&status) => {
            warn!(payment_id = %payment_id, status, "facilitator /verify returned 4xx");
            return payment_required_response(
                &resource,
                &requirements,
                Some(format!(
                    "facilitator /verify rejected request ({status}): {body}"
                )),
            );
        }
        Err(err) => {
            warn!(payment_id = %payment_id, error = %err, "facilitator /verify failed");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "facilitator_verify_unavailable",
                    "message": "Failed to verify payment with facilitator"
                })),
            )
                .into_response();
        }
    }

    // 4. Strict preflight: simulate the exact envelope with authMode=enforce, enforce
    // authorization expiry safety margin, then verify payer balance and recipient trustline.
    let simulation = match state
        .rpc
        .simulate_transaction_enforced(&payment_payload.payload.transaction)
        .await
    {
        Ok(simulation) => simulation,
        Err(StellarError::SimulationFailed(reason)) => {
            warn!(payment_id = %payment_id, reason = %reason, "preflight simulation rejected payment");
            return payment_required_response(
                &resource,
                &requirements,
                Some(format!("preflight simulation failed: {reason}")),
            );
        }
        Err(err) => {
            warn!(payment_id = %payment_id, error = %err, "preflight simulation unavailable");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "stellar_rpc_unavailable",
                    "message": "Preflight simulation unavailable; payment was not computed"
                })),
            )
                .into_response();
        }
    };

    let latest_ledger = if simulation.latest_ledger > 0 {
        simulation.latest_ledger
    } else {
        match state.rpc.get_latest_ledger().await {
            Ok(ledger) => ledger.sequence,
            Err(err) => {
                warn!(payment_id = %payment_id, error = %err, "failed to fetch latest ledger");
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "stellar_rpc_unavailable",
                        "message": "Failed to fetch current Stellar ledger"
                    })),
                )
                    .into_response();
            }
        }
    };
    let minimum_expiration = latest_ledger.saturating_add(state.config.expiry_safety_ledger_margin);
    if auth.signature_expiration_ledger <= minimum_expiration {
        warn!(
            payment_id = %payment_id,
            expiration_ledger = auth.signature_expiration_ledger,
            latest_ledger,
            margin = state.config.expiry_safety_ledger_margin,
            "authorization expires too soon; rejecting before compute/settle"
        );
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!(
                "authorization expires too soon: expiration ledger {} must exceed latest ledger {} plus safety margin {} ledgers",
                auth.signature_expiration_ledger,
                latest_ledger,
                state.config.expiry_safety_ledger_margin
            )),
        );
    }
    let start_ledger = i64::from(latest_ledger);

    if let Err(err) =
        verify_usdc_payment_funding(&state.config.horizon_url, &auth.from, &auth.to, auth.amount)
            .await
    {
        warn!(payment_id = %payment_id, error = %err, "preflight balance/trustline check failed");
        return payment_required_response(
            &resource,
            &requirements,
            Some(format!("preflight balance/trustline check failed: {err}")),
        );
    }

    // 5. Atomically reserve single-flight capacity in PostgreSQL before any paid work.
    let reservation = NewPaymentReservation {
        payment_id: payment_id.clone(),
        auth_entry_fingerprint: auth.auth_entry_fingerprint.clone(),
        payer_address: auth.from.clone(),
        auth_nonce: auth.nonce,
        request_fingerprint: request_fingerprint.clone(),
        execution_mode: spec.execution_mode.as_str().to_string(),
        compute_units: effective_compute_units as i32,
        ttl_seconds: state.config.reservation_ttl_seconds,
        max_active_per_payer: state.config.max_active_reservations_per_payer,
    };
    match state.db.reserve_payment(&reservation).await {
        Ok(ReserveReservationResult::Reserved(_)) => {}
        Ok(ReserveReservationResult::SameRequestInFlight(existing_reservation)) => {
            match state.db.get_receipt(&payment_id).await {
                Ok(Some(existing_receipt)) => {
                    return existing_paid_request_response(
                        &state,
                        existing_receipt,
                        spec,
                        &headers,
                        compute_payload,
                    )
                    .await;
                }
                _ => {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "reservation_in_flight",
                            "status": "in_flight",
                            "do_not_repay": true,
                            "payment_id": payment_id,
                            "request_fingerprint": existing_reservation.request_fingerprint,
                            "message": "An identical paid request is already in flight; do not pay again"
                        })),
                    )
                        .into_response();
                }
            }
        }
        Ok(ReserveReservationResult::DifferentRequest(existing_reservation)) => {
            return idempotency_key_reuse_response(
                &payment_id,
                &existing_reservation.status,
                &existing_reservation.request_fingerprint,
                &request_fingerprint,
            );
        }
        Ok(ReserveReservationResult::DuplicateAuthorization(detail)) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "duplicate_authorization",
                    "do_not_repay": true,
                    "message": format!("payment authorization already reserved: {detail}")
                })),
            )
                .into_response();
        }
        Ok(ReserveReservationResult::PayerLimitReached { active, max_active }) => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "payer_reservation_limit",
                    "status": "throttled",
                    "do_not_repay": true,
                    "active_reservations": active,
                    "max_active_reservations": max_active,
                    "message": "Payer has reached the active reservation cap; retry after the current reservation completes or expires"
                })),
            )
                .into_response();
            if let Ok(value) =
                HeaderValue::from_str(&state.config.reservation_ttl_seconds.max(1).to_string())
            {
                resp.headers_mut().insert(RETRY_AFTER, value);
            }
            return resp;
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "failed to reserve payment");
            return internal_error_response("Failed to reserve payment in database");
        }
    }

    // 6. Dispatch by declared execution mode.
    match spec.execution_mode {
        ExecutionMode::ComputeBeforeSettle => {
            compute_before_settle_flow(
                &state,
                payment_id,
                auth,
                payment_payload,
                requirements,
                &headers,
                request_fingerprint,
                start_ledger,
                effective_compute_units,
                compute_payload,
            )
            .await
        }
        ExecutionMode::SettleBeforeCompute => {
            settle_before_compute_flow(
                &state,
                payment_id,
                auth,
                payment_payload,
                requirements,
                &headers,
                request_fingerprint,
                body.to_vec(),
                start_ledger,
                effective_compute_units,
                spec,
                compute_payload,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn compute_before_settle_flow<F, Fut>(
    state: &SellerState,
    payment_id: String,
    auth: VerifiedTransferAuth,
    payment_payload: PaymentPayload,
    requirements: PaymentRequirements,
    headers: &HeaderMap,
    request_fingerprint: String,
    start_ledger: i64,
    effective_compute_units: u64,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let payload_bytes = match compute_payload(PaidComputeInput {
        rpc: state.rpc.clone(),
        payment_id: payment_id.clone(),
        request_fingerprint: request_fingerprint.clone(),
        request_body: Vec::new(),
    })
    .await
    {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = state.db.release_reservation(&payment_id).await;
            warn!(payment_id = %payment_id, error = %err, "failed to compute paid resource");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "upstream_resource_compute_failed",
                    "message": err
                })),
            )
                .into_response();
        }
    };

    let encrypted = match state.cipher.encrypt(&payload_bytes, &payment_id) {
        Ok(enc) => enc,
        Err(err) => {
            let _ = state.db.release_reservation(&payment_id).await;
            error!(payment_id = %payment_id, error = %err, "payload encryption failed");
            return internal_error_response("Failed to encrypt payload");
        }
    };
    let payload_sha256 = encrypted.sha256_hex.clone();

    let new_receipt = NewPendingReceipt {
        payment_id: payment_id.clone(),
        payer_address: auth.from.clone(),
        recipient_address: auth.to.clone(),
        network: STELLAR_TESTNET_NETWORK.to_string(),
        asset_contract: auth.contract_id.clone(),
        amount_stroops: state.config.price_stroops,
        request_fingerprint: request_fingerprint.clone(),
        auth_nonce: auth.nonce,
        signature_expiration_ledger: i64::from(auth.signature_expiration_ledger),
        auth_entry_fingerprint: auth.auth_entry_fingerprint.clone(),
        auth_intent_fingerprint: auth.auth_intent_fingerprint.clone(),
        start_ledger,
        execution_mode: ExecutionMode::ComputeBeforeSettle.as_str().to_string(),
        compute_units: effective_compute_units as i32,
        compute_count: 1,
        payload_ready: true,
        payload_ciphertext: Some(encrypted.ciphertext),
        payload_nonce: Some(encrypted.nonce.to_vec()),
        payload_sha256: payload_sha256.clone(),
        request_body_ciphertext: None,
        request_body_nonce: None,
        request_body_sha256: None,
        retention_seconds: state.config.payload_retention_seconds,
    };

    let created_receipt = match state.db.lock_pending_receipt(&new_receipt).await {
        Ok(LockReceiptResult::Created(rec)) => rec,
        Ok(LockReceiptResult::Existing(rec)) => {
            let _ = state.db.release_reservation(&payment_id).await;
            return existing_receipt_response(rec);
        }
        Err(DbError::RequestConflict { payment_id }) => {
            let _ = state.db.release_reservation(&payment_id).await;
            if let Ok(Some(rec)) = state.db.get_receipt(&payment_id).await {
                return idempotency_key_reuse_response(
                    &payment_id,
                    &rec.status,
                    &rec.request_fingerprint,
                    &request_fingerprint,
                );
            }
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "request_conflict",
                    "payment_id": payment_id,
                    "do_not_repay": true
                })),
            )
                .into_response();
        }
        Err(DbError::DuplicateAuthorization(detail)) => {
            let _ = state.db.release_reservation(&payment_id).await;
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "duplicate_authorization",
                    "do_not_repay": true,
                    "message": format!("payment authorization already locked: {detail}")
                })),
            )
                .into_response();
        }
        Err(err) => {
            let _ = state.db.release_reservation(&payment_id).await;
            error!(payment_id = %payment_id, error = %err, "failed to lock pending receipt");
            return internal_error_response("Failed to persist pending payment receipt");
        }
    };
    let _ = state.db.mark_reservation_claimed(&payment_id).await;

    // 6. Forward POST /settle to FACILITATOR_URL, propagating x-encore-drop-settle-reply if set.
    let settle_req = SettleRequest {
        x402_version: payment_payload.x402_version,
        payment_payload,
        payment_requirements: requirements.clone(),
    };

    let drop_header_val = if state.config.allow_demo_fault_header {
        headers
            .get(HeaderName::from_static(DROP_SETTLE_REPLY_HEADER))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
    } else {
        None
    };

    let settle_url = format!("{}/settle", state.config.facilitator_url);
    let mut req_builder = state.http.post(&settle_url).json(&settle_req);
    if let Some(ref flag) = drop_header_val {
        req_builder = req_builder.header(DROP_SETTLE_REPLY_HEADER, flag);
    }

    match req_builder.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<SettleResponse>().await {
            Ok(settle_resp) if settle_resp.success => {
                let tx_hash = settle_resp
                    .transaction
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let Some(tx_hash) = tx_hash else {
                    warn!(
                        payment_id = %payment_id,
                        "facilitator /settle returned success=true without transaction hash"
                    );
                    return transition_unknown_and_respond(
                        state,
                        &created_receipt,
                        "facilitator returned success=true without transaction hash",
                    )
                    .await;
                };

                // Confirm exact settled ledger from Stellar RPC (never fabricate start_ledger).
                let settled_ledger = fetch_confirmed_ledger(&state.rpc, tx_hash).await;
                let Some(settled_ledger) = settled_ledger else {
                    warn!(
                        payment_id = %payment_id,
                        "RPC has not indexed confirmed ledger yet; deferring to reconciler"
                    );
                    return transition_unknown_and_respond(
                        state,
                        &created_receipt,
                        "settlement reported by facilitator; awaiting RPC ledger confirmation",
                    )
                    .await;
                };

                match state
                    .db
                    .mark_paid_atomic(
                        &payment_id,
                        STELLAR_TESTNET_NETWORK,
                        tx_hash,
                        settled_ledger,
                        0,
                    )
                    .await
                {
                    Ok(true) => {
                        let _ = state.db.complete_reservation(&payment_id).await;
                        info!(
                            payment_id = %payment_id,
                            settled_ledger,
                            "payment settled and marked paid"
                        );
                        paid_payload_response(
                            &payment_id,
                            &payload_sha256,
                            payload_bytes,
                            &settle_resp,
                        )
                    }
                    Ok(false) => {
                        // Already transitioned (e.g. concurrent reconciler); guide caller safely.
                        match state.db.get_receipt(&payment_id).await {
                            Ok(Some(rec)) => existing_receipt_response(rec),
                            _ => (
                                StatusCode::CONFLICT,
                                Json(json!({
                                    "error": "receipt_state_changed",
                                    "payment_id": payment_id,
                                    "message": "Receipt state changed concurrently; check /api/receipts/{payment_id}."
                                })),
                            )
                                .into_response(),
                        }
                    }
                    Err(DbError::DuplicateAuthorization(detail)) => (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "duplicate_settlement",
                            "payment_id": payment_id,
                            "message": format!("transaction already credited: {detail}")
                        })),
                    )
                        .into_response(),
                    Err(err) => {
                        error!(
                            payment_id = %payment_id,
                            error = %err,
                            "mark_paid_atomic failed after settlement"
                        );
                        transition_unknown_and_respond(
                            state,
                            &created_receipt,
                            "database error recording settlement",
                        )
                        .await
                    }
                }
            }
            Ok(settle_resp) => {
                let reason = settle_resp
                    .error_message
                    .or(settle_resp.error_reason)
                    .unwrap_or_else(|| "facilitator /settle returned success=false".to_string());
                warn!(
                    payment_id = %payment_id,
                    reason = %reason,
                    "facilitator /settle returned success=false; transitioning to unknown_do_not_repay"
                );
                // Always return 202 Accepted (do-not-repay, digest-only) once /settle was invoked
                // so clients never double-pay while the RPC reconciler verifies on-chain finality.
                transition_unknown_and_respond(state, &created_receipt, &reason).await
            }
            Err(err) => {
                warn!(
                    payment_id = %payment_id,
                    error = %err,
                    "failed to decode facilitator /settle JSON response"
                );
                transition_unknown_and_respond(
                    state,
                    &created_receipt,
                    &format!("malformed facilitator /settle response: {err}"),
                )
                .await
            }
        },
        Ok(resp) => {
            let status_code = resp.status().as_u16();
            warn!(
                payment_id = %payment_id,
                status = status_code,
                "facilitator /settle returned non-2xx status"
            );
            let note = format!("facilitator /settle returned HTTP {status_code}");
            transition_unknown_and_respond(state, &created_receipt, &note).await
        }
        Err(err) => {
            warn!(
                payment_id = %payment_id,
                error = %err,
                "facilitator /settle transport error or timeout"
            );
            let note = format!("facilitator /settle transport error: {err}");
            transition_unknown_and_respond(state, &created_receipt, &note).await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn settle_before_compute_flow<F, Fut>(
    state: &SellerState,
    payment_id: String,
    auth: VerifiedTransferAuth,
    payment_payload: PaymentPayload,
    requirements: PaymentRequirements,
    headers: &HeaderMap,
    request_fingerprint: String,
    request_body: Vec<u8>,
    start_ledger: i64,
    effective_compute_units: u64,
    spec: PaidEndpointSpec,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let request_body_aad = format!("request_body:{payment_id}");
    let encrypted_body = match state.cipher.encrypt(&request_body, &request_body_aad) {
        Ok(enc) => enc,
        Err(err) => {
            let _ = state.db.release_reservation(&payment_id).await;
            error!(payment_id = %payment_id, error = %err, "request body encryption failed");
            return internal_error_response("Failed to encrypt paid request body");
        }
    };
    let request_body_sha256 = compute_sha256_hex(&request_body);

    let new_receipt = NewPendingReceipt {
        payment_id: payment_id.clone(),
        payer_address: auth.from.clone(),
        recipient_address: auth.to.clone(),
        network: STELLAR_TESTNET_NETWORK.to_string(),
        asset_contract: auth.contract_id.clone(),
        amount_stroops: state.config.price_stroops,
        request_fingerprint: request_fingerprint.clone(),
        auth_nonce: auth.nonce,
        signature_expiration_ledger: i64::from(auth.signature_expiration_ledger),
        auth_entry_fingerprint: auth.auth_entry_fingerprint.clone(),
        auth_intent_fingerprint: auth.auth_intent_fingerprint.clone(),
        start_ledger,
        execution_mode: ExecutionMode::SettleBeforeCompute.as_str().to_string(),
        compute_units: effective_compute_units as i32,
        compute_count: 0,
        payload_ready: false,
        payload_ciphertext: None,
        payload_nonce: None,
        payload_sha256: String::new(),
        request_body_ciphertext: Some(encrypted_body.ciphertext),
        request_body_nonce: Some(encrypted_body.nonce.to_vec()),
        request_body_sha256: Some(request_body_sha256),
        retention_seconds: state.config.payload_retention_seconds,
    };

    let created_receipt = match state.db.lock_pending_receipt(&new_receipt).await {
        Ok(LockReceiptResult::Created(rec)) => rec,
        Ok(LockReceiptResult::Existing(rec)) => {
            let _ = state.db.release_reservation(&payment_id).await;
            if !fingerprint_matches(&rec.request_fingerprint, &request_fingerprint, None)
                || rec.payer_address != auth.from
            {
                return idempotency_key_reuse_response(
                    &payment_id,
                    &rec.status,
                    &rec.request_fingerprint,
                    &request_fingerprint,
                );
            }
            return existing_paid_request_response(state, rec, spec, headers, compute_payload)
                .await;
        }
        Err(DbError::RequestConflict { payment_id }) => {
            let _ = state.db.release_reservation(&payment_id).await;
            if let Ok(Some(rec)) = state.db.get_receipt(&payment_id).await
                && rec.payer_address == auth.from
            {
                return idempotency_key_reuse_response(
                    &payment_id,
                    &rec.status,
                    &rec.request_fingerprint,
                    &request_fingerprint,
                );
            }
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "request_conflict",
                    "payment_id": payment_id,
                    "do_not_repay": true
                })),
            )
                .into_response();
        }
        Err(DbError::DuplicateAuthorization(detail)) => {
            let _ = state.db.release_reservation(&payment_id).await;
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "duplicate_authorization",
                    "do_not_repay": true,
                    "message": format!("payment authorization already locked: {detail}")
                })),
            )
                .into_response();
        }
        Err(err) => {
            let _ = state.db.release_reservation(&payment_id).await;
            error!(payment_id = %payment_id, error = %err, "failed to lock pending receipt");
            return internal_error_response("Failed to persist pending payment receipt");
        }
    };
    let _ = state.db.mark_reservation_claimed(&payment_id).await;

    let settle_req = SettleRequest {
        x402_version: payment_payload.x402_version,
        payment_payload,
        payment_requirements: requirements.clone(),
    };
    let drop_header_val = if state.config.allow_demo_fault_header {
        headers
            .get(HeaderName::from_static(DROP_SETTLE_REPLY_HEADER))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
    } else {
        None
    };
    let settle_url = format!("{}/settle", state.config.facilitator_url);
    let mut req_builder = state.http.post(&settle_url).json(&settle_req);
    if let Some(ref flag) = drop_header_val {
        req_builder = req_builder.header(DROP_SETTLE_REPLY_HEADER, flag);
    }

    match req_builder.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<SettleResponse>().await {
            Ok(settle_resp) if settle_resp.success => {
                let tx_hash = settle_resp
                    .transaction
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(tx_hash) = tx_hash else {
                    return transition_unknown_and_respond(
                        state,
                        &created_receipt,
                        "facilitator returned success=true without transaction hash",
                    )
                    .await;
                };
                let settled_ledger = fetch_confirmed_ledger(&state.rpc, tx_hash).await;
                let Some(settled_ledger) = settled_ledger else {
                    return transition_unknown_and_respond(
                        state,
                        &created_receipt,
                        "settlement reported by facilitator; awaiting RPC ledger confirmation",
                    )
                    .await;
                };

                match state
                    .db
                    .mark_paid_pending_execution(
                        &payment_id,
                        STELLAR_TESTNET_NETWORK,
                        tx_hash,
                        settled_ledger,
                        0,
                    )
                    .await
                {
                    Ok(true) => {
                        info!(
                            payment_id = %payment_id,
                            settled_ledger,
                            "payment settled; executing paid job exactly once"
                        );
                        execute_settled_job(
                            state,
                            &payment_id,
                            &request_fingerprint,
                            &request_body,
                            Some(&settle_resp),
                            compute_payload,
                        )
                        .await
                    }
                    Ok(false) => match state.db.get_receipt(&payment_id).await {
                        Ok(Some(rec)) => {
                            existing_paid_request_response(
                                state,
                                rec,
                                spec,
                                headers,
                                compute_payload,
                            )
                            .await
                        }
                        _ => (
                            StatusCode::CONFLICT,
                            Json(json!({
                                "error": "receipt_state_changed",
                                "do_not_repay": true,
                                "payment_id": payment_id,
                                "message": "Receipt state changed concurrently; check /api/receipts/{payment_id}."
                            })),
                        )
                            .into_response(),
                    },
                    Err(DbError::DuplicateAuthorization(detail)) => (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "duplicate_settlement",
                            "do_not_repay": true,
                            "payment_id": payment_id,
                            "message": format!("transaction already credited: {detail}")
                        })),
                    )
                        .into_response(),
                    Err(err) => {
                        error!(
                            payment_id = %payment_id,
                            error = %err,
                            "mark_paid_pending_execution failed after settlement"
                        );
                        transition_unknown_and_respond(
                            state,
                            &created_receipt,
                            "database error recording settlement",
                        )
                        .await
                    }
                }
            }
            Ok(settle_resp) => {
                let reason = settle_resp
                    .error_message
                    .or(settle_resp.error_reason)
                    .unwrap_or_else(|| "facilitator /settle returned success=false".to_string());
                transition_unknown_and_respond(state, &created_receipt, &reason).await
            }
            Err(err) => {
                transition_unknown_and_respond(
                    state,
                    &created_receipt,
                    &format!("malformed facilitator /settle response: {err}"),
                )
                .await
            }
        },
        Ok(resp) => {
            let note = format!(
                "facilitator /settle returned HTTP {}",
                resp.status().as_u16()
            );
            transition_unknown_and_respond(state, &created_receipt, &note).await
        }
        Err(err) => {
            let note = format!("facilitator /settle transport error: {err}");
            transition_unknown_and_respond(state, &created_receipt, &note).await
        }
    }
}

async fn execute_settled_job<F, Fut>(
    state: &SellerState,
    payment_id: &str,
    request_fingerprint: &str,
    request_body: &[u8],
    settle_resp: Option<&SettleResponse>,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let result_bytes = match compute_payload(PaidComputeInput {
        rpc: state.rpc.clone(),
        payment_id: payment_id.to_string(),
        request_fingerprint: request_fingerprint.to_string(),
        request_body: request_body.to_vec(),
    })
    .await
    {
        Ok(bytes) => bytes,
        Err(err) => {
            let _ = state.db.fail_paid_execution(payment_id, &err).await;
            let _ = state.db.complete_reservation(payment_id).await;
            return paid_upstream_failed_response(payment_id, &err);
        }
    };

    let encrypted = match state.cipher.encrypt(&result_bytes, payment_id) {
        Ok(enc) => enc,
        Err(err) => {
            let reason = format!("failed to encrypt job result: {err}");
            let _ = state.db.fail_paid_execution(payment_id, &reason).await;
            let _ = state.db.complete_reservation(payment_id).await;
            return paid_upstream_failed_response(payment_id, &reason);
        }
    };

    match state
        .db
        .complete_paid_execution(
            payment_id,
            &encrypted.ciphertext,
            &encrypted.nonce,
            &encrypted.sha256_hex,
        )
        .await
    {
        Ok(true) => {
            let _ = state.db.complete_reservation(payment_id).await;
            paid_execution_response(payment_id, &encrypted.sha256_hex, result_bytes, settle_resp)
        }
        Ok(false) => match state.db.get_receipt(payment_id).await {
            Ok(Some(rec)) => replay_paid_receipt_response(state, &rec).await,
            _ => execution_pending_response(payment_id),
        },
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "failed to store executed job result");
            execution_pending_response(payment_id)
        }
    }
}

async fn existing_paid_request_response<F, Fut>(
    state: &SellerState,
    rec: ReceiptRecord,
    spec: PaidEndpointSpec,
    headers: &HeaderMap,
    compute_payload: F,
) -> Response<Body>
where
    F: FnOnce(PaidComputeInput) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let _ = headers;
    if spec.execution_mode == ExecutionMode::ComputeBeforeSettle {
        return existing_receipt_response(rec);
    }

    match rec.status.as_str() {
        "paid" => {
            if !rec.payload_ready {
                return execution_pending_response(&rec.payment_id);
            }
            replay_paid_receipt_response(state, &rec).await
        }
        "paid_upstream_failed" => {
            let request_body = match decrypt_receipt_request_body(state, &rec) {
                Ok(body) => body,
                Err(err) => {
                    error!(payment_id = %rec.payment_id, error = %err, "failed to decrypt request body for execution retry");
                    return internal_error_response("Failed to decrypt stored request body");
                }
            };
            match state.db.claim_paid_execution_retry(&rec.payment_id).await {
                Ok(true) => {
                    info!(payment_id = %rec.payment_id, "retrying paid execution without repayment");
                    execute_settled_job(
                        state,
                        &rec.payment_id,
                        &rec.request_fingerprint,
                        &request_body,
                        None,
                        compute_payload,
                    )
                    .await
                }
                Ok(false) => match state.db.get_receipt(&rec.payment_id).await {
                    Ok(Some(updated)) if updated.status == ReceiptStatus::Paid.as_str() => {
                        replay_paid_receipt_response(state, &updated).await
                    }
                    _ => execution_pending_response(&rec.payment_id),
                },
                Err(err) => {
                    error!(payment_id = %rec.payment_id, error = %err, "failed to claim execution retry");
                    internal_error_response("Failed to claim paid execution retry")
                }
            }
        }
        "paid_pending_execution" => execution_pending_response(&rec.payment_id),
        _ => existing_receipt_response(rec),
    }
}

fn decrypt_receipt_request_body(
    state: &SellerState,
    rec: &ReceiptRecord,
) -> Result<Vec<u8>, String> {
    let ciphertext = rec
        .request_body_ciphertext
        .as_deref()
        .ok_or_else(|| "missing encrypted request body".to_string())?;
    let nonce = rec
        .request_body_nonce
        .as_deref()
        .ok_or_else(|| "missing request body nonce".to_string())?;
    let aad = format!("request_body:{}", rec.payment_id);
    let body = state
        .cipher
        .decrypt(ciphertext, nonce, &aad)
        .map_err(|err| err.to_string())?;
    if let Some(expected) = rec.request_body_sha256.as_deref()
        && compute_sha256_hex(&body) != expected
    {
        return Err("request body digest mismatch".to_string());
    }
    Ok(body)
}

async fn replay_paid_receipt_response(state: &SellerState, rec: &ReceiptRecord) -> Response<Body> {
    if rec.status != ReceiptStatus::Paid.as_str() || !rec.payload_ready {
        return execution_pending_response(&rec.payment_id);
    }
    if rec.payload_expires_at <= Utc::now() {
        return payload_purged_response(rec);
    }
    let (Some(ciphertext), Some(nonce)) = (&rec.payload_ciphertext, &rec.payload_nonce) else {
        return payload_purged_response(rec);
    };
    let plaintext = match state.cipher.decrypt(ciphertext, nonce, &rec.payment_id) {
        Ok(bytes) => bytes,
        Err(err) => {
            error!(payment_id = %rec.payment_id, error = %err, "stored payload decryption failed");
            return internal_error_response("Failed to decrypt stored payload");
        }
    };
    if compute_sha256_hex(&plaintext) != rec.payload_sha256 {
        error!(payment_id = %rec.payment_id, "stored payload digest mismatch");
        return internal_error_response("Stored payload integrity verification failed");
    }
    let mut resp = Response::new(Body::from(plaintext));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Ok(value) = HeaderValue::from_str(&rec.payment_id) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_PAYMENT_ID_HEADER), value);
    }
    if let Ok(value) = HeaderValue::from_str(&rec.payload_sha256) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_DIGEST_HEADER), value);
    }
    resp.headers_mut()
        .insert(ENCORE_REPLAY_HEADER, HeaderValue::from_static("true"));
    resp
}

fn paid_execution_response(
    payment_id: &str,
    payload_sha256: &str,
    payload_bytes: Vec<u8>,
    settle_resp: Option<&SettleResponse>,
) -> Response<Body> {
    let mut resp = Response::new(Body::from(payload_bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(settle_resp) = settle_resp
        && let Ok(encoded) = serde_json::to_vec(settle_resp)
        && let Ok(value) = HeaderValue::from_str(&BASE64_STANDARD.encode(encoded))
    {
        resp.headers_mut()
            .insert(HeaderName::from_static(PAYMENT_RESPONSE_HEADER), value);
    }
    if let Ok(value) = HeaderValue::from_str(payment_id) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_PAYMENT_ID_HEADER), value);
    }
    if let Ok(value) = HeaderValue::from_str(payload_sha256) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_DIGEST_HEADER), value);
    }
    resp
}

fn execution_pending_response(payment_id: &str) -> Response<Body> {
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "error": "execution_pending",
            "status": "paid_pending_execution",
            "payment_id": payment_id,
            "paid": true,
            "do_not_repay": true,
            "message": "Payment is settled and execution is pending. Do not repay; replay the identical request or wait for the reconciler."
        })),
    )
        .into_response()
}

fn paid_upstream_failed_response(payment_id: &str, reason: &str) -> Response<Body> {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": "paid_upstream_failed",
            "status": "paid_upstream_failed",
            "payment_id": payment_id,
            "paid": true,
            "do_not_repay": true,
            "retryable": true,
            "message": "Payment settled but upstream execution failed. Do not repay; replay the identical request with the same idempotency key to retry execution without a second settlement.",
            "last_error": reason
        })),
    )
        .into_response()
}

fn idempotency_key_reuse_response(
    payment_id: &str,
    status: &str,
    stored_request_fingerprint: &str,
    request_fingerprint: &str,
) -> Response<Body> {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": "idempotency_key_reuse",
            "status": status,
            "payment_id": payment_id,
            "do_not_repay": true,
            "body_mismatch": true,
            "stored_request_fingerprint": stored_request_fingerprint,
            "request_fingerprint": request_fingerprint,
            "message": "Idempotency key was already used with a different request fingerprint (body, content-type, query, or payer differs). Use a new payment key; do not repay this one."
        })),
    )
        .into_response()
}

pub async fn get_receipt(
    State(state): State<SellerState>,
    Path(payment_id): Path<String>,
) -> Response<Body> {
    match state.db.get_receipt(&payment_id).await {
        Ok(Some(rec)) => (StatusCode::OK, Json(receipt_to_public_response(rec))).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "receipt_not_found",
                "payment_id": payment_id
            })),
        )
            .into_response(),
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "failed to load receipt");
            internal_error_response("Failed to load receipt")
        }
    }
}

pub async fn auth_challenge(
    State(state): State<SellerState>,
    Json(req): Json<AuthChallengeRequest>,
) -> Response<Body> {
    let wallet_address = match validate_stellar_g_address(&req.wallet_address) {
        Ok(addr) => addr,
        Err(reason) => {
            return bad_request_response("invalid_wallet_address", reason);
        }
    };

    let record = match state
        .db
        .create_tenant_auth_challenge(
            &wallet_address,
            &state.config.domain,
            TENANT_AUTH_CHALLENGE_TTL_SECONDS,
        )
        .await
    {
        Ok(rec) => rec,
        Err(err) => {
            error!(error = %err, "failed to create tenant auth challenge");
            return internal_error_response("Failed to create authentication challenge");
        }
    };

    let expires_at_unix = record.expires_at.timestamp();
    let message = canonical_siws_message(
        &record.domain,
        &record.wallet_address,
        &record.nonce,
        expires_at_unix,
    );

    let mut resp = (
        StatusCode::OK,
        Json(AuthChallengeResponse {
            nonce: record.nonce,
            wallet_address: record.wallet_address,
            domain: record.domain,
            expires_at_unix,
            message,
        }),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn auth_verify(
    State(state): State<SellerState>,
    Json(req): Json<AuthVerifyRequest>,
) -> Response<Body> {
    let wallet_address = match validate_stellar_g_address(&req.wallet_address) {
        Ok(addr) => addr,
        Err(reason) => {
            return bad_request_response("invalid_wallet_address", reason);
        }
    };

    let nonce = req.nonce.trim();
    if nonce.is_empty() || nonce.len() > 128 || nonce.chars().any(|c| c.is_control()) {
        return bad_request_response(
            "invalid_nonce",
            "nonce must be a non-empty printable string",
        );
    }

    if req.signature_b64.trim().is_empty() {
        return bad_request_response("invalid_signature", "signature_b64 must not be empty");
    }

    let provider_raw = req
        .wallet_provider
        .as_deref()
        .unwrap_or("other")
        .trim()
        .to_ascii_lowercase();
    let wallet_provider = match provider_raw.as_str() {
        "freighter" => "freighter",
        "albedo" => "albedo",
        "xbull" => "xbull",
        "lobstr" => "lobstr",
        "rabet" => "rabet",
        "hana" => "hana",
        "other" => "other",
        _ => {
            return bad_request_response(
                "invalid_wallet_provider",
                "wallet_provider must be one of: freighter, albedo, xbull, lobstr, rabet, hana, other",
            );
        }
    };

    let challenge = match state
        .db
        .consume_tenant_auth_challenge(nonce, &wallet_address, &state.config.domain)
        .await
    {
        Ok(rec) => rec,
        Err(DbError::ChallengeInvalid(_)) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "challenge_invalid",
                    "message": "Sign-in challenge is invalid, expired, or already used"
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(error = %err, "failed to consume tenant auth challenge");
            return internal_error_response("Failed to verify sign-in challenge");
        }
    };

    if let Err(err) = verify_siws_signature(
        &challenge.domain,
        &challenge.wallet_address,
        &challenge.nonce,
        challenge.expires_at.timestamp(),
        &req.signature_b64,
        Utc::now().timestamp(),
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "invalid_signature",
                "message": err.to_string()
            })),
        )
            .into_response();
    }

    let tenant = match state
        .db
        .upsert_tenant(
            &wallet_address,
            wallet_provider,
            &state.config.seller_pay_to,
            state.config.payload_retention_seconds,
        )
        .await
    {
        Ok(rec) => rec,
        Err(err) => {
            error!(error = %err, "failed to upsert tenant after SIWS verification");
            return internal_error_response("Failed to create tenant workspace");
        }
    };

    authenticated_tenant_response(&state, tenant)
}

pub async fn auth_guest(
    State(state): State<SellerState>,
    extensions: Extensions,
    headers: HeaderMap,
    body: Option<Json<AuthGuestRequest>>,
) -> Response<Body> {
    let peer = extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let client_ip = extract_client_ip_with_peer(&headers, peer);
    if let Err(retry_after_seconds) = state.auth_guest_limiter.check_and_record(&client_ip) {
        return rate_limit_exceeded_response("/api/auth/guest", retry_after_seconds);
    }

    let custom_label = match body.and_then(|Json(req)| req.label) {
        Some(raw) if !raw.trim().is_empty() => match validate_printable_label(&raw, "label") {
            Ok(valid) => Some(valid),
            Err(reason) => return bad_request_response("invalid_label", &reason),
        },
        _ => None,
    };

    let guest_wallet = generate_ephemeral_guest_wallet();
    let mut tenant = match state
        .db
        .upsert_tenant(
            &guest_wallet,
            "guest_testnet",
            &state.config.seller_pay_to,
            state.config.payload_retention_seconds,
        )
        .await
    {
        Ok(rec) => rec,
        Err(err) => {
            error!(error = %err, "failed to create guest tenant");
            return internal_error_response("Failed to provision guest tenant workspace");
        }
    };

    let workspace_label = custom_label.unwrap_or_else(|| "Demo User".to_string());
    match state
        .db
        .update_tenant_settings(&tenant.tenant_id, Some(&workspace_label), None, None)
        .await
    {
        Ok(Some(updated)) => tenant = updated,
        Ok(None) => {}
        Err(err) => {
            warn!(tenant_id = %tenant.tenant_id, error = %err, "failed to apply demo user label");
        }
    }

    authenticated_tenant_response(&state, tenant)
}

pub async fn auth_me(State(state): State<SellerState>, headers: HeaderMap) -> Response<Body> {
    let auth = match resolve_cookie_or_api_key_tenant(&state, &headers).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            let mut resp = (
                StatusCode::OK,
                Json(json!({
                    "authenticated": false,
                    "tenant": Value::Null
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return resp;
        }
        Err(err) => {
            error!(error = %err, "database error loading session tenant");
            return internal_error_response("Failed to load authenticated tenant");
        }
    };

    let stats = match state.db.get_tenant_stats(&auth.tenant.tenant_id).await {
        Ok(s) => s,
        Err(err) => {
            error!(tenant_id = %auth.tenant.tenant_id, error = %err, "failed to load tenant stats");
            return internal_error_response("Failed to load tenant workspace statistics");
        }
    };

    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "authenticated": true,
            "auth_method": auth.auth_method.as_str(),
            "tenant": tenant_to_public_response(auth.tenant),
            "stats": {
                "total_receipts": stats.total_receipts,
                "paid_receipts": stats.paid_receipts,
                "locked_receipts": stats.locked_receipts,
                "active_api_keys": stats.active_api_keys
            }
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn auth_logout(State(state): State<SellerState>) -> Response<Body> {
    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "authenticated": false
        })),
    )
        .into_response();
    let clear_cookie = build_logout_cookie(&state.config.domain);
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn tenant_receipts(
    State(state): State<SellerState>,
    headers: HeaderMap,
) -> Response<Body> {
    let auth = match require_cookie_or_api_key_tenant(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let tenant = auth.tenant;

    let receipts = match state.db.list_tenant_receipts(&tenant.tenant_id, 100).await {
        Ok(rows) => rows,
        Err(err) => {
            error!(tenant_id = %tenant.tenant_id, error = %err, "failed to list tenant receipts");
            return internal_error_response("Failed to load tenant receipt ledger");
        }
    };

    let public_receipts: Vec<PublicReceiptResponse> = receipts
        .into_iter()
        .map(receipt_to_public_response)
        .collect();

    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "tenant_id": tenant.tenant_id,
            "receipts": public_receipts
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn tenant_update_settings(
    State(state): State<SellerState>,
    headers: HeaderMap,
    Json(req): Json<UpdateTenantSettingsRequest>,
) -> Response<Body> {
    let auth = match require_cookie_or_api_key_tenant(&state, &headers).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let tenant = auth.tenant;

    let display_name = match req.display_name {
        Some(raw) => match validate_printable_label(&raw, "display_name") {
            Ok(valid) => Some(valid),
            Err(reason) => return bad_request_response("invalid_display_name", &reason),
        },
        None => None,
    };

    let seller_pay_to = match req.seller_pay_to {
        Some(raw) => match validate_stellar_g_address(&raw) {
            Ok(valid) => Some(valid),
            Err(reason) => return bad_request_response("invalid_seller_pay_to", reason),
        },
        None => None,
    };

    if let Some(secs) = req.payload_retention_seconds
        && !(60..=3_600).contains(&secs)
    {
        return bad_request_response(
            "invalid_payload_retention_seconds",
            "payload_retention_seconds must be between 60 and 3600",
        );
    }

    let updated = match state
        .db
        .update_tenant_settings(
            &tenant.tenant_id,
            display_name.as_deref(),
            seller_pay_to.as_deref(),
            req.payload_retention_seconds,
        )
        .await
    {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "unauthorized",
                    "message": "Tenant workspace no longer exists"
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(tenant_id = %tenant.tenant_id, error = %err, "failed to update tenant settings");
            return internal_error_response("Failed to update tenant settings");
        }
    };

    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "tenant": tenant_to_public_response(updated)
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn tenant_list_api_keys(
    State(state): State<SellerState>,
    headers: HeaderMap,
) -> Response<Body> {
    let tenant = match require_authenticated_tenant(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    let keys = match state.db.list_tenant_api_keys(&tenant.tenant_id).await {
        Ok(rows) => rows,
        Err(err) => {
            error!(tenant_id = %tenant.tenant_id, error = %err, "failed to list tenant api keys");
            return internal_error_response("Failed to list API keys");
        }
    };

    let active_count = keys.iter().filter(|k| k.revoked_at.is_none()).count();
    let is_demo = is_demo_wallet_provider(&tenant.wallet_provider);
    let max_keys = max_active_api_keys_for_provider(&tenant.wallet_provider);
    let public_keys: Vec<PublicApiKeyResponse> =
        keys.into_iter().map(api_key_to_public_response).collect();

    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "api_keys": public_keys,
            "is_demo_user": is_demo,
            "active_api_keys": active_count,
            "max_active_api_keys": max_keys
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn tenant_create_api_key(
    State(state): State<SellerState>,
    headers: HeaderMap,
    Json(req): Json<CreateApiKeyRequest>,
) -> Response<Body> {
    let tenant = match require_authenticated_tenant(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    let label = match validate_printable_label(&req.label, "label") {
        Ok(valid) => valid,
        Err(reason) => return bad_request_response("invalid_label", &reason),
    };

    let (plaintext_key, key_prefix, key_hash) = generate_tenant_api_key();

    let created = match state
        .db
        .create_tenant_api_key(&tenant.tenant_id, &label, &key_prefix, &key_hash)
        .await
    {
        Ok(rec) => rec,
        Err(DbError::InvalidState(msg)) => {
            let is_demo = is_demo_wallet_provider(&tenant.wallet_provider);
            let max_keys = max_active_api_keys_for_provider(&tenant.wallet_provider);
            let status = if is_demo {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::CONFLICT
            };
            let err_code = if is_demo {
                "demo_api_key_limit_reached"
            } else {
                "api_key_limit_reached"
            };
            return (
                status,
                Json(json!({
                    "error": err_code,
                    "is_demo_user": is_demo,
                    "max_active_api_keys": max_keys,
                    "message": msg
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(tenant_id = %tenant.tenant_id, error = %err, "failed to create tenant api key");
            return internal_error_response("Failed to create API key");
        }
    };

    let mut resp = (
        StatusCode::CREATED,
        Json(json!({
            "api_key": api_key_to_public_response(created),
            "plaintext_key": plaintext_key
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn tenant_revoke_api_key(
    State(state): State<SellerState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> Response<Body> {
    let tenant = match require_authenticated_tenant(&state, &headers).await {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    let trimmed_key_id = key_id.trim();
    if trimmed_key_id.is_empty() {
        return bad_request_response("invalid_key_id", "key_id must not be empty");
    }

    match state
        .db
        .revoke_tenant_api_key(&tenant.tenant_id, trimmed_key_id)
        .await
    {
        Ok(true) => {
            let mut resp = (
                StatusCode::OK,
                Json(json!({
                    "revoked": true,
                    "key_id": trimmed_key_id
                })),
            )
                .into_response();
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "api_key_not_found",
                "key_id": trimmed_key_id
            })),
        )
            .into_response(),
        Err(err) => {
            error!(
                tenant_id = %tenant.tenant_id,
                key_id = %trimmed_key_id,
                error = %err,
                "failed to revoke tenant api key"
            );
            internal_error_response("Failed to revoke API key")
        }
    }
}

pub async fn create_recovery_challenge(
    State(state): State<SellerState>,
    Json(req): Json<RecoveryChallengeRequest>,
) -> Response<Body> {
    let payment_id = req.payment_id.trim();
    if payment_id.is_empty()
        || payment_id.len() > 128
        || payment_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_payment_id",
                "message": "payment_id must be 1..=128 non-whitespace printable characters"
            })),
        )
            .into_response();
    }

    let receipt = match state.db.get_receipt(payment_id).await {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "receipt_not_found",
                    "payment_id": payment_id
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "database error fetching receipt");
            return internal_error_response("Failed to fetch receipt");
        }
    };

    let record = match state
        .db
        .create_recovery_challenge(
            &receipt.payment_id,
            &receipt.payer_address,
            &state.config.domain,
            RECOVERY_CHALLENGE_TTL_SECONDS,
        )
        .await
    {
        Ok(rec) => rec,
        Err(DbError::NotFound(_)) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "receipt_not_found",
                    "payment_id": payment_id
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "failed to create recovery challenge");
            return internal_error_response("Failed to create recovery challenge");
        }
    };

    let challenge = OwnershipChallenge {
        challenge_nonce: record.challenge_nonce.clone(),
        payment_id: record.payment_id.clone(),
        payer_address: record.payer_address.clone(),
        domain: record.domain.clone(),
        expires_at_unix: record.expires_at.timestamp(),
    };
    let canonical_message = canonical_challenge_message(&challenge);

    (
        StatusCode::OK,
        Json(RecoveryChallengeResponse {
            challenge_nonce: challenge.challenge_nonce,
            payment_id: challenge.payment_id,
            payer_address: challenge.payer_address,
            domain: challenge.domain,
            expires_at_unix: challenge.expires_at_unix,
            canonical_message,
        }),
    )
        .into_response()
}

pub async fn claim_recovery(
    State(state): State<SellerState>,
    Json(req): Json<RecoveryClaimRequest>,
) -> Response<Body> {
    let payment_id = req.payment_id.trim();
    if payment_id.is_empty() || req.challenge_nonce.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_claim_request",
                "message": "payment_id and challenge_nonce are required"
            })),
        )
            .into_response();
    }

    // 1. Look up receipt; if not found -> 404.
    let receipt = match state.db.get_receipt(payment_id).await {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "receipt_not_found",
                    "payment_id": payment_id
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "database error fetching receipt");
            return internal_error_response("Failed to fetch receipt");
        }
    };

    // 2. If receipt is not paid -> 409 Conflict (NEVER reveal payload bytes!).
    if receipt.status != ReceiptStatus::Paid.as_str() {
        let message = if receipt.status == ReceiptStatus::UnknownDoNotRepay.as_str()
            || receipt.status == ReceiptStatus::PendingSettle.as_str()
        {
            UNKNOWN_DO_NOT_REPAY_MESSAGE
        } else {
            "Receipt is not in paid status; encrypted payload remains locked"
        };
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "status": receipt.status,
                "message": message,
                "last_error": receipt.last_error
            })),
        )
            .into_response();
    }

    // 3. Atomically consume single-use challenge bound to (nonce, payment_id, payer, domain).
    let challenge_record = match state
        .db
        .consume_recovery_challenge(
            req.challenge_nonce.trim(),
            &receipt.payment_id,
            &receipt.payer_address,
            &state.config.domain,
        )
        .await
    {
        Ok(rec) => rec,
        Err(DbError::ChallengeInvalid(detail)) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "challenge_invalid",
                    "message": format!("Recovery challenge is invalid, expired, or already used ({detail})")
                })),
            )
                .into_response();
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "failed to consume recovery challenge");
            return internal_error_response("Failed to verify recovery challenge");
        }
    };

    // 4. Verify Ed25519 signature over OwnershipChallenge (NOT a new transfer signature).
    let challenge = OwnershipChallenge {
        challenge_nonce: challenge_record.challenge_nonce,
        payment_id: challenge_record.payment_id,
        payer_address: challenge_record.payer_address,
        domain: challenge_record.domain,
        expires_at_unix: challenge_record.expires_at.timestamp(),
    };
    let now_unix = Utc::now().timestamp();
    if let Err(err) = verify_challenge_signature(&challenge, &req.signature_b64, now_unix) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "invalid_ownership_signature",
                "message": err.to_string()
            })),
        )
            .into_response();
    }

    // 5. Check encrypted payload is still retained and unexpired (return 410 Gone with receipt proof if expired/purged).
    let is_expired = receipt.payload_expires_at <= Utc::now();
    let (Some(ciphertext), Some(nonce)) = (&receipt.payload_ciphertext, &receipt.payload_nonce)
    else {
        return payload_purged_response(&receipt);
    };
    if is_expired {
        return payload_purged_response(&receipt);
    }

    // 6. Decrypt payload, verify SHA-256 digest, increment recovery_count, and return 200 OK.
    let plaintext = match state.cipher.decrypt(ciphertext, nonce, &receipt.payment_id) {
        Ok(bytes) => bytes,
        Err(err) => {
            error!(payment_id = %receipt.payment_id, error = %err, "payload decryption failed");
            return internal_error_response("Failed to decrypt stored payload");
        }
    };

    let computed_digest = compute_sha256_hex(&plaintext);
    if computed_digest != receipt.payload_sha256 {
        error!(
            payment_id = %receipt.payment_id,
            "decrypted payload digest mismatch"
        );
        return internal_error_response("Stored payload integrity verification failed");
    }

    let payload_json: Value = match serde_json::from_slice(&plaintext) {
        Ok(val) => val,
        Err(err) => {
            error!(payment_id = %receipt.payment_id, error = %err, "stored payload is not valid JSON");
            return internal_error_response("Stored payload JSON decoding failed");
        }
    };

    let updated = match state.db.increment_recovery_count(&receipt.payment_id).await {
        Ok(rec) => rec,
        Err(err) => {
            error!(payment_id = %receipt.payment_id, error = %err, "failed to increment recovery_count");
            return internal_error_response("Failed to update recovery counter");
        }
    };

    info!(
        payment_id = %updated.payment_id,
        recovery_count = updated.recovery_count,
        compute_count = updated.compute_count,
        "recovered paid payload via ownership challenge"
    );

    let payload_raw = String::from_utf8_lossy(&plaintext).into_owned();

    (
        StatusCode::OK,
        Json(json!({
            "payment_id": updated.payment_id,
            "status": "paid",
            "payload_sha256": updated.payload_sha256,
            "digest_verified": true,
            "settled_tx_hash": updated.settled_tx_hash,
            "settled_ledger": updated.settled_ledger,
            "compute_count": updated.compute_count,
            "recovery_count": updated.recovery_count,
            "payload_raw": payload_raw,
            "payload": payload_json
        })),
    )
        .into_response()
}

fn extract_idempotency_key(headers: &HeaderMap) -> Result<String, (&'static str, &'static str)> {
    let payment_id = headers
        .get(HeaderName::from_static(PAYMENT_ID_HEADER))
        .map(|raw| {
            raw.to_str()
                .map_err(|_| ("invalid_payment_id", "X-Payment-Id must be valid UTF-8"))
                .map(str::trim)
        })
        .transpose()?
        .filter(|value| !value.is_empty());
    let idempotency_key = headers
        .get(HeaderName::from_static(IDEMPOTENCY_KEY_HEADER))
        .map(|raw| {
            raw.to_str()
                .map_err(|_| {
                    (
                        "invalid_idempotency_key",
                        "Idempotency-Key must be valid UTF-8",
                    )
                })
                .map(str::trim)
        })
        .transpose()?
        .filter(|value| !value.is_empty());

    let key = match (payment_id, idempotency_key) {
        (Some(payment_id), Some(idempotency_key)) => {
            if payment_id != idempotency_key {
                return Err((
                    "idempotency_key_mismatch",
                    "X-Payment-Id and Idempotency-Key headers are both present and must match",
                ));
            }
            payment_id
        }
        (Some(payment_id), None) => payment_id,
        (None, Some(idempotency_key)) => idempotency_key,
        (None, None) => {
            return Err((
                "invalid_payment_id",
                "X-Payment-Id or Idempotency-Key header is required for paid requests",
            ));
        }
    };
    if key.is_empty() {
        return Err((
            "invalid_payment_id",
            "Idempotency key header must not be empty",
        ));
    }
    if key.len() > 128 || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err((
            "invalid_payment_id",
            "Idempotency key must be 1..=128 non-whitespace printable characters",
        ));
    }
    Ok(key.to_string())
}

#[cfg(test)]
fn extract_payment_id(headers: &HeaderMap) -> Result<String, &'static str> {
    extract_idempotency_key(headers).map_err(|(_, message)| message)
}

async fn fetch_confirmed_ledger(rpc: &StellarRpcClient, tx_hash: &str) -> Option<i64> {
    for attempt in 0..2 {
        if let Ok(tx_info) = rpc.get_transaction(tx_hash).await
            && tx_info.status == "SUCCESS"
            && let Some(ledger) = tx_info.ledger
        {
            return Some(i64::from(ledger));
        }
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }
    None
}

fn payload_purged_response(receipt: &ReceiptRecord) -> Response<Body> {
    (
        StatusCode::GONE,
        Json(json!({
            "error": "payload_purged_after_retention",
            "message": "Encrypted payload was purged after the retention window; settlement proof remains valid without re-charging.",
            "payment_id": receipt.payment_id,
            "status": receipt.status,
            "payload_sha256": receipt.payload_sha256,
            "settled_tx_hash": receipt.settled_tx_hash,
            "settled_ledger": receipt.settled_ledger,
            "payload_expires_at": receipt.payload_expires_at
        })),
    )
        .into_response()
}

fn decode_payment_signature(raw_b64: &str) -> Result<PaymentPayload, String> {
    let bytes = BASE64_STANDARD
        .decode(raw_b64)
        .map_err(|_| "PAYMENT-SIGNATURE is not valid base64".to_string())?;
    serde_json::from_slice::<PaymentPayload>(&bytes)
        .map_err(|_| "PAYMENT-SIGNATURE payload is not valid x402 PaymentPayload JSON".to_string())
}

fn payment_required_response(
    resource: &ResourceInfo,
    requirements: &PaymentRequirements,
    error_reason: Option<String>,
) -> Response<Body> {
    let body = PaymentRequiredResponse {
        x402_version: 2,
        error: error_reason,
        resource: resource.clone(),
        accepts: vec![requirements.clone()],
    };

    let encoded_header = serde_json::to_vec(&body)
        .map(|bytes| BASE64_STANDARD.encode(bytes))
        .unwrap_or_default();

    let mut resp = (StatusCode::PAYMENT_REQUIRED, Json(body)).into_response();
    if let Ok(val) = HeaderValue::from_str(&encoded_header) {
        resp.headers_mut()
            .insert(HeaderName::from_static(PAYMENT_REQUIRED_HEADER), val);
    }
    resp
}

fn existing_receipt_response(rec: ReceiptRecord) -> Response<Body> {
    if rec.status == ReceiptStatus::UnknownDoNotRepay.as_str()
        || rec.status == ReceiptStatus::PendingSettle.as_str()
    {
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "status": rec.status,
                "message": UNKNOWN_DO_NOT_REPAY_MESSAGE,
                "payment_id": rec.payment_id,
                "payload_sha256": rec.payload_sha256,
                "start_ledger": rec.start_ledger,
                "compute_count": rec.compute_count
            })),
        )
            .into_response();
    }

    if rec.status == ReceiptStatus::Paid.as_str() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "already_paid_use_recovery",
                "status": "paid",
                "message": "Payment already settled. Use POST /api/recovery/challenge and POST /api/recovery/claim to recover the payload without paying again.",
                "payment_id": rec.payment_id,
                "payload_sha256": rec.payload_sha256,
                "settled_tx_hash": rec.settled_tx_hash,
                "recovery_challenge_url": "/api/recovery/challenge"
            })),
        )
            .into_response();
    }

    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "receipt_not_settleable",
            "status": rec.status,
            "payment_id": rec.payment_id,
            "last_error": rec.last_error,
            "message": "Receipt already exists in a terminal non-paid state"
        })),
    )
        .into_response()
}

async fn transition_unknown_and_respond(
    state: &SellerState,
    receipt: &ReceiptRecord,
    note: &str,
) -> Response<Body> {
    let record = match state
        .db
        .mark_unknown_do_not_repay(&receipt.payment_id, Some(note))
        .await
    {
        Ok(updated) => updated,
        Err(err) => {
            warn!(
                payment_id = %receipt.payment_id,
                error = %err,
                "failed to transition receipt to unknown_do_not_repay"
            );
            receipt.clone()
        }
    };

    // DIGEST ONLY — NEVER return plaintext bytes before PAID!
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "status": ReceiptStatus::UnknownDoNotRepay.as_str(),
            "message": UNKNOWN_DO_NOT_REPAY_MESSAGE,
            "payment_id": record.payment_id,
            "payload_sha256": record.payload_sha256,
            "start_ledger": record.start_ledger,
            "compute_count": record.compute_count
        })),
    )
        .into_response()
}

fn paid_payload_response(
    payment_id: &str,
    payload_sha256: &str,
    payload_bytes: Vec<u8>,
    settle_resp: &SettleResponse,
) -> Response<Body> {
    let encoded_payment_response = serde_json::to_vec(settle_resp)
        .map(|bytes| BASE64_STANDARD.encode(bytes))
        .unwrap_or_default();

    let mut resp = Response::new(Body::from(payload_bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    if let Ok(val) = HeaderValue::from_str(&encoded_payment_response) {
        resp.headers_mut()
            .insert(HeaderName::from_static(PAYMENT_RESPONSE_HEADER), val);
    }
    if let Ok(val) = HeaderValue::from_str(payment_id) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_PAYMENT_ID_HEADER), val);
    }
    if let Ok(val) = HeaderValue::from_str(payload_sha256) {
        resp.headers_mut()
            .insert(HeaderName::from_static(ENCORE_DIGEST_HEADER), val);
    }

    resp
}

pub(crate) fn receipt_to_public_response(rec: ReceiptRecord) -> PublicReceiptResponse {
    let payload_available = rec.payload_ciphertext.is_some()
        && rec.payload_nonce.is_some()
        && rec.payload_expires_at > Utc::now();
    PublicReceiptResponse {
        payment_id: rec.payment_id,
        status: rec.status,
        payer: rec.payer_address,
        recipient: rec.recipient_address,
        network: rec.network,
        asset_contract: rec.asset_contract,
        amount_stroops: rec.amount_stroops,
        auth_nonce: rec.auth_nonce,
        signature_expiration_ledger: rec.signature_expiration_ledger,
        start_ledger: rec.start_ledger,
        execution_mode: rec.execution_mode,
        compute_units: rec.compute_units,
        payload_ready: rec.payload_ready,
        payload_sha256: rec.payload_sha256,
        settled_tx_hash: rec.settled_tx_hash,
        settled_ledger: rec.settled_ledger,
        settled_op_index: rec.settled_op_index,
        compute_count: rec.compute_count,
        recovery_count: rec.recovery_count,
        last_error: rec.last_error,
        payload_available,
        status_history: rec.status_history,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
        payload_expires_at: rec.payload_expires_at,
    }
}

fn tenant_to_public_response(rec: TenantRecord) -> PublicTenantResponse {
    let is_demo_user = is_demo_wallet_provider(&rec.wallet_provider);
    let max_active_api_keys = max_active_api_keys_for_provider(&rec.wallet_provider);
    PublicTenantResponse {
        tenant_id: rec.tenant_id,
        wallet_address: rec.wallet_address,
        wallet_provider: rec.wallet_provider,
        is_demo_user,
        max_active_api_keys,
        display_name: rec.display_name,
        seller_pay_to: rec.seller_pay_to,
        payload_retention_seconds: rec.payload_retention_seconds,
        created_at: rec.created_at,
    }
}

fn api_key_to_public_response(rec: TenantApiKeyRecord) -> PublicApiKeyResponse {
    PublicApiKeyResponse {
        key_id: rec.key_id,
        label: rec.label,
        key_prefix: rec.key_prefix,
        created_at: rec.created_at,
        revoked_at: rec.revoked_at,
    }
}

fn authenticated_tenant_response(state: &SellerState, tenant: TenantRecord) -> Response<Body> {
    let claims = SessionClaims {
        tid: tenant.tenant_id.clone(),
        wal: tenant.wallet_address.clone(),
        exp: Utc::now().timestamp() + SESSION_TTL_SECONDS,
    };
    let token = match sign_session_token(&state.session_mac_key, &claims) {
        Ok(tok) => tok,
        Err(err) => {
            error!(error = %err, "failed to sign tenant session token");
            return internal_error_response("Failed to issue session cookie");
        }
    };

    let cookie = build_session_cookie(&token, &state.config.domain);
    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "authenticated": true,
            "tenant": tenant_to_public_response(tenant)
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(SET_COOKIE, val);
    }
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TenantAuthMethod {
    SessionCookie,
    ApiKey,
}

impl TenantAuthMethod {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::SessionCookie => "session_cookie",
            Self::ApiKey => "api_key",
        }
    }
}

pub(crate) struct AuthenticatedTenant {
    pub(crate) tenant: TenantRecord,
    pub(crate) auth_method: TenantAuthMethod,
}

async fn resolve_authenticated_tenant(
    state: &SellerState,
    headers: &HeaderMap,
) -> Result<Option<TenantRecord>, DbError> {
    let Some(token) = extract_session_cookie(headers) else {
        return Ok(None);
    };
    let Ok(claims) = verify_session_token(&state.session_mac_key, &token, Utc::now().timestamp())
    else {
        return Ok(None);
    };
    let Some(tenant) = state.db.get_tenant_by_id(&claims.tid).await? else {
        return Ok(None);
    };
    if tenant.wallet_address != claims.wal {
        return Ok(None);
    }
    Ok(Some(tenant))
}

pub(crate) async fn resolve_cookie_or_api_key_tenant(
    state: &SellerState,
    headers: &HeaderMap,
) -> Result<Option<AuthenticatedTenant>, DbError> {
    if let Some(plaintext_key) = extract_api_key_header(headers) {
        let key_hash = hash_api_key(&plaintext_key);
        let tenant = state.db.find_tenant_by_api_key_hash(&key_hash).await?;
        return Ok(tenant.map(|t| AuthenticatedTenant {
            tenant: t,
            auth_method: TenantAuthMethod::ApiKey,
        }));
    }

    let tenant = resolve_authenticated_tenant(state, headers).await?;
    Ok(tenant.map(|t| AuthenticatedTenant {
        tenant: t,
        auth_method: TenantAuthMethod::SessionCookie,
    }))
}

async fn require_authenticated_tenant(
    state: &SellerState,
    headers: &HeaderMap,
) -> Result<TenantRecord, Response<Body>> {
    match resolve_authenticated_tenant(state, headers).await {
        Ok(Some(tenant)) => Ok(tenant),
        Ok(None) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "unauthorized",
                "message": "Authentication required"
            })),
        )
            .into_response()),
        Err(err) => {
            error!(error = %err, "failed to verify tenant session");
            Err(internal_error_response("Failed to verify session"))
        }
    }
}

async fn require_cookie_or_api_key_tenant(
    state: &SellerState,
    headers: &HeaderMap,
) -> Result<AuthenticatedTenant, Response<Body>> {
    match resolve_cookie_or_api_key_tenant(state, headers).await {
        Ok(Some(auth)) => Ok(auth),
        Ok(None) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": "unauthorized",
                "message": "Authentication required"
            })),
        )
            .into_response()),
        Err(err) => {
            error!(error = %err, "failed to verify tenant authentication");
            Err(internal_error_response("Failed to verify authentication"))
        }
    }
}

fn sanitize_client_ip(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || ((v6.segments()[0] & 0xfe00) == 0xfc00) // RFC 4193 ULA
        }
    }
}

pub(crate) fn extract_client_ip_with_peer(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    if let Some(addr) = peer {
        if !is_trusted_proxy_ip(addr.ip()) {
            // Direct public peer: never trust client-spoofable forwarding headers (CWE-807).
            return addr.ip().to_string();
        }
        let forwarded = extract_client_ip(headers);
        if forwarded != "unknown" {
            return forwarded;
        }
        return addr.ip().to_string();
    }
    extract_client_ip(headers)
}

pub(crate) fn extract_client_ip(headers: &HeaderMap) -> String {
    if let Some(ip) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_client_ip)
    {
        return ip;
    }
    if let Some(ip) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split(',').next())
        .and_then(sanitize_client_ip)
    {
        return ip;
    }
    "unknown".to_string()
}

fn rate_limit_exceeded_response(endpoint: &str, retry_after_seconds: u64) -> Response<Body> {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "error": "rate_limit_exceeded",
            "message": format!(
                "Too many requests to {endpoint}. Please retry after {retry_after_seconds} seconds."
            ),
            "retry_after_seconds": retry_after_seconds
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
        resp.headers_mut().insert(RETRY_AFTER, val);
    }
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn validate_printable_label(raw: &str, field: &'static str) -> Result<String, String> {
    let trimmed = raw.trim();
    let char_len = trimmed.chars().count();
    if !(1..=64).contains(&char_len) || trimmed.chars().any(|c| c.is_control()) {
        return Err(format!("{field} must be 1..=64 printable characters"));
    }
    Ok(trimmed.to_string())
}

fn extract_demo_run_payment_ids(body_bytes: &[u8]) -> Vec<String> {
    let Ok(val) = serde_json::from_slice::<Value>(body_bytes) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for key in ["order_a", "order_b"] {
        if let Some(pid) = val
            .get(key)
            .and_then(|order| order.get("payment_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ids.push(pid.to_string());
        }
    }
    ids
}

fn bad_request_response(code: &str, message: &str) -> Response<Body> {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": code,
            "message": message
        })),
    )
        .into_response()
}

fn internal_error_response(message: &str) -> Response<Body> {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "internal_server_error",
            "message": message
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idempotency_key_accepts_alias_and_rejects_mismatch() {
        let mut payment_id_only = HeaderMap::new();
        payment_id_only.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_static("pay-1"),
        );
        assert_eq!(extract_idempotency_key(&payment_id_only).unwrap(), "pay-1");

        let mut alias_only = HeaderMap::new();
        alias_only.insert(
            HeaderName::from_static(IDEMPOTENCY_KEY_HEADER),
            HeaderValue::from_static("job-1"),
        );
        assert_eq!(extract_idempotency_key(&alias_only).unwrap(), "job-1");

        let mut both_same = HeaderMap::new();
        both_same.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_static("pay-1"),
        );
        both_same.insert(
            HeaderName::from_static(IDEMPOTENCY_KEY_HEADER),
            HeaderValue::from_static("pay-1"),
        );
        assert_eq!(extract_idempotency_key(&both_same).unwrap(), "pay-1");

        let mut both_differ = HeaderMap::new();
        both_differ.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_static("pay-1"),
        );
        both_differ.insert(
            HeaderName::from_static(IDEMPOTENCY_KEY_HEADER),
            HeaderValue::from_static("pay-2"),
        );
        let err = extract_idempotency_key(&both_differ).unwrap_err();
        assert_eq!(err.0, "idempotency_key_mismatch");

        let missing = HeaderMap::new();
        assert!(extract_idempotency_key(&missing).is_err());

        let long_key = "a".repeat(129);
        let mut too_long = HeaderMap::new();
        too_long.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_str(&long_key).unwrap(),
        );
        assert!(extract_idempotency_key(&too_long).is_err());
    }

    #[test]
    fn profile_error_responses_follow_the_wire_contract() {
        let reuse = idempotency_key_reuse_response("pay-1", "paid", "stored-fp", "new-fp");
        assert_eq!(reuse.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let failed = paid_upstream_failed_response("pay-1", "boom");
        assert_eq!(failed.status(), StatusCode::BAD_GATEWAY);

        let pending = execution_pending_response("pay-1");
        assert_eq!(pending.status(), StatusCode::ACCEPTED);
    }

    #[test]
    fn job_endpoint_spec_declares_settle_before_compute() {
        let body_limit = crate::config::DEFAULT_PAID_POST_BODY_LIMIT_BYTES;
        assert_eq!(body_limit, 131_072);

        let spec = PaidEndpointSpec {
            path: "/api/jobs",
            description: "Deterministic paid job result with body-bound idempotency (0.01 USDC)",
            execution_mode: ExecutionMode::SettleBeforeCompute,
            compute_units: 64,
            body_limit_bytes: body_limit as u64,
        };
        assert_eq!(spec.path, "/api/jobs");
        assert_eq!(spec.execution_mode, ExecutionMode::SettleBeforeCompute);
        assert_eq!(spec.execution_mode.as_str(), "settle_before_compute");
        assert_eq!(spec.compute_units, 64);
        assert_eq!(spec.body_limit_bytes, 131_072);

        // The maximum bounded POST body (128 KiB) derives 33 compute units,
        // staying inside both the endpoint budget (64) and seller default (64).
        let max_units = job_compute_units(body_limit);
        assert_eq!(max_units, 33);
        assert!(max_units <= spec.compute_units);
        assert!(spec.compute_units <= crate::config::DEFAULT_MAX_COMPUTE_UNITS_PER_PAYMENT);
    }

    #[test]
    fn extract_payment_id_requires_non_empty_header() {
        let empty_headers = HeaderMap::new();
        assert!(extract_payment_id(&empty_headers).is_err());

        let mut blank = HeaderMap::new();
        blank.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_static("   "),
        );
        assert!(extract_payment_id(&blank).is_err());

        let mut valid = HeaderMap::new();
        valid.insert(
            HeaderName::from_static(PAYMENT_ID_HEADER),
            HeaderValue::from_static("order-a-001"),
        );
        assert_eq!(extract_payment_id(&valid).unwrap(), "order-a-001");
    }

    #[tokio::test]
    async fn embedded_static_handlers_accept_get_head_and_reject_post() {
        let get_resp = demo_index(Method::GET).await;
        assert_eq!(get_resp.status(), StatusCode::OK);
        assert_eq!(
            get_resp.headers().get(CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            get_resp.headers().get("x-content-type-options").unwrap(),
            "nosniff"
        );
        assert_eq!(get_resp.headers().get("x-frame-options").unwrap(), "DENY");
        assert_eq!(
            get_resp.headers().get("referrer-policy").unwrap(),
            "strict-origin-when-cross-origin"
        );
        assert_eq!(
            get_resp.headers().get("permissions-policy").unwrap(),
            "camera=(), microphone=(), geolocation=()"
        );

        for resp in [
            demo_dashboard(Method::GET).await,
            demo_docs(Method::GET).await,
            demo_pitch(Method::GET).await,
        ] {
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers().get(CONTENT_TYPE).unwrap(),
                "text/html; charset=utf-8"
            );
            assert_eq!(resp.headers().get("x-frame-options").unwrap(), "DENY");
            assert_eq!(
                resp.headers().get("referrer-policy").unwrap(),
                "strict-origin-when-cross-origin"
            );
            assert_eq!(
                resp.headers().get("permissions-policy").unwrap(),
                "camera=(), microphone=(), geolocation=()"
            );
        }

        let head_dashboard = demo_dashboard(Method::HEAD).await;
        assert_eq!(head_dashboard.status(), StatusCode::OK);
        assert_eq!(
            head_dashboard.headers().get(CONTENT_LENGTH).unwrap(),
            &DEMO_DASHBOARD_HTML.len().to_string()
        );

        let head_docs = demo_docs(Method::HEAD).await;
        assert_eq!(head_docs.status(), StatusCode::OK);
        assert_eq!(
            head_docs.headers().get(CONTENT_LENGTH).unwrap(),
            &DEMO_DOCS_HTML.len().to_string()
        );

        let head_pitch = demo_pitch(Method::HEAD).await;
        assert_eq!(head_pitch.status(), StatusCode::OK);
        assert_eq!(
            head_pitch.headers().get(CONTENT_LENGTH).unwrap(),
            &DEMO_PITCH_HTML.len().to_string()
        );

        let head_resp = demo_styles(Method::HEAD).await;
        assert_eq!(head_resp.status(), StatusCode::OK);
        assert_eq!(
            head_resp.headers().get(CONTENT_LENGTH).unwrap(),
            &DEMO_STYLES_CSS.len().to_string()
        );

        let get_sdk = demo_sdk_mjs(Method::GET).await;
        assert_eq!(get_sdk.status(), StatusCode::OK);
        assert_eq!(
            get_sdk.headers().get(CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        let head_sdk = demo_sdk_mjs(Method::HEAD).await;
        assert_eq!(head_sdk.status(), StatusCode::OK);
        assert_eq!(
            head_sdk.headers().get(CONTENT_LENGTH).unwrap(),
            &DEMO_SDK_MJS.len().to_string()
        );

        for post_resp in [
            demo_dashboard(Method::POST).await,
            demo_docs(Method::POST).await,
            demo_pitch(Method::POST).await,
            demo_app_js(Method::POST).await,
            demo_sdk_mjs(Method::POST).await,
        ] {
            assert_eq!(post_resp.status(), StatusCode::METHOD_NOT_ALLOWED);
        }
    }

    #[tokio::test]
    async fn evidence_manifest_returns_404_when_missing() {
        let missing_dir = format!("/tmp/encore402-missing-evidence-{}", uuid::Uuid::new_v4());
        let resp = load_evidence_manifest_response(&missing_dir).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn evidence_manifest_returns_manifest_and_optional_regression_summary() {
        let temp_dir =
            std::env::temp_dir().join(format!("encore402-evidence-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&temp_dir).await.unwrap();
        tokio::fs::write(
            temp_dir.join("manifest.json"),
            br#"{"schema_version":1,"network":"stellar:testnet"}"#,
        )
        .await
        .unwrap();
        tokio::fs::write(
            temp_dir.join("regression_20x.json"),
            br#"{"summary":{"total_runs":20,"passed":20},"trials":[{"trial":1,"passed":true}]}"#,
        )
        .await
        .unwrap();

        let resp = load_evidence_manifest_response(temp_dir.to_str().unwrap()).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let parsed: Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(parsed["manifest"]["network"], "stellar:testnet");
        assert_eq!(parsed["regression_summary"]["passed"], 20);
        assert_eq!(parsed["regression_trials"][0]["trial"], 1);
        assert_eq!(parsed["regression_trials"][0]["passed"], true);

        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    }

    #[test]
    fn extract_demo_run_payment_ids_parses_order_a_and_order_b() {
        let sample = br#"{
            "order_a": { "payment_id": "pay-alpha-1" },
            "order_b": { "payment_id": "pay-beta-2" }
        }"#;
        assert_eq!(
            extract_demo_run_payment_ids(sample),
            vec!["pay-alpha-1".to_string(), "pay-beta-2".to_string()]
        );
        assert!(extract_demo_run_payment_ids(b"not-json").is_empty());
        assert!(extract_demo_run_payment_ids(br#"{"order_a":{}}"#).is_empty());
    }

    #[test]
    fn validate_printable_label_enforces_length_and_control_chars() {
        assert_eq!(
            validate_printable_label("  Prod Key 1  ", "label").unwrap(),
            "Prod Key 1"
        );
        assert!(validate_printable_label("   ", "label").is_err());
        assert!(validate_printable_label(&"a".repeat(64), "label").is_ok());
        assert!(validate_printable_label(&"a".repeat(65), "label").is_err());
        assert!(validate_printable_label("bad\nlabel", "label").is_err());
    }

    #[test]
    fn extract_client_ip_prefers_cf_connecting_ip_then_xff_then_unknown() {
        let empty = HeaderMap::new();
        assert_eq!(extract_client_ip(&empty), "unknown");

        let mut xff_only = HeaderMap::new();
        xff_only.insert(
            "x-forwarded-for",
            HeaderValue::from_static(" 203.0.113.9, 10.0.0.1 "),
        );
        assert_eq!(extract_client_ip(&xff_only), "203.0.113.9");

        let mut both = HeaderMap::new();
        both.insert(
            "cf-connecting-ip",
            HeaderValue::from_static("198.51.100.42"),
        );
        both.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 10.0.0.1"),
        );
        assert_eq!(extract_client_ip(&both), "198.51.100.42");

        // Direct public socket peer cannot spoof forwarding headers (CWE-807).
        let public_peer: SocketAddr = "203.0.113.55:54321".parse().unwrap();
        assert_eq!(
            extract_client_ip_with_peer(&both, Some(public_peer)),
            "203.0.113.55"
        );

        // Trusted private reverse proxy (Docker/Traefik) honors CF-Connecting-IP.
        let proxy_peer: SocketAddr = "172.18.0.1:44321".parse().unwrap();
        assert_eq!(
            extract_client_ip_with_peer(&both, Some(proxy_peer)),
            "198.51.100.42"
        );
    }

    #[tokio::test]
    async fn rate_limit_exceeded_response_sets_429_retry_after_and_json() {
        let resp = rate_limit_exceeded_response("/api/demo/run", 123);
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.headers().get(RETRY_AFTER).unwrap(), "123");
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 16)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "rate_limit_exceeded");
        assert_eq!(body["retry_after_seconds"], 123);
        assert!(body["message"].as_str().unwrap().contains("/api/demo/run"));
    }

    #[tokio::test]
    async fn tenant_auth_and_isolation_http_end_to_end() {
        let Ok(db_url) = std::env::var("DATABASE_URL") else {
            eprintln!("Skipping seller tenant HTTP e2e test (DATABASE_URL not set)");
            return;
        };
        if db_url.trim().is_empty() {
            return;
        }

        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;
        use sha2::{Digest, Sha256};
        use stellar_strkey::ed25519::PublicKey;

        let config = crate::SellerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            database_url: db_url,
            encryption_key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
                .to_string(),
            stellar_rpc_url: "https://soroban-testnet.stellar.org".to_string(),
            horizon_url: "https://horizon-testnet.stellar.org".to_string(),
            facilitator_url: "http://127.0.0.1:4021".to_string(),
            public_facilitator_url: "https://testnet.rail402.dev".to_string(),
            seller_pay_to: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK".to_string(),
            domain: "localhost:4020".to_string(),
            payload_retention_seconds: 600,
            price_stroops: 100_000,
            max_compute_units_per_payment: crate::config::DEFAULT_MAX_COMPUTE_UNITS_PER_PAYMENT,
            expiry_safety_ledger_margin: crate::config::DEFAULT_EXPIRY_SAFETY_LEDGER_MARGIN,
            reservation_ttl_seconds: crate::config::DEFAULT_RESERVATION_TTL_SECONDS,
            max_active_reservations_per_payer:
                crate::config::DEFAULT_MAX_ACTIVE_RESERVATIONS_PER_PAYER,
            paid_post_body_limit_bytes: crate::config::DEFAULT_PAID_POST_BODY_LIMIT_BYTES,
            allow_demo_fault_header: false,
            demo_buyer_url: None,
            evidence_dir: "evidence".to_string(),
        };

        let state = crate::SellerState::from_config(config)
            .await
            .expect("build seller state");
        let db_for_seed = state.db.clone();
        let app = crate::build_router(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 0. Embedded static HTML emits hardened security headers.
        let index_resp = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(index_resp.status(), StatusCode::OK);
        assert_eq!(index_resp.headers().get("x-frame-options").unwrap(), "DENY");
        assert_eq!(
            index_resp.headers().get("referrer-policy").unwrap(),
            "strict-origin-when-cross-origin"
        );
        assert_eq!(
            index_resp.headers().get("permissions-policy").unwrap(),
            "camera=(), microphone=(), geolocation=()"
        );

        // 1. Unauthenticated /api/auth/me returns 200 { authenticated: false, tenant: null }.
        let me_unauth: Value = client
            .get(format!("{base}/api/auth/me"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(me_unauth["authenticated"], false);
        assert!(me_unauth["tenant"].is_null());

        // 2. Unauthenticated /api/tenant/receipts returns 401.
        let rec_unauth = client
            .get(format!("{base}/api/tenant/receipts"))
            .send()
            .await
            .unwrap();
        assert_eq!(rec_unauth.status(), StatusCode::UNAUTHORIZED);

        // 3. SIWS challenge + SEP-43 Freighter signature verify for Tenant A.
        let sk_a = SigningKey::generate(&mut OsRng);
        let wallet_a = PublicKey(sk_a.verifying_key().to_bytes())
            .to_string()
            .as_str()
            .to_owned();

        let ch_resp = client
            .post(format!("{base}/api/auth/challenge"))
            .json(&json!({ "wallet_address": wallet_a }))
            .send()
            .await
            .unwrap();
        assert_eq!(ch_resp.status(), StatusCode::OK);
        // Same-origin route must NOT emit wildcard CORS header.
        assert!(
            ch_resp
                .headers()
                .get("access-control-allow-origin")
                .is_none()
        );
        let ch_json: Value = ch_resp.json().await.unwrap();
        let nonce = ch_json["nonce"].as_str().unwrap();
        let message = ch_json["message"].as_str().unwrap();

        let mut sep43 = Sha256::new();
        sep43.update(b"Stellar Signed Message:\n");
        sep43.update(message.as_bytes());
        let sep43_sig = sk_a.sign(&sep43.finalize());
        let sig_b64 = BASE64_STANDARD.encode(sep43_sig.to_bytes());

        let verify_resp = client
            .post(format!("{base}/api/auth/verify"))
            .json(&json!({
                "wallet_address": wallet_a,
                "nonce": nonce,
                "signature_b64": sig_b64,
                "wallet_provider": "freighter"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(verify_resp.status(), StatusCode::OK);
        let cookie_a = verify_resp
            .headers()
            .get(SET_COOKIE)
            .expect("set-cookie present")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(cookie_a.starts_with("encore_session="));
        let verify_json: Value = verify_resp.json().await.unwrap();
        assert_eq!(verify_json["authenticated"], true);
        assert_eq!(verify_json["tenant"]["wallet_provider"], "freighter");
        let tenant_id_a = verify_json["tenant"]["tenant_id"]
            .as_str()
            .unwrap()
            .to_string();

        // /api/auth/me reports auth_method = "session_cookie" for cookie auth.
        let me_cookie_a: Value = client
            .get(format!("{base}/api/auth/me"))
            .header("cookie", &cookie_a)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(me_cookie_a["authenticated"], true);
        assert_eq!(me_cookie_a["auth_method"], "session_cookie");
        assert_eq!(me_cookie_a["tenant"]["tenant_id"], tenant_id_a);

        // 4. Tenant A updates settings and creates an API key.
        let patch_resp = client
            .patch(format!("{base}/api/tenant/settings"))
            .header("cookie", &cookie_a)
            .json(&json!({
                "display_name": "Freighter Desk",
                "payload_retention_seconds": 900
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(patch_resp.status(), StatusCode::OK);
        let patch_json: Value = patch_resp.json().await.unwrap();
        assert_eq!(patch_json["tenant"]["display_name"], "Freighter Desk");
        assert_eq!(patch_json["tenant"]["payload_retention_seconds"], 900);

        let key_resp = client
            .post(format!("{base}/api/tenant/api-keys"))
            .header("cookie", &cookie_a)
            .json(&json!({ "label": "Production API" }))
            .send()
            .await
            .unwrap();
        assert_eq!(key_resp.status(), StatusCode::CREATED);
        let key_json: Value = key_resp.json().await.unwrap();
        let key_id_a = key_json["api_key"]["key_id"].as_str().unwrap().to_string();
        let plaintext_key_a = key_json["plaintext_key"].as_str().unwrap().to_string();
        assert!(plaintext_key_a.starts_with("enc_live_"));

        // 5. Guest Tenant B provisions an isolated workspace.
        let guest_resp = client
            .post(format!("{base}/api/auth/guest"))
            .json(&json!({ "label": "Guest Sandbox" }))
            .send()
            .await
            .unwrap();
        assert_eq!(guest_resp.status(), StatusCode::OK);
        let cookie_b = guest_resp
            .headers()
            .get(SET_COOKIE)
            .expect("guest set-cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let guest_json: Value = guest_resp.json().await.unwrap();
        let tenant_id_b = guest_json["tenant"]["tenant_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(guest_json["tenant"]["wallet_provider"], "guest_testnet");
        assert_eq!(guest_json["tenant"]["display_name"], "Guest Sandbox");
        assert_eq!(guest_json["tenant"]["is_demo_user"], true);
        assert_eq!(guest_json["tenant"]["max_active_api_keys"], 1);

        // Seed one receipt owned by Tenant A and one owned by Tenant B to prove API-key isolation.
        let seed_receipt = |pid: &str, nonce_val: i64, entry_fp: &str| NewPendingReceipt {
            payment_id: pid.to_string(),
            payer_address: wallet_a.clone(),
            recipient_address: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK"
                .to_string(),
            network: STELLAR_TESTNET_NETWORK.to_string(),
            asset_contract: STELLAR_TESTNET_USDC_SAC.to_string(),
            amount_stroops: 100_000,
            request_fingerprint: format!("fp-{pid}"),
            auth_nonce: nonce_val,
            signature_expiration_ledger: 999_999,
            auth_entry_fingerprint: entry_fp.to_string(),
            auth_intent_fingerprint: format!("intent-{pid}"),
            start_ledger: 100,
            execution_mode: "compute_before_settle".to_string(),
            compute_units: 1,
            compute_count: 1,
            payload_ready: true,
            payload_ciphertext: Some(vec![1, 2, 3]),
            payload_nonce: Some(vec![0; 12]),
            payload_sha256: "00".repeat(32),
            request_body_ciphertext: None,
            request_body_nonce: None,
            request_body_sha256: None,
            retention_seconds: 600,
        };
        let pid_a = format!("pay-ten-a-{}", uuid::Uuid::new_v4().simple());
        let pid_b = format!("pay-ten-b-{}", uuid::Uuid::new_v4().simple());
        db_for_seed
            .lock_pending_receipt(&seed_receipt(&pid_a, 1001, &format!("entry-{pid_a}")))
            .await
            .expect("seed receipt A");
        db_for_seed
            .attach_receipt_to_tenant(&pid_a, &tenant_id_a)
            .await
            .expect("attach receipt A");
        db_for_seed
            .lock_pending_receipt(&seed_receipt(&pid_b, 1002, &format!("entry-{pid_b}")))
            .await
            .expect("seed receipt B");
        db_for_seed
            .attach_receipt_to_tenant(&pid_b, &tenant_id_b)
            .await
            .expect("attach receipt B");

        // 5a. Active enc_live_... API key works with BOTH Authorization: Bearer and X-API-Key
        // and returns ONLY the owning tenant's receipts.
        let bearer_receipts_resp = client
            .get(format!("{base}/api/tenant/receipts"))
            .header("authorization", format!("Bearer {plaintext_key_a}"))
            .send()
            .await
            .unwrap();
        assert_eq!(bearer_receipts_resp.status(), StatusCode::OK);
        let bearer_receipts: Value = bearer_receipts_resp.json().await.unwrap();
        assert_eq!(bearer_receipts["tenant_id"], tenant_id_a);
        let bearer_ids: Vec<&str> = bearer_receipts["receipts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["payment_id"].as_str())
            .collect();
        assert!(bearer_ids.contains(&pid_a.as_str()));
        assert!(!bearer_ids.contains(&pid_b.as_str()));

        let x_api_key_receipts_resp = client
            .get(format!("{base}/api/tenant/receipts"))
            .header("x-api-key", &plaintext_key_a)
            .send()
            .await
            .unwrap();
        assert_eq!(x_api_key_receipts_resp.status(), StatusCode::OK);
        let x_api_key_receipts: Value = x_api_key_receipts_resp.json().await.unwrap();
        assert_eq!(x_api_key_receipts["tenant_id"], tenant_id_a);
        assert!(
            x_api_key_receipts["receipts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["payment_id"] == pid_a)
        );
        assert!(
            x_api_key_receipts["receipts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["payment_id"] != pid_b)
        );

        // /api/auth/me works with Bearer API key and returns auth_method = "api_key".
        let me_api_key: Value = client
            .get(format!("{base}/api/auth/me"))
            .header("authorization", format!("bearer {plaintext_key_a}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(me_api_key["authenticated"], true);
        assert_eq!(me_api_key["auth_method"], "api_key");
        assert_eq!(me_api_key["tenant"]["tenant_id"], tenant_id_a);

        // PATCH /api/tenant/settings also accepts X-API-Key authentication.
        let api_key_patch = client
            .patch(format!("{base}/api/tenant/settings"))
            .header("x-api-key", &plaintext_key_a)
            .json(&json!({ "display_name": "Freighter API Desk" }))
            .send()
            .await
            .unwrap();
        assert_eq!(api_key_patch.status(), StatusCode::OK);
        let api_key_patch_json: Value = api_key_patch.json().await.unwrap();
        assert_eq!(
            api_key_patch_json["tenant"]["display_name"],
            "Freighter API Desk"
        );

        // Invalid API key returns 401 Unauthorized.
        let invalid_key_resp = client
            .get(format!("{base}/api/tenant/receipts"))
            .header(
                "authorization",
                format!("Bearer enc_live_{}", "ab".repeat(24)),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(invalid_key_resp.status(), StatusCode::UNAUTHORIZED);

        // Least privilege: API key CANNOT mint, list, or revoke API keys (cookie-only -> 401).
        let api_key_create_denied = client
            .post(format!("{base}/api/tenant/api-keys"))
            .header("authorization", format!("Bearer {plaintext_key_a}"))
            .json(&json!({ "label": "Escalation Attempt" }))
            .send()
            .await
            .unwrap();
        assert_eq!(api_key_create_denied.status(), StatusCode::UNAUTHORIZED);

        let api_key_list_denied = client
            .get(format!("{base}/api/tenant/api-keys"))
            .header("x-api-key", &plaintext_key_a)
            .send()
            .await
            .unwrap();
        assert_eq!(api_key_list_denied.status(), StatusCode::UNAUTHORIZED);

        let api_key_revoke_denied = client
            .delete(format!("{base}/api/tenant/api-keys/{key_id_a}"))
            .header("authorization", format!("Bearer {plaintext_key_a}"))
            .send()
            .await
            .unwrap();
        assert_eq!(api_key_revoke_denied.status(), StatusCode::UNAUTHORIZED);

        // 5b. Demo User Tenant B is strictly rate-limited to 1 active API key (HTTP 429 on 2nd).
        let demo_key_1 = client
            .post(format!("{base}/api/tenant/api-keys"))
            .header("cookie", &cookie_b)
            .json(&json!({ "label": "Demo Key 1" }))
            .send()
            .await
            .unwrap();
        assert_eq!(demo_key_1.status(), StatusCode::CREATED);
        let demo_key_1_json: Value = demo_key_1.json().await.unwrap();
        let demo_key_1_id = demo_key_1_json["api_key"]["key_id"]
            .as_str()
            .unwrap()
            .to_string();

        let demo_key_2 = client
            .post(format!("{base}/api/tenant/api-keys"))
            .header("cookie", &cookie_b)
            .json(&json!({ "label": "Demo Key 2 (must 429)" }))
            .send()
            .await
            .unwrap();
        assert_eq!(demo_key_2.status(), StatusCode::TOO_MANY_REQUESTS);
        let demo_key_2_json: Value = demo_key_2.json().await.unwrap();
        assert_eq!(demo_key_2_json["error"], "demo_api_key_limit_reached");
        assert_eq!(demo_key_2_json["max_active_api_keys"], 1);

        // After revoking Demo Key 1, Demo User can mint a replacement key cleanly.
        let revoke_demo_1 = client
            .delete(format!("{base}/api/tenant/api-keys/{demo_key_1_id}"))
            .header("cookie", &cookie_b)
            .send()
            .await
            .unwrap();
        assert_eq!(revoke_demo_1.status(), StatusCode::OK);

        let demo_key_3 = client
            .post(format!("{base}/api/tenant/api-keys"))
            .header("cookie", &cookie_b)
            .json(&json!({ "label": "Demo Replacement Key" }))
            .send()
            .await
            .unwrap();
        assert_eq!(demo_key_3.status(), StatusCode::CREATED);

        // 6. Tenant B cannot see or revoke Tenant A's API key!
        let keys_b: Value = client
            .get(format!("{base}/api/tenant/api-keys"))
            .header("cookie", &cookie_b)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(keys_b["is_demo_user"], true);
        assert_eq!(keys_b["max_active_api_keys"], 1);
        assert_eq!(keys_b["active_api_keys"], 1);
        assert!(
            keys_b["api_keys"]
                .as_array()
                .unwrap()
                .iter()
                .all(|k| k["key_id"] != key_id_a)
        );

        let cross_revoke = client
            .delete(format!("{base}/api/tenant/api-keys/{key_id_a}"))
            .header("cookie", &cookie_b)
            .send()
            .await
            .unwrap();
        assert_eq!(cross_revoke.status(), StatusCode::NOT_FOUND);

        // 7. Tenant A revokes its own API key -> key immediately returns 401!
        let own_revoke = client
            .delete(format!("{base}/api/tenant/api-keys/{key_id_a}"))
            .header("cookie", &cookie_a)
            .send()
            .await
            .unwrap();
        assert_eq!(own_revoke.status(), StatusCode::OK);
        let own_revoke_json: Value = own_revoke.json().await.unwrap();
        assert_eq!(own_revoke_json["revoked"], true);

        let revoked_bearer_resp = client
            .get(format!("{base}/api/tenant/receipts"))
            .header("authorization", format!("Bearer {plaintext_key_a}"))
            .send()
            .await
            .unwrap();
        assert_eq!(revoked_bearer_resp.status(), StatusCode::UNAUTHORIZED);

        let revoked_x_api_resp = client
            .get(format!("{base}/api/tenant/receipts"))
            .header("x-api-key", &plaintext_key_a)
            .send()
            .await
            .unwrap();
        assert_eq!(revoked_x_api_resp.status(), StatusCode::UNAUTHORIZED);

        let logout_resp = client
            .post(format!("{base}/api/auth/logout"))
            .header("cookie", &cookie_a)
            .send()
            .await
            .unwrap();
        assert_eq!(logout_resp.status(), StatusCode::OK);
        assert!(
            logout_resp
                .headers()
                .get(SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );

        // 8. Per-IP rate limiter rejects request N+1 with 429 Too Many Requests + Retry-After.
        let demo_ip = "203.0.113.55";
        for _ in 0..crate::DEMO_RUN_RATE_LIMIT_MAX {
            let resp = client
                .post(format!("{base}/api/demo/run"))
                .header("cf-connecting-ip", demo_ip)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        let demo_throttled = client
            .post(format!("{base}/api/demo/run"))
            .header("cf-connecting-ip", demo_ip)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(demo_throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(demo_throttled.headers().get(RETRY_AFTER).is_some());
        let demo_throttled_json: Value = demo_throttled.json().await.unwrap();
        assert_eq!(demo_throttled_json["error"], "rate_limit_exceeded");
        assert!(demo_throttled_json["retry_after_seconds"].as_u64().unwrap() >= 1);

        let guest_ip = "198.51.100.88";
        for _ in 0..crate::AUTH_GUEST_RATE_LIMIT_MAX {
            let resp = client
                .post(format!("{base}/api/auth/guest"))
                .header("cf-connecting-ip", guest_ip)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
        let guest_throttled = client
            .post(format!("{base}/api/auth/guest"))
            .header("cf-connecting-ip", guest_ip)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(guest_throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(guest_throttled.headers().get(RETRY_AFTER).is_some());
        let guest_throttled_json: Value = guest_throttled.json().await.unwrap();
        assert_eq!(guest_throttled_json["error"], "rate_limit_exceeded");
        assert!(
            guest_throttled_json["retry_after_seconds"]
                .as_u64()
                .unwrap()
                >= 1
        );

        server.abort();
    }
}
