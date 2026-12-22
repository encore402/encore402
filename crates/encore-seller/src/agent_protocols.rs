use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode};
use encore_stellar::{
    ExecutionMode, FacilitatorCompatibility, IdempotencyExtension, PaymentRequirements,
    PaymentRequirementsExtensions, PaymentRequirementsExtra, ResourceInfo, STELLAR_TESTNET_NETWORK,
    STELLAR_TESTNET_USDC_SAC,
};
use serde_json::{Map, Value, json};
use tracing::{error, warn};

use crate::handlers::{
    DemoRunRequest, EvidenceLoadError, TenantAuthMethod, execute_demo_recover,
    execute_demo_run_for_tenant, load_evidence_bundle, receipt_to_public_response,
    resolve_cookie_or_api_key_tenant,
};
use crate::tenant_auth::{extract_api_key_header, extract_session_cookie};
use crate::{SellerConfig, SellerState};

pub const MAX_MCP_BODY_BYTES: usize = 64 * 1024;
pub const MAX_MCP_BATCH_SIZE: usize = 20;

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const A2A_PROTOCOL_VERSION: &str = "0.2.0";
const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_UNAUTHORIZED: i64 = -32001;
const JSONRPC_SERVER_ERROR: i64 = -32000;
/// A2A spec TaskNotFound error code for `tasks/get` with an unknown id.
const A2A_TASK_NOT_FOUND: i64 = -32001;

/// Computes the canonical public base URL for a configured domain.
/// Maps `localhost` to `http://localhost:4020`, preserves `http://` for local loopback
/// host:port pairs, and uses `https://` for production domains.
pub(crate) fn public_base_url(domain: &str) -> String {
    let trimmed = domain.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "http://localhost:4020".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = trimmed.get(7..).filter(|_| lower.starts_with("http://")) {
        return format!("http://{rest}");
    }
    if let Some(rest) = trimmed.get(8..).filter(|_| lower.starts_with("https://")) {
        return format!("https://{rest}");
    }
    if lower == "localhost" {
        return "http://localhost:4020".to_string();
    }
    if lower.starts_with("localhost:") || lower == "127.0.0.1" || lower.starts_with("127.0.0.1:") {
        return format!("http://{trimmed}");
    }
    format!("https://{trimmed}")
}

fn format_stroops_as_usdc(stroops: i64) -> String {
    let sign = if stroops < 0 { "-" } else { "" };
    let abs = stroops.unsigned_abs();
    let whole = abs / 10_000_000;
    let frac = abs % 10_000_000;
    let frac_str = format!("{frac:07}");
    let trimmed = frac_str.trim_end_matches('0');
    if trimmed.is_empty() {
        format!("{sign}{whole}.0")
    } else {
        format!("{sign}{whole}.{trimmed}")
    }
}

pub(crate) fn build_a2a_agent_card(config: &SellerConfig) -> Value {
    build_a2a_agent_card_with_compat(config, &FacilitatorCompatibility::encore_local())
}

pub(crate) fn build_a2a_agent_card_with_compat(
    config: &SellerConfig,
    compat: &FacilitatorCompatibility,
) -> Value {
    let base = public_base_url(&config.domain);
    json!({
        "name": "Encore402",
        "description": "Idempotent recovery middleware for Stellar x402 paid APIs (Testnet reference implementation): paid GET executes compute-before-settle, paid POST executes settle-before-compute, and both recover exact paid responses after dropped /settle replies with zero double charges.",
        "url": format!("{base}/a2a"),
        "version": SERVICE_VERSION,
        "protocolVersion": A2A_PROTOCOL_VERSION,
        "provider": {
            "organization": "SIERA Labs",
            "url": "https://sieralabs.com"
        },
        "documentationUrl": format!("{base}/docs"),
        "capabilities": {
            "streaming": false,
            "pushNotifications": false,
            "stateTransitionHistory": true
        },
        "authentication": {
            "schemes": ["Bearer", "X-API-Key", "x402-Stellar-Exact"]
        },
        "defaultInputModes": ["application/json"],
        "defaultOutputModes": ["application/json"],
        "endpoints": {
            "a2a": format!("{base}/a2a"),
            "mcp": format!("{base}/mcp"),
            "sdk_esm": format!("{base}/sdk/encore402.mjs"),
            "evidence_manifest": format!("{base}/api/evidence/manifest"),
            "paid_endpoints": ["/api/fee-stats", "/api/ledger-head", "/api/jobs"],
            "paid_endpoint_details": [
                {
                    "method": "GET",
                    "path": "/api/fee-stats",
                    "executionMode": "compute_before_settle",
                    "computeUnits": 1
                },
                {
                    "method": "GET",
                    "path": "/api/ledger-head",
                    "executionMode": "compute_before_settle",
                    "computeUnits": 1
                },
                {
                    "method": "POST",
                    "path": "/api/jobs",
                    "executionMode": "settle_before_compute",
                    "computeUnits": 64,
                    "bodyLimitBytes": config.paid_post_body_limit_bytes,
                    "contentType": "application/json"
                }
            ]
        },
        "idempotency": {
            "profile": encore_stellar::IDEMPOTENCY_PROFILE_ID,
            "headers": [encore_stellar::PAYMENT_ID_HEADER_NAME, encore_stellar::IDEMPOTENCY_KEY_HEADER_NAME],
            "requestFingerprint": encore_stellar::REQUEST_FINGERPRINT_CANONICALIZATION,
            "singleFlight": true,
            "recoveryWithoutRepayment": true
        },
        "facilitatorCompatibility": {
            "idempotencyMode": compat.idempotency_mode.as_str(),
            "nativeExtension": compat.native_extension,
            "nativeExtensionAdvertised": compat.native_extension.is_some(),
            "dependsOnNativeExtension": compat.depends_on_native_extension,
            "standardEndpoints": compat.x402_standard_endpoints,
            "localProfile": compat.local_profile
        },
        "skills": [
            {
                "id": "x402_idempotent_paid_get",
                "name": "Idempotent x402 Paid GET & POST",
                "description": "Execute paid Stellar Testnet USDC requests (/api/fee-stats and /api/ledger-head via GET with compute-before-settle, /api/jobs via POST with settle-before-compute) protected by X-Payment-Id / Idempotency-Key idempotency locks so retries never double-charge.",
                "tags": ["x402", "stellar", "usdc", "idempotency", "payments"],
                "examples": [
                    "Fetch live Stellar x402 payment requirements for /api/fee-stats",
                    "Call /api/ledger-head with 0.01 USDC exact authorization and X-Payment-Id",
                    "POST a bounded JSON job body to /api/jobs with an Idempotency-Key; settlement confirms before compute and replays stay byte-identical"
                ]
            },
            {
                "id": "live_testnet_recovery_execution",
                "name": "Execute Live Stellar Testnet x402 Recovery & 409 Verification",
                "description": "Execute a real 0.01 USDC Stellar Testnet payment (GET compute-before-settle or POST /api/jobs settle-before-compute) with forced /settle reply drop (0 txHash), recover the exact SHA-256 response via public Stellar RPC, verify unpaid Twin Order B is blocked with HTTP 409, or run the POST 422 body-mismatch scenario (same Idempotency-Key, different body, zero recompute). Requires Bearer or X-API-Key authentication.",
                "tags": ["execute", "testnet", "x402", "recovery", "409-negative-control", "mcp", "a2a"],
                "examples": [
                    "Run a live 0.01 USDC dropped-reply recovery on /api/fee-stats or POST /api/jobs via MCP or A2A tasks/send",
                    "Run the POST /api/jobs 422 idempotency_key_reuse body-mismatch scenario",
                    "Re-claim a settled Order A receipt with zero second transfer or verify unpaid Order B returns HTTP 409"
                ]
            },
            {
                "id": "rpc_settlement_recovery",
                "name": "Public Stellar RPC Settlement Recovery",
                "description": "Reconcile dropped /settle replies directly against public Stellar Soroban RPC events and transaction envelopes, then recover the exact AES-256-GCM encrypted payload via Ed25519 ownership proof without repaying.",
                "tags": ["recovery", "stellar-rpc", "soroban", "ed25519", "zero-double-charge"],
                "examples": [
                    "Recover a 202 unknown_do_not_repay receipt after a dropped /settle reply",
                    "Verify SHA-256 payload digest against on-chain Stellar settlement ledger"
                ]
            },
            {
                "id": "tenant_receipt_audit",
                "name": "Tenant Receipt Ledger Audit",
                "description": "Query isolated per-tenant payment receipts, settlement transaction hashes, compute counts, and recovery counts authenticated via Bearer or X-API-Key.",
                "tags": ["audit", "receipts", "multi-tenant", "api-key"],
                "examples": [
                    "List recent x402 receipts for the authenticated tenant workspace",
                    "Inspect receipt status and SHA-256 digest by payment_id"
                ]
            },
            {
                "id": "onchain_evidence_verification",
                "name": "On-Chain Evidence & Regression Verification",
                "description": "Retrieve committed Stellar Testnet settlement evidence: the 20/20 GET dropped-settle regression (evidence/regression_20x.json) and the separate 5/5 POST /api/jobs settle-before-compute run (evidence/post_jobs.json, incl. 422 body-mismatch) for independent cryptographic verification.",
                "tags": ["evidence", "verification", "testnet", "regression"],
                "examples": [
                    "Load committed evidence/manifest.json, 20/20 GET regression and separate 5/5 POST evidence summaries",
                    "Verify POST evidence with encore_verify --post-evidence evidence/post_jobs.json",
                    "Verify settled Stellar Testnet tx hashes and SHA-256 payload digests"
                ]
            }
        ]
    })
}

/// `GET /.well-known/agent.json` — Google A2A Agent Card discovery document.
pub async fn a2a_agent_card(State(state): State<SellerState>) -> Response<Body> {
    let payload = build_a2a_agent_card_with_compat(&state.config, &state.facilitator_compat);
    json_response(StatusCode::OK, &payload, "public, max-age=300")
}

/// `POST /a2a` — Google A2A v0.2.0 JSON-RPC 2.0 endpoint referenced by `/.well-known/agent.json`.
pub async fn a2a_rpc(
    State(state): State<SellerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    handle_a2a_rpc(&state.config, Some(&state), &headers, body).await
}

async fn handle_a2a_rpc(
    config: &SellerConfig,
    state: Option<&SellerState>,
    headers: &HeaderMap,
    body: Bytes,
) -> Response<Body> {
    if body.len() > MAX_MCP_BODY_BYTES {
        return jsonrpc_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Request body exceeds 64 KiB limit",
        );
    }

    let raw_value: Value = match serde_json::from_slice(&body) {
        Ok(val) => val,
        Err(err) => {
            return jsonrpc_error_response(
                StatusCode::OK,
                Value::Null,
                JSONRPC_PARSE_ERROR,
                &format!("Parse error: {err}"),
            );
        }
    };

    let Some(obj) = raw_value.as_object() else {
        return jsonrpc_error_response(
            StatusCode::OK,
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected JSON-RPC 2.0 object",
        );
    };

    let id_field = obj.get("id").cloned();
    if let Some(ref id_val) = id_field
        && !(id_val.is_string() || id_val.is_number() || id_val.is_null())
    {
        return jsonrpc_error_response(
            StatusCode::OK,
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: id must be a string, number, or null",
        );
    }
    let response_id = id_field.unwrap_or(Value::Null);

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        );
    }

    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: method must be a non-empty string",
        );
    };

    let params = obj.get("params");

    match method {
        "agent/authenticatedExtendedCard" => {
            let card = match state {
                Some(s) => build_a2a_agent_card_with_compat(config, &s.facilitator_compat),
                None => build_a2a_agent_card(config),
            };
            jsonrpc_result_response(response_id, card)
        }
        "message/send" | "tasks/send" => {
            handle_a2a_task_send(config, state, headers, response_id, params).await
        }
        "tasks/get" => handle_a2a_task_get(state, headers, response_id, params).await,
        unknown => jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("A2A method not found: {unknown}"),
        ),
    }
}

async fn handle_a2a_task_get(
    state: Option<&SellerState>,
    headers: &HeaderMap,
    response_id: Value,
    params: Option<&Value>,
) -> Response<Body> {
    let Some(task_id) = params
        .and_then(|p| p.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
    else {
        return jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            JSONRPC_INVALID_PARAMS,
            "tasks/get requires params.id as a non-empty string",
        );
    };
    let not_found = |response_id: Value| {
        jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            A2A_TASK_NOT_FOUND,
            &format!("Task not found: {task_id}"),
        )
    };
    let Some(stored) = state.and_then(|s| s.a2a_tasks.get(task_id)) else {
        return not_found(response_id);
    };
    // Live-run/recovery tasks belong to a tenant: only that tenant may read
    // them back. Anyone else gets TaskNotFound so existence is not leaked.
    if let Some(owner) = stored.owner_tenant_id.as_deref() {
        let authorized = match state {
            Some(s) => matches!(
                resolve_cookie_or_api_key_tenant(s, headers).await,
                Ok(Some(auth)) if auth.tenant.tenant_id == owner
            ),
            None => false,
        };
        if !authorized {
            return not_found(response_id);
        }
    }
    jsonrpc_result_response(response_id, stored.task)
}

fn store_a2a_task(state: Option<&SellerState>, task: &Value, owner_tenant_id: Option<String>) {
    if let Some(s) = state {
        s.a2a_tasks.insert(task.clone(), owner_tenant_id);
    }
}

fn task_owner_tenant_id(structured: &Value) -> Option<String> {
    structured
        .get("tenant_id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn extract_a2a_action(
    params: Option<&Value>,
) -> Result<(Option<String>, Map<String, Value>), &'static str> {
    let mut merged = Map::new();
    let mut text_parts: Vec<String> = Vec::new();
    let Some(params_obj) = params.and_then(Value::as_object) else {
        return Ok((None, merged));
    };

    if let Some(parts) = params_obj
        .get("message")
        .and_then(|m| m.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                text_parts.push(text.to_string());
            }
            if let Some(data_obj) = part.get("data").and_then(Value::as_object) {
                for (k, v) in data_obj {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
    }
    if let Some(meta_obj) = params_obj.get("metadata").and_then(Value::as_object) {
        for (k, v) in meta_obj {
            merged.insert(k.clone(), v.clone());
        }
    }
    for key in ["action", "endpoint", "mode", "payment_id"] {
        if let Some(val) = params_obj.get(key) {
            merged.insert(key.to_string(), val.clone());
        }
    }

    let mut action = match merged.get("action") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(_) => return Err("action must be a non-empty string when provided"),
    };

    // Plain-text routing: structured data/metadata above always wins; text
    // only fills gaps. "quote /api/jobs" must offer /api/jobs (not the
    // /api/fee-stats default), and "run a live dropped-reply recovery ..."
    // must execute the recovery instead of returning an offer.
    if !text_parts.is_empty() {
        let text = text_parts.join(" ");
        let lower = text.to_ascii_lowercase();
        if !merged.contains_key("endpoint") {
            // Endpoint must end at a word boundary: "/api/jobs-extra" is a
            // different endpoint and must not route to "/api/jobs".
            let mentioned = ["/api/fee-stats", "/api/ledger-head", "/api/jobs"]
                .into_iter()
                .filter_map(|ep| {
                    lower.match_indices(ep).find_map(|(pos, _)| {
                        let after = lower[pos + ep.len()..].chars().next();
                        let boundary = after.is_none_or(|ch| {
                            !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
                        });
                        boundary.then_some((pos, ep))
                    })
                })
                .min_by_key(|(pos, _)| *pos)
                .map(|(_, ep)| ep);
            if let Some(endpoint) = mentioned {
                merged.insert("endpoint".to_string(), json!(endpoint));
            }
        }
        // Live execution requires explicit intent: a quote/offer request
        // that merely mentions drop-reply recovery stays on the offer path.
        // Whole-word intent only: "performance" must not read as "perform".
        let words: Vec<&str> = lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let has_word = |word: &str| words.contains(&word);
        let wants_quote = has_word("quote")
            || has_word("offer")
            || has_word("price")
            || lower.contains("payment requirements");
        let wants_execution = has_word("run") || has_word("execute") || has_word("perform");
        if action.is_none()
            && !wants_quote
            && wants_execution
            && (lower.contains("recover")
                || lower.contains("drop_reply")
                || lower.contains("drop-reply")
                || lower.contains("dropped-reply")
                || lower.contains("dropped /settle"))
        {
            action = Some("run_testnet_recovery".to_string());
            merged
                .entry("mode".to_string())
                .or_insert_with(|| json!("drop_reply"));
        }
    }
    Ok((action, merged))
}

async fn handle_a2a_task_send(
    config: &SellerConfig,
    state: Option<&SellerState>,
    headers: &HeaderMap,
    response_id: Value,
    params: Option<&Value>,
) -> Response<Body> {
    let base = public_base_url(&config.domain);
    let (action, args) = match extract_a2a_action(params) {
        Ok(parsed) => parsed,
        Err(msg) => {
            return jsonrpc_error_response(
                StatusCode::OK,
                response_id,
                JSONRPC_INVALID_PARAMS,
                msg,
            );
        }
    };
    let task_id = format!("encore-a2a-{}", uuid::Uuid::new_v4().simple());

    match action.as_deref() {
        None | Some("x402_offer") => {
            let endpoint = match args.get("endpoint") {
                None | Some(Value::Null) => "/api/fee-stats",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => {
                    return jsonrpc_error_response(
                        StatusCode::OK,
                        response_id,
                        JSONRPC_INVALID_PARAMS,
                        "endpoint must be a string ('/api/fee-stats', '/api/ledger-head', or '/api/jobs')",
                    );
                }
            };
            let offer = tool_x402_offer(
                config,
                &Map::from_iter([("endpoint".to_string(), json!(endpoint))]),
            );
            if offer["isError"].as_bool().unwrap_or(false) {
                return jsonrpc_error_response(
                    StatusCode::OK,
                    response_id,
                    JSONRPC_INVALID_PARAMS,
                    offer["structuredContent"]["message"]
                        .as_str()
                        .unwrap_or("Invalid endpoint"),
                );
            }
            let task = json!({
                "id": task_id,
                "status": {
                    "state": "completed"
                },
                "artifacts": [
                    {
                        "name": "encore402_x402_offer",
                        "parts": [
                            {
                                "kind": "data",
                                "data": offer["structuredContent"]
                            }
                        ]
                    }
                ],
                "metadata": {
                    "mcpEndpoint": format!("{base}/mcp"),
                    "sdkEsm": format!("{base}/sdk/encore402.mjs"),
                    "docsUrl": format!("{base}/docs")
                }
            });
            store_a2a_task(state, &task, None);
            jsonrpc_result_response(response_id, task)
        }
        Some("run_testnet_recovery") => {
            let tool_res = tool_run_testnet_recovery(state, headers, &args).await;
            let structured = tool_res["structuredContent"].clone();
            let attachment_incomplete = structured["ledger_attached"].as_bool() == Some(false)
                && structured["http_status"]
                    .as_u64()
                    .is_some_and(|s| (200..300).contains(&s));
            if tool_res["isError"].as_bool().unwrap_or(false) && !attachment_incomplete {
                let err_code = structured["error"].as_str().unwrap_or("execution_failed");
                let rpc_code = match err_code {
                    "unauthorized" => JSONRPC_UNAUTHORIZED,
                    "invalid_endpoint" | "invalid_mode" => JSONRPC_INVALID_PARAMS,
                    _ => JSONRPC_SERVER_ERROR,
                };
                return jsonrpc_error_response(
                    StatusCode::OK,
                    response_id,
                    rpc_code,
                    structured["message"]
                        .as_str()
                        .unwrap_or("Failed to execute live Testnet recovery"),
                );
            }
            let task_state = if attachment_incomplete {
                "completed_with_attachment_warning"
            } else {
                "completed"
            };
            let task = json!({
                "id": task_id,
                "status": {
                    "state": task_state,
                    "ledger_attached": !attachment_incomplete
                },
                "artifacts": [
                    {
                        "name": "encore402_testnet_recovery",
                        "parts": [
                            {
                                "kind": "data",
                                "data": structured
                            }
                        ]
                    }
                ],
                "metadata": {
                    "action": "run_testnet_recovery",
                    "mcpEndpoint": format!("{base}/mcp"),
                    "docsUrl": format!("{base}/docs")
                }
            });
            store_a2a_task(state, &task, task_owner_tenant_id(&structured));
            jsonrpc_result_response(response_id, task)
        }
        Some("recover_payment") => {
            let tool_res = tool_recover_payment(state, headers, &args).await;
            let structured = tool_res["structuredContent"].clone();
            if tool_res["isError"].as_bool().unwrap_or(false) {
                let err_code = structured["error"].as_str().unwrap_or("recovery_failed");
                let rpc_code = match err_code {
                    "unauthorized" | "forbidden_receipt" => JSONRPC_UNAUTHORIZED,
                    "invalid_payment_id" => JSONRPC_INVALID_PARAMS,
                    _ => JSONRPC_SERVER_ERROR,
                };
                return jsonrpc_error_response(
                    StatusCode::OK,
                    response_id,
                    rpc_code,
                    structured["message"]
                        .as_str()
                        .unwrap_or("Failed to recover payment"),
                );
            }
            let task = json!({
                "id": task_id,
                "status": {
                    "state": "completed"
                },
                "artifacts": [
                    {
                        "name": "encore402_recovery_verdict",
                        "parts": [
                            {
                                "kind": "data",
                                "data": structured
                            }
                        ]
                    }
                ],
                "metadata": {
                    "action": "recover_payment",
                    "mcpEndpoint": format!("{base}/mcp"),
                    "docsUrl": format!("{base}/docs")
                }
            });
            store_a2a_task(state, &task, task_owner_tenant_id(&structured));
            jsonrpc_result_response(response_id, task)
        }
        Some(other) => jsonrpc_error_response(
            StatusCode::OK,
            response_id,
            JSONRPC_INVALID_PARAMS,
            &format!(
                "Unsupported A2A action '{other}'; expected 'x402_offer', 'run_testnet_recovery', or 'recover_payment'"
            ),
        ),
    }
}

/// `POST /mcp` — Streamable HTTP Model Context Protocol (JSON-RPC 2.0) endpoint.
pub async fn mcp_rpc(
    State(state): State<SellerState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    handle_mcp_rpc(&state.config, Some(&state), &headers, body).await
}

async fn handle_mcp_rpc(
    config: &SellerConfig,
    state: Option<&SellerState>,
    headers: &HeaderMap,
    body: Bytes,
) -> Response<Body> {
    if body.len() > MAX_MCP_BODY_BYTES {
        return jsonrpc_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Request body exceeds 64 KiB limit",
        );
    }

    let raw_value: Value = match serde_json::from_slice(&body) {
        Ok(val) => val,
        Err(err) => {
            return jsonrpc_error_response(
                StatusCode::OK,
                Value::Null,
                JSONRPC_PARSE_ERROR,
                &format!("Parse error: {err}"),
            );
        }
    };

    if let Some(items) = raw_value.as_array() {
        if items.is_empty() {
            return jsonrpc_error_response(
                StatusCode::OK,
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: batch array must not be empty",
            );
        }
        if items.len() > MAX_MCP_BATCH_SIZE {
            return jsonrpc_error_response(
                StatusCode::OK,
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: batch array exceeds maximum size of 20",
            );
        }

        let mut responses = Vec::with_capacity(items.len());
        for item in items {
            if let Some(resp_val) = dispatch_mcp_value(config, state, headers, item).await {
                responses.push(resp_val);
            }
        }
        if responses.is_empty() {
            return accepted_empty_response();
        }
        return json_response(StatusCode::OK, &Value::Array(responses), "no-store");
    }

    match dispatch_mcp_value(config, state, headers, &raw_value).await {
        Some(resp_val) => json_response(StatusCode::OK, &resp_val, "no-store"),
        None => accepted_empty_response(),
    }
}

async fn dispatch_mcp_value(
    config: &SellerConfig,
    state: Option<&SellerState>,
    headers: &HeaderMap,
    raw_value: &Value,
) -> Option<Value> {
    let Some(obj) = raw_value.as_object() else {
        return Some(jsonrpc_error_value(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: expected JSON-RPC 2.0 object",
        ));
    };

    let id_field = obj.get("id").cloned();
    if let Some(ref id_val) = id_field
        && !(id_val.is_string() || id_val.is_number() || id_val.is_null())
    {
        return Some(jsonrpc_error_value(
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: id must be a string, number, or null",
        ));
    }
    let response_id = id_field.clone().unwrap_or(Value::Null);

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(jsonrpc_error_value(
            response_id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }

    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return Some(jsonrpc_error_value(
            response_id,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: method must be a non-empty string",
        ));
    };

    let params = obj.get("params").cloned();

    match method {
        "initialize" => Some(jsonrpc_result_value(
            response_id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": "encore402-mcp",
                    "version": SERVICE_VERSION
                }
            }),
        )),
        "notifications/initialized" => {
            if id_field.is_none() || matches!(id_field, Some(Value::Null)) {
                None
            } else {
                Some(jsonrpc_result_value(response_id, json!({})))
            }
        }
        "ping" => Some(jsonrpc_result_value(response_id, json!({}))),
        "tools/list" => Some(jsonrpc_result_value(
            response_id,
            json!({ "tools": mcp_tools_list() }),
        )),
        "tools/call" => {
            Some(handle_tools_call_value(config, state, headers, response_id, params).await)
        }
        unknown => Some(jsonrpc_error_value(
            response_id,
            JSONRPC_METHOD_NOT_FOUND,
            &format!("Method not found: {unknown}"),
        )),
    }
}

fn mcp_tools_list() -> Value {
    json!([
        {
            "name": "encore_x402_offer",
            "description": "Return live Stellar x402 v2 Exact payment requirements (0.01 USDC, USDC SAC contract, payTo, network, facilitator, executionMode, idempotency profile) for a paid Encore402 GET or POST endpoint.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "endpoint": {
                        "type": "string",
                        "enum": ["/api/fee-stats", "/api/ledger-head", "/api/jobs"],
                        "description": "Paid Encore402 endpoint path (GET /api/fee-stats, GET /api/ledger-head, POST /api/jobs)."
                    }
                },
                "required": ["endpoint"],
                "additionalProperties": false
            }
        },
        {
            "name": "encore_get_receipt",
            "description": "Fetch live receipt state, SHA-256 payload digest, settled Stellar tx hash, ledger, compute_count, and recovery_count from PostgreSQL by payment_id. After a dropped /settle reply the receipt may still be pending/unknown_do_not_repay: poll this tool until status is paid (paid_pending_execution means the worker is executing the settled POST) before calling encore_recover_payment, and never repay while polling.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "payment_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Idempotent X-Payment-Id identifier for the receipt."
                    }
                },
                "required": ["payment_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "encore_list_tenant_receipts",
            "description": "List isolated payment receipts for the authenticated tenant from PostgreSQL. Requires Authorization: Bearer enc_live_... or X-API-Key header.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "default": 25,
                        "description": "Maximum number of receipts to return (1..100)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "encore_get_verified_evidence",
            "description": "Load the committed Stellar Testnet evidence manifest (evidence/manifest.json), the 20/20 GET dropped-settle regression summary (evidence/regression_20x.json), and the separate 5/5 POST /api/jobs settle-before-compute evidence summary (evidence/post_jobs.json, incl. dropped-settle PAID_PENDING_EXECUTION recovery and 422 body-mismatch; verify with encore_verify --post-evidence evidence/post_jobs.json).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "encore_run_testnet_recovery",
            "description": "Execute a REAL 0.01 USDC Stellar Testnet x402 payment with dropped /settle reply (0 txHash) on a GET endpoint (compute-before-settle) or POST /api/jobs (settle-before-compute, PAID_PENDING_EXECUTION), recover the exact SHA-256 response via public Stellar RPC, verify identical unpaid Twin Order B stays blocked at HTTP 409, and attach both receipts to the authenticated tenant ledger. Mode body_mismatch (POST /api/jobs only) replays the same Idempotency-Key with a different JSON body and must return 422 idempotency_key_reuse with zero recompute. The run may return while reconciliation is still finishing (Order A/B HTTP 202): poll encore_get_receipt until status is paid, then call encore_recover_payment; never repay. Requires Authorization: Bearer enc_live_... or X-API-Key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "endpoint": {
                        "type": "string",
                        "enum": ["/api/fee-stats", "/api/ledger-head", "/api/jobs"],
                        "default": "/api/fee-stats",
                        "description": "Paid Encore402 Stellar Testnet endpoint to execute (GET /api/fee-stats and GET /api/ledger-head are compute-before-settle; POST /api/jobs is settle-before-compute)."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["drop_reply", "normal", "body_mismatch"],
                        "default": "drop_reply",
                        "description": "Fault injection mode: 'drop_reply' forces a dropped /settle reply with 0 txHash and recovers via public Stellar RPC; 'normal' completes inline HTTP 200; 'body_mismatch' (POST /api/jobs only) reuses the paid Idempotency-Key with a different body and expects 422 idempotency_key_reuse with zero recompute."
                    },
                    "payment_id": {
                        "type": "string",
                        "description": "Optional, body_mismatch only: paid POST payment_id to reuse for the 422 attempt when the demo buyer still holds it; otherwise a fresh paid POST runs first."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "encore_recover_payment",
            "description": "Execute a live Ed25519 recovery claim for a payment_id (poll encore_get_receipt until status is paid first if reconciliation is still pending; never repay): re-claiming a settled Order A returns HTTP 200 with byte-identical SHA-256 and zero second USDC transfer, while attacking an unpaid Twin Order B returns HTTP 409 Conflict. Requires Authorization: Bearer enc_live_... or X-API-Key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "payment_id": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "The X-Payment-Id of the Order A or unpaid Twin Order B receipt to claim or test."
                    }
                },
                "required": ["payment_id"],
                "additionalProperties": false
            }
        }
    ])
}

async fn handle_tools_call_value(
    config: &SellerConfig,
    state: Option<&SellerState>,
    headers: &HeaderMap,
    response_id: Value,
    params: Option<Value>,
) -> Value {
    let Some(params_obj) = params.as_ref().and_then(Value::as_object) else {
        return jsonrpc_error_value(
            response_id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: expected object with tool name",
        );
    };

    let Some(tool_name) = params_obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
    else {
        return jsonrpc_error_value(
            response_id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: name must be a non-empty string",
        );
    };

    let arguments = match params_obj.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return jsonrpc_error_value(
                response_id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: arguments must be a JSON object",
            );
        }
    };

    let result = match tool_name {
        "encore_x402_offer" => tool_x402_offer(config, &arguments),
        "encore_get_receipt" => tool_get_receipt(state, &arguments).await,
        "encore_list_tenant_receipts" => {
            tool_list_tenant_receipts(state, headers, &arguments).await
        }
        "encore_get_verified_evidence" => tool_get_verified_evidence(config).await,
        "encore_run_testnet_recovery" => {
            tool_run_testnet_recovery(state, headers, &arguments).await
        }
        "encore_recover_payment" => tool_recover_payment(state, headers, &arguments).await,
        unknown => {
            return jsonrpc_error_value(
                response_id,
                JSONRPC_INVALID_PARAMS,
                &format!("Unknown tool: {unknown}"),
            );
        }
    };

    jsonrpc_result_value(response_id, result)
}

fn tool_x402_offer(config: &SellerConfig, args: &Map<String, Value>) -> Value {
    let Some(endpoint) = args.get("endpoint").and_then(Value::as_str) else {
        return mcp_tool_result(
            json!({
                "error": "invalid_endpoint",
                "message": "endpoint is required and must be '/api/fee-stats', '/api/ledger-head', or '/api/jobs'"
            }),
            true,
        );
    };

    let (description, method, execution_mode, compute_units) = match endpoint {
        "/api/fee-stats" => (
            "Live Stellar Testnet Soroban fee stats snapshot (0.01 USDC)",
            "GET",
            ExecutionMode::ComputeBeforeSettle,
            1,
        ),
        "/api/ledger-head" => (
            "Live Stellar Testnet latest ledger head snapshot (0.01 USDC)",
            "GET",
            ExecutionMode::ComputeBeforeSettle,
            1,
        ),
        "/api/jobs" => (
            "Deterministic paid job result with body-bound idempotency; settlement confirms before compute (0.01 USDC)",
            "POST",
            ExecutionMode::SettleBeforeCompute,
            config.max_compute_units_per_payment,
        ),
        _ => {
            return mcp_tool_result(
                json!({
                    "error": "invalid_endpoint",
                    "message": "endpoint must be '/api/fee-stats', '/api/ledger-head', or '/api/jobs'"
                }),
                true,
            );
        }
    };

    let base = public_base_url(&config.domain);
    let resource = ResourceInfo {
        url: format!("{base}{endpoint}"),
        description: description.to_string(),
        mime_type: "application/json".to_string(),
    };
    let idempotency = IdempotencyExtension::new(
        execution_mode,
        if endpoint == "/api/jobs" {
            config.paid_post_body_limit_bytes as u64
        } else {
            0
        },
        compute_units,
    );
    let requirements = PaymentRequirements {
        scheme: "exact".to_string(),
        network: STELLAR_TESTNET_NETWORK.to_string(),
        amount: config.price_stroops.to_string(),
        asset: STELLAR_TESTNET_USDC_SAC.to_string(),
        pay_to: config.seller_pay_to.clone(),
        max_timeout_seconds: 60,
        extra: PaymentRequirementsExtra {
            are_fees_sponsored: true,
            extensions: Some(PaymentRequirementsExtensions {
                idempotency: Some(idempotency),
            }),
        },
    };

    mcp_tool_result(
        json!({
            "x402Version": 2,
            "endpoint": endpoint,
            "method": method,
            "executionMode": execution_mode.as_str(),
            "amountUsdc": format_stroops_as_usdc(config.price_stroops),
            "amountStroops": config.price_stroops,
            "network": STELLAR_TESTNET_NETWORK,
            "asset": STELLAR_TESTNET_USDC_SAC,
            "payTo": config.seller_pay_to,
            "facilitator": config.public_facilitator_url,
            "stellarRpcUrl": config.stellar_rpc_url,
            "idempotencyHeader": encore_stellar::PAYMENT_ID_HEADER_NAME,
            "idempotencyKeyAlias": encore_stellar::IDEMPOTENCY_KEY_HEADER_NAME,
            "idempotencyProfile": encore_stellar::IDEMPOTENCY_PROFILE_ID,
            "bodyLimitBytes": if endpoint == "/api/jobs" { json!(config.paid_post_body_limit_bytes) } else { json!(null) },
            "resource": resource,
            "accepts": [requirements],
            "recoveryEndpoints": {
                "receipt": format!("{base}/api/receipts/{{payment_id}}"),
                "challenge": format!("{base}/api/recovery/challenge"),
                "claim": format!("{base}/api/recovery/claim")
            }
        }),
        false,
    )
}

async fn tool_get_receipt(state: Option<&SellerState>, args: &Map<String, Value>) -> Value {
    let Some(payment_id) = args
        .get("payment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
    else {
        return mcp_tool_result(
            json!({
                "error": "invalid_payment_id",
                "message": "payment_id must be 1..=128 non-whitespace printable characters"
            }),
            true,
        );
    };

    let Some(seller_state) = state else {
        return mcp_tool_result(
            json!({
                "error": "database_unavailable",
                "message": "PostgreSQL receipt store is not connected"
            }),
            true,
        );
    };

    match seller_state.db.get_receipt(payment_id).await {
        Ok(Some(rec)) => {
            let public_rec = receipt_to_public_response(rec);
            let value = serde_json::to_value(public_rec).unwrap_or_else(|_| json!({}));
            mcp_tool_result(value, false)
        }
        Ok(None) => mcp_tool_result(
            json!({
                "error": "receipt_not_found",
                "payment_id": payment_id,
                "message": format!("No receipt found for payment_id '{payment_id}'")
            }),
            true,
        ),
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "MCP encore_get_receipt DB lookup failed");
            mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to load receipt from PostgreSQL"
                }),
                true,
            )
        }
    }
}

async fn tool_list_tenant_receipts(
    state: Option<&SellerState>,
    headers: &HeaderMap,
    args: &Map<String, Value>,
) -> Value {
    let limit: i64 = match args.get("limit") {
        None | Some(Value::Null) => 25,
        Some(val) => match val.as_i64() {
            Some(n) if (1..=100).contains(&n) => n,
            _ => {
                return mcp_tool_result(
                    json!({
                        "error": "invalid_limit",
                        "message": "limit must be an integer between 1 and 100"
                    }),
                    true,
                );
            }
        },
    };

    let Some(seller_state) = state else {
        if extract_api_key_header(headers).is_none() && extract_session_cookie(headers).is_none() {
            return unauthenticated_mcp_tool_error();
        }
        return mcp_tool_result(
            json!({
                "error": "database_unavailable",
                "message": "PostgreSQL tenant store is not connected"
            }),
            true,
        );
    };

    let auth = match resolve_cookie_or_api_key_tenant(seller_state, headers).await {
        Ok(Some(auth)) => auth,
        Ok(None) => return unauthenticated_mcp_tool_error(),
        Err(err) => {
            error!(error = %err, "MCP encore_list_tenant_receipts auth lookup failed");
            return mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to verify tenant authentication"
                }),
                true,
            );
        }
    };

    let receipts = match seller_state
        .db
        .list_tenant_receipts(&auth.tenant.tenant_id, limit)
        .await
    {
        Ok(rows) => rows,
        Err(err) => {
            error!(
                tenant_id = %auth.tenant.tenant_id,
                error = %err,
                "MCP encore_list_tenant_receipts DB query failed"
            );
            return mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to load tenant receipt ledger"
                }),
                true,
            );
        }
    };

    let public_receipts: Vec<_> = receipts
        .into_iter()
        .map(receipt_to_public_response)
        .collect();

    mcp_tool_result(
        json!({
            "tenant_id": auth.tenant.tenant_id,
            "auth_method": auth.auth_method.as_str(),
            "limit": limit,
            "count": public_receipts.len(),
            "receipts": public_receipts
        }),
        false,
    )
}

async fn tool_get_verified_evidence(config: &SellerConfig) -> Value {
    match load_evidence_bundle(&config.evidence_dir).await {
        Ok(bundle) => {
            let trials_count = bundle
                .regression_trials
                .as_ref()
                .and_then(Value::as_array)
                .map(Vec::len);
            mcp_tool_result(
                json!({
                    "manifest": bundle.manifest,
                    "regression_summary": bundle.regression_summary,
                    "regression_trials_count": trials_count,
                    "post_evidence": bundle.post_evidence
                }),
                false,
            )
        }
        Err(EvidenceLoadError::NotFound) => mcp_tool_result(
            json!({
                "error": "evidence_manifest_not_found",
                "message": "Committed evidence/manifest.json was not found"
            }),
            true,
        ),
        Err(EvidenceLoadError::ReadFailed(err)) => {
            warn!(error = %err, "MCP encore_get_verified_evidence failed to read manifest");
            mcp_tool_result(
                json!({
                    "error": "evidence_read_error",
                    "message": "Failed to read committed evidence manifest"
                }),
                true,
            )
        }
        Err(EvidenceLoadError::InvalidJson(err)) => {
            warn!(error = %err, "MCP encore_get_verified_evidence manifest JSON invalid");
            mcp_tool_result(
                json!({
                    "error": "evidence_invalid_json",
                    "message": "Committed evidence manifest contains invalid JSON"
                }),
                true,
            )
        }
    }
}

async fn tool_run_testnet_recovery(
    state: Option<&SellerState>,
    headers: &HeaderMap,
    args: &Map<String, Value>,
) -> Value {
    let endpoint = match args.get("endpoint") {
        None | Some(Value::Null) => "/api/fee-stats",
        Some(val) => match val.as_str() {
            Some(ep @ ("/api/fee-stats" | "/api/ledger-head" | "/api/jobs")) => ep,
            _ => {
                return mcp_tool_result(
                    json!({
                        "error": "invalid_endpoint",
                        "message": "endpoint must be '/api/fee-stats', '/api/ledger-head', or '/api/jobs'"
                    }),
                    true,
                );
            }
        },
    };

    let mode = match args.get("mode") {
        None | Some(Value::Null) => "drop_reply",
        Some(val) => match val.as_str() {
            Some(m @ ("drop_reply" | "normal" | "body_mismatch")) => m,
            _ => {
                return mcp_tool_result(
                    json!({
                        "error": "invalid_mode",
                        "message": "mode must be 'drop_reply', 'normal', or 'body_mismatch'"
                    }),
                    true,
                );
            }
        },
    };

    if mode == "body_mismatch" && endpoint != "/api/jobs" {
        return mcp_tool_result(
            json!({
                "error": "invalid_mode_for_endpoint",
                "message": "mode 'body_mismatch' requires endpoint '/api/jobs'"
            }),
            true,
        );
    }
    let payment_id = match args.get("payment_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        Some(_) => {
            return mcp_tool_result(
                json!({
                    "error": "invalid_payment_id",
                    "message": "payment_id must be a non-empty string"
                }),
                true,
            );
        }
    };

    // Live execution via MCP/A2A strictly requires an explicit Bearer / X-API-Key header
    // (never browser session cookies) to eliminate cross-site/same-site CSRF on state-changing runs.
    if extract_api_key_header(headers).is_none() {
        return unauthenticated_mcp_tool_error();
    }

    let Some(seller_state) = state else {
        return mcp_tool_result(
            json!({
                "error": "database_unavailable",
                "message": "PostgreSQL tenant store is not connected"
            }),
            true,
        );
    };

    let auth = match resolve_cookie_or_api_key_tenant(seller_state, headers).await {
        Ok(Some(auth)) if auth.auth_method == TenantAuthMethod::ApiKey => auth,
        Ok(_) => return unauthenticated_mcp_tool_error(),
        Err(err) => {
            error!(error = %err, "MCP/A2A encore_run_testnet_recovery auth lookup failed");
            return mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to verify tenant authentication"
                }),
                true,
            );
        }
    };

    // Share one unified execution quota bucket per tenant across both MCP and A2A.
    let rate_limit_key = format!("agent-run:{}", auth.tenant.tenant_id);
    let req = DemoRunRequest {
        endpoint: Some(endpoint.to_string()),
        mode: Some(mode.to_string()),
        payment_id,
        run_id: None,
    };

    match execute_demo_run_for_tenant(
        seller_state,
        &rate_limit_key,
        Some(&auth.tenant.tenant_id),
        req,
        false,
    )
    .await
    {
        Ok(exec) => {
            let ledger_attached = exec.attachment_failures.is_empty();
            let is_err = !exec.status.is_success() || !ledger_attached;
            mcp_tool_result(
                json!({
                    "tenant_id": auth.tenant.tenant_id,
                    "auth_method": auth.auth_method.as_str(),
                    "endpoint": endpoint,
                    "mode": mode,
                    "http_status": exec.status.as_u16(),
                    "ledger_attached": ledger_attached,
                    "attachment_failures": exec.attachment_failures,
                    "result": exec.body
                }),
                is_err,
            )
        }
        Err((status, err_body)) => mcp_tool_result(
            json!({
                "error": err_body["error"].as_str().unwrap_or("execution_failed"),
                "http_status": status.as_u16(),
                "message": err_body["message"].as_str().unwrap_or("Live Testnet recovery execution failed"),
                "details": err_body
            }),
            true,
        ),
    }
}

async fn tool_recover_payment(
    state: Option<&SellerState>,
    headers: &HeaderMap,
    args: &Map<String, Value>,
) -> Value {
    let Some(payment_id) = args
        .get("payment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
    else {
        return mcp_tool_result(
            json!({
                "error": "invalid_payment_id",
                "message": "payment_id must be 1..=128 non-whitespace printable characters"
            }),
            true,
        );
    };

    // Require explicit Bearer / X-API-Key header (reject cookie auth to eliminate CSRF).
    if extract_api_key_header(headers).is_none() {
        return unauthenticated_mcp_tool_error();
    }

    let Some(seller_state) = state else {
        return mcp_tool_result(
            json!({
                "error": "database_unavailable",
                "message": "PostgreSQL tenant store is not connected"
            }),
            true,
        );
    };

    let auth = match resolve_cookie_or_api_key_tenant(seller_state, headers).await {
        Ok(Some(auth)) if auth.auth_method == TenantAuthMethod::ApiKey => auth,
        Ok(_) => return unauthenticated_mcp_tool_error(),
        Err(err) => {
            error!(error = %err, "MCP/A2A encore_recover_payment auth lookup failed");
            return mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to verify tenant authentication"
                }),
                true,
            );
        }
    };

    // Enforce tenant isolation before invoking live Ed25519 recovery claim.
    match seller_state.db.get_receipt(payment_id).await {
        Ok(Some(rec)) => {
            if let Some(owner) = rec.tenant_id.as_deref()
                && owner != auth.tenant.tenant_id
            {
                return mcp_tool_result(
                    json!({
                        "error": "forbidden_receipt",
                        "payment_id": payment_id,
                        "message": "Receipt belongs to a different tenant workspace"
                    }),
                    true,
                );
            }
        }
        Ok(None) => {
            return mcp_tool_result(
                json!({
                    "error": "receipt_not_found",
                    "payment_id": payment_id,
                    "message": format!("No receipt found for payment_id '{payment_id}'")
                }),
                true,
            );
        }
        Err(err) => {
            error!(payment_id = %payment_id, error = %err, "MCP/A2A encore_recover_payment DB check failed");
            return mcp_tool_result(
                json!({
                    "error": "database_error",
                    "message": "Failed to verify receipt ownership"
                }),
                true,
            );
        }
    }

    match execute_demo_recover(seller_state, payment_id).await {
        Ok((status, body)) => {
            let verdict = if status == StatusCode::OK {
                "recovered_200"
            } else if status == StatusCode::CONFLICT {
                "blocked_409"
            } else {
                "error"
            };
            // HTTP 200 (paid Order A recovered with 0 new tx) and HTTP 409 (unpaid Twin Order B
            // strictly blocked) are both valid, expected cryptographic verdicts.
            let is_err = status != StatusCode::OK && status != StatusCode::CONFLICT;
            mcp_tool_result(
                json!({
                    "tenant_id": auth.tenant.tenant_id,
                    "auth_method": auth.auth_method.as_str(),
                    "payment_id": payment_id,
                    "http_status": status.as_u16(),
                    "verdict": verdict,
                    "result": body
                }),
                is_err,
            )
        }
        Err((status, err_body)) => mcp_tool_result(
            json!({
                "error": err_body["error"].as_str().unwrap_or("recovery_failed"),
                "http_status": status.as_u16(),
                "message": err_body["message"].as_str().unwrap_or("Failed to recover payment"),
                "details": err_body
            }),
            true,
        ),
    }
}

fn unauthenticated_mcp_tool_error() -> Value {
    mcp_tool_result(
        json!({
            "error": "unauthorized",
            "message": "Authentication required: provide Authorization: Bearer enc_live_... or X-API-Key header"
        }),
        true,
    )
}

fn mcp_tool_result(structured: Value, is_error: bool) -> Value {
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ],
        "structuredContent": structured,
        "isError": is_error
    })
}

fn jsonrpc_result_value(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error_value(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn jsonrpc_result_response(id: Value, result: Value) -> Response<Body> {
    let payload = jsonrpc_result_value(id, result);
    json_response(StatusCode::OK, &payload, "no-store")
}

fn jsonrpc_error_response(
    status: StatusCode,
    id: Value,
    code: i64,
    message: &str,
) -> Response<Body> {
    let payload = jsonrpc_error_value(id, code, message);
    json_response(status, &payload, "no-store")
}

fn accepted_empty_response() -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::ACCEPTED;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn json_response(status: StatusCode, value: &Value, cache_control: &'static str) -> Response<Body> {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    resp
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::Router;
    use axum::routing::{get, post};
    use tower_http::cors::CorsLayer;

    use super::*;
    use crate::handlers::demo_sdk_mjs;

    fn test_config(domain: &str, evidence_dir: String) -> SellerConfig {
        SellerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            database_url: "postgres://unused:unused@127.0.0.1:5432/unused".to_string(),
            encryption_key: "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
                .to_string(),
            stellar_rpc_url: "https://soroban-testnet.stellar.org".to_string(),
            horizon_url: "https://horizon-testnet.stellar.org".to_string(),
            facilitator_url: "http://proxy:4021".to_string(),
            public_facilitator_url: "https://testnet.rail402.dev".to_string(),
            seller_pay_to: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK".to_string(),
            domain: domain.to_string(),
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
            evidence_dir,
        }
    }

    fn workspace_evidence_dir() -> String {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../evidence")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn public_base_url_handles_prod_and_localhost() {
        assert_eq!(public_base_url("encore402.dev"), "https://encore402.dev");
        assert_eq!(
            public_base_url("HTTPS://encore402.dev/"),
            "https://encore402.dev"
        );
        assert_eq!(
            public_base_url("HTTP://127.0.0.1:4020"),
            "http://127.0.0.1:4020"
        );
        assert_eq!(public_base_url("localhost"), "http://localhost:4020");
        assert_eq!(public_base_url("localhost:4020"), "http://localhost:4020");
        assert_eq!(public_base_url("127.0.0.1:4020"), "http://127.0.0.1:4020");
        assert_eq!(format_stroops_as_usdc(100_000), "0.01");
        assert_eq!(format_stroops_as_usdc(10_000_000), "1.0");
        assert_eq!(format_stroops_as_usdc(-5_000_000), "-0.5");
        assert_eq!(format_stroops_as_usdc(-15_000_000), "-1.5");
    }

    #[test]
    fn a2a_agent_card_contains_required_fields_and_skills() {
        let cfg = test_config("encore402.dev", workspace_evidence_dir());
        let card = build_a2a_agent_card(&cfg);

        assert_eq!(card["name"], "Encore402");
        assert_eq!(card["url"], "https://encore402.dev/a2a");
        assert_eq!(card["version"], "0.1.0");
        assert_eq!(card["protocolVersion"], "0.2.0");
        assert_eq!(card["provider"]["organization"], "SIERA Labs");
        assert_eq!(card["provider"]["url"], "https://sieralabs.com");
        assert_eq!(card["documentationUrl"], "https://encore402.dev/docs");
        assert_eq!(card["capabilities"]["streaming"], false);
        assert_eq!(card["capabilities"]["pushNotifications"], false);
        assert_eq!(card["capabilities"]["stateTransitionHistory"], true);
        assert_eq!(
            card["authentication"]["schemes"],
            json!(["Bearer", "X-API-Key", "x402-Stellar-Exact"])
        );
        assert_eq!(card["defaultInputModes"], json!(["application/json"]));
        assert_eq!(card["defaultOutputModes"], json!(["application/json"]));
        assert_eq!(card["endpoints"]["a2a"], "https://encore402.dev/a2a");
        assert_eq!(card["endpoints"]["mcp"], "https://encore402.dev/mcp");
        assert_eq!(
            card["endpoints"]["sdk_esm"],
            "https://encore402.dev/sdk/encore402.mjs"
        );
        assert_eq!(
            card["endpoints"]["evidence_manifest"],
            "https://encore402.dev/api/evidence/manifest"
        );
        assert_eq!(
            card["endpoints"]["paid_endpoints"],
            json!(["/api/fee-stats", "/api/ledger-head", "/api/jobs"])
        );
        assert_eq!(
            card["idempotency"]["profile"],
            "stellar-x402-idempotency-v1"
        );
        assert_eq!(
            card["idempotency"]["headers"],
            json!(["X-Payment-Id", "Idempotency-Key"])
        );
        assert_eq!(
            card["facilitatorCompatibility"]["idempotencyMode"],
            "encore_local"
        );
        assert_eq!(
            card["facilitatorCompatibility"]["dependsOnNativeExtension"],
            false
        );
        let details = card["endpoints"]["paid_endpoint_details"]
            .as_array()
            .expect("paid_endpoint_details");
        assert_eq!(details.len(), 3);
        assert_eq!(details[2]["method"], "POST");
        assert_eq!(details[2]["path"], "/api/jobs");
        assert_eq!(details[2]["executionMode"], "settle_before_compute");
        assert_eq!(details[2]["computeUnits"], 64);
        assert_eq!(details[2]["bodyLimitBytes"], 131_072);

        let skills = card["skills"].as_array().expect("skills array");
        assert_eq!(skills.len(), 5);
        let ids: Vec<&str> = skills.iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "x402_idempotent_paid_get",
                "live_testnet_recovery_execution",
                "rpc_settlement_recovery",
                "tenant_receipt_audit",
                "onchain_evidence_verification"
            ]
        );
        for skill in skills {
            assert!(skill["name"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(skill["description"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(skill["tags"].as_array().is_some_and(|a| !a.is_empty()));
            assert!(skill["examples"].as_array().is_some_and(|a| !a.is_empty()));
        }

        // Localhost domain maps cleanly to http://localhost:4020
        let local_cfg = test_config("localhost", workspace_evidence_dir());
        let local_card = build_a2a_agent_card(&local_cfg);
        assert_eq!(local_card["url"], "http://localhost:4020/a2a");
        assert_eq!(local_card["endpoints"]["a2a"], "http://localhost:4020/a2a");
        assert_eq!(local_card["endpoints"]["mcp"], "http://localhost:4020/mcp");
    }

    #[tokio::test]
    async fn http_a2a_sdk_and_mcp_protocol_end_to_end() {
        let cfg = Arc::new(test_config("encore402.dev", workspace_evidence_dir()));

        let app = Router::new()
            .route(
                "/.well-known/agent.json",
                get({
                    let cfg = Arc::clone(&cfg);
                    move || {
                        let cfg = Arc::clone(&cfg);
                        async move {
                            let card = build_a2a_agent_card(&cfg);
                            json_response(StatusCode::OK, &card, "public, max-age=300")
                        }
                    }
                }),
            )
            .route(
                "/a2a",
                post({
                    let cfg = Arc::clone(&cfg);
                    move |headers: HeaderMap, body: Bytes| {
                        let cfg = Arc::clone(&cfg);
                        async move { handle_a2a_rpc(&cfg, None, &headers, body).await }
                    }
                }),
            )
            .route(
                "/mcp",
                post({
                    let cfg = Arc::clone(&cfg);
                    move |headers: HeaderMap, body: Bytes| {
                        let cfg = Arc::clone(&cfg);
                        async move { handle_mcp_rpc(&cfg, None, &headers, body).await }
                    }
                }),
            )
            .route("/sdk/encore402.mjs", get(demo_sdk_mjs))
            .layer(CorsLayer::permissive());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. GET /.well-known/agent.json
        let card_resp = client
            .get(format!("{base}/.well-known/agent.json"))
            .header("origin", "https://external-agent.example")
            .send()
            .await
            .unwrap();
        assert_eq!(card_resp.status(), StatusCode::OK);
        assert_eq!(
            card_resp.headers().get(CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert_eq!(
            card_resp.headers().get(CACHE_CONTROL).unwrap(),
            "public, max-age=300"
        );
        assert_eq!(
            card_resp
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "*"
        );
        let card_json: Value = card_resp.json().await.unwrap();
        assert_eq!(card_json["name"], "Encore402");
        assert_eq!(card_json["endpoints"]["mcp"], "https://encore402.dev/mcp");

        // 2. GET /sdk/encore402.mjs
        let sdk_resp = client
            .get(format!("{base}/sdk/encore402.mjs"))
            .header("origin", "https://external-app.example")
            .send()
            .await
            .unwrap();
        assert_eq!(sdk_resp.status(), StatusCode::OK);
        assert_eq!(
            sdk_resp.headers().get(CONTENT_TYPE).unwrap(),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            sdk_resp
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "*"
        );
        let sdk_body = sdk_resp.text().await.unwrap();
        assert!(!sdk_body.trim().is_empty());

        // 3. POST /mcp — initialize
        let init_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "1.0.0" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init_resp["jsonrpc"], "2.0");
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "encore402-mcp");
        assert_eq!(
            init_resp["result"]["capabilities"]["tools"]["listChanged"],
            false
        );

        // 4. POST /mcp — notifications/initialized (no id -> 202 Accepted, empty body)
        let notif_resp = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(notif_resp.status(), StatusCode::ACCEPTED);
        assert!(notif_resp.bytes().await.unwrap().is_empty());

        // 5. POST /mcp — ping
        let ping_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "ping-1",
                "method": "ping"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ping_resp["id"], "ping-1");
        assert_eq!(ping_resp["result"], json!({}));

        // 6. POST /mcp — tools/list
        let list_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);
        let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            tool_names,
            vec![
                "encore_x402_offer",
                "encore_get_receipt",
                "encore_list_tenant_receipts",
                "encore_get_verified_evidence",
                "encore_run_testnet_recovery",
                "encore_recover_payment"
            ]
        );

        // Receipt/recovery descriptions must tell agents to poll, never repay.
        let get_receipt_desc = tools
            .iter()
            .find(|t| t["name"] == "encore_get_receipt")
            .and_then(|t| t["description"].as_str())
            .unwrap_or_default();
        assert!(get_receipt_desc.contains("poll"), "{get_receipt_desc}");
        assert!(
            get_receipt_desc.contains("never repay"),
            "{get_receipt_desc}"
        );
        let run_desc = tools
            .iter()
            .find(|t| t["name"] == "encore_run_testnet_recovery")
            .and_then(|t| t["description"].as_str())
            .unwrap_or_default();
        assert!(run_desc.contains("poll encore_get_receipt"), "{run_desc}");

        // 7. POST /mcp — tools/call encore_x402_offer
        let offer_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "encore_x402_offer",
                    "arguments": { "endpoint": "/api/fee-stats" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(offer_resp["result"]["isError"], false);
        assert_eq!(
            offer_resp["result"]["structuredContent"]["network"],
            STELLAR_TESTNET_NETWORK
        );
        assert_eq!(
            offer_resp["result"]["structuredContent"]["asset"],
            STELLAR_TESTNET_USDC_SAC
        );
        assert_eq!(
            offer_resp["result"]["structuredContent"]["amountUsdc"],
            "0.01"
        );
        assert_eq!(
            offer_resp["result"]["structuredContent"]["payTo"],
            "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK"
        );
        assert_eq!(
            offer_resp["result"]["structuredContent"]["facilitator"],
            "https://testnet.rail402.dev"
        );
        assert_eq!(offer_resp["result"]["content"][0]["type"], "text");

        // 7b. POST /mcp — tools/call encore_x402_offer (/api/ledger-head + invalid endpoint)
        let ledger_offer: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "3b",
                "method": "tools/call",
                "params": {
                    "name": "encore_x402_offer",
                    "arguments": { "endpoint": "/api/ledger-head" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ledger_offer["result"]["isError"], false);
        assert_eq!(
            ledger_offer["result"]["structuredContent"]["endpoint"],
            "/api/ledger-head"
        );

        let bad_offer: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "3c",
                "method": "tools/call",
                "params": {
                    "name": "encore_x402_offer",
                    "arguments": { "endpoint": "/api/unknown" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_offer["result"]["isError"], true);
        assert_eq!(
            bad_offer["result"]["structuredContent"]["error"],
            "invalid_endpoint"
        );

        // 8. POST /mcp — tools/call encore_get_verified_evidence
        let evidence_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "encore_get_verified_evidence",
                    "arguments": {}
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(evidence_resp["result"]["isError"], false);
        assert_eq!(
            evidence_resp["result"]["structuredContent"]["manifest"]["network"],
            "stellar:testnet"
        );
        assert_eq!(
            evidence_resp["result"]["structuredContent"]["regression_summary"]["trials_passed"],
            20
        );
        assert_eq!(
            evidence_resp["result"]["structuredContent"]["regression_summary"]["all_passed"],
            true
        );

        // 9. POST /mcp — tools/call encore_list_tenant_receipts (unauthenticated -> isError: true)
        let unauth_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "encore_list_tenant_receipts",
                    "arguments": { "limit": 10 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unauth_resp["result"]["isError"], true);
        assert_eq!(
            unauth_resp["result"]["structuredContent"]["error"],
            "unauthorized"
        );

        // 9b. Invalid limit and invalid payment_id return structured MCP tool errors.
        let bad_limit_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "5b",
                "method": "tools/call",
                "params": {
                    "name": "encore_list_tenant_receipts",
                    "arguments": { "limit": 500 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_limit_resp["result"]["isError"], true);
        assert_eq!(
            bad_limit_resp["result"]["structuredContent"]["error"],
            "invalid_limit"
        );

        let bad_pid_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "5c",
                "method": "tools/call",
                "params": {
                    "name": "encore_get_receipt",
                    "arguments": { "payment_id": "   " }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_pid_resp["result"]["isError"], true);
        assert_eq!(
            bad_pid_resp["result"]["structuredContent"]["error"],
            "invalid_payment_id"
        );

        // 10. POST /mcp — unknown method -> -32601 Method not found
        let unknown_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "resources/nonexistent"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unknown_resp["id"], 6);
        assert_eq!(unknown_resp["error"]["code"], JSONRPC_METHOD_NOT_FOUND);

        // 10b. Unknown tool -> -32602 Invalid params; wrong jsonrpc -> -32600 Invalid Request.
        let unknown_tool_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "6b",
                "method": "tools/call",
                "params": { "name": "nonexistent_tool", "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unknown_tool_resp["error"]["code"], JSONRPC_INVALID_PARAMS);

        let invalid_req_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "1.0",
                "id": "6c",
                "method": "ping"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(invalid_req_resp["error"]["code"], JSONRPC_INVALID_REQUEST);

        // 11. POST /mcp — invalid JSON -> -32700 Parse error
        let parse_err_resp: Value = client
            .post(format!("{base}/mcp"))
            .header(CONTENT_TYPE, "application/json")
            .body("{not valid json")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(parse_err_resp["error"]["code"], JSONRPC_PARSE_ERROR);

        // 12. POST /mcp — JSON-RPC 2.0 batch array + empty batch rejection
        let batch_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!([
                { "jsonrpc": "2.0", "id": "b1", "method": "ping" },
                { "jsonrpc": "2.0", "method": "notifications/initialized" },
                { "jsonrpc": "2.0", "id": "b2", "method": "tools/list" }
            ]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let batch_arr = batch_resp.as_array().expect("batch array response");
        assert_eq!(batch_arr.len(), 2);
        assert_eq!(batch_arr[0]["id"], "b1");
        assert_eq!(batch_arr[1]["id"], "b2");

        let empty_batch_resp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!([]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(empty_batch_resp["error"]["code"], JSONRPC_INVALID_REQUEST);

        // 13. POST /a2a — message/send & agent/authenticatedExtendedCard
        let a2a_msg_resp: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-1",
                "method": "message/send",
                "params": { "message": { "role": "user", "parts": [{ "kind": "text", "text": "fee stats offer" }] } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_msg_resp["id"], "a2a-1");
        assert_eq!(a2a_msg_resp["result"]["status"]["state"], "completed");
        assert_eq!(
            a2a_msg_resp["result"]["artifacts"][0]["parts"][0]["data"]["endpoint"],
            "/api/fee-stats"
        );

        // 13a. A2A plain-text routing honors the endpoint named in the text.
        for (text, expected) in [
            ("quote /api/jobs", "/api/jobs"),
            ("quote /api/ledger-head", "/api/ledger-head"),
            ("quote /api/fee-stats", "/api/fee-stats"),
        ] {
            let resp: Value = client
                .post(format!("{base}/a2a"))
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": "a2a-text",
                    "method": "message/send",
                    "params": { "message": { "role": "user", "parts": [{ "kind": "text", "text": text }] } }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(
                resp["result"]["artifacts"][0]["parts"][0]["data"]["endpoint"], expected,
                "text routing for {text}"
            );
            assert_eq!(
                resp["result"]["artifacts"][0]["parts"][0]["data"]["facilitator"],
                "https://testnet.rail402.dev",
                "offer must not leak the internal proxy facilitator"
            );
        }

        // A quote mentioning drop-reply recovery stays on the offer path.
        let a2a_quote_recovery: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-quote-recovery",
                "method": "message/send",
                "params": { "message": { "role": "user", "parts": [{ "kind": "text", "text": "quote /api/jobs with drop_reply recovery" }] } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            a2a_quote_recovery["result"]["artifacts"][0]["parts"][0]["data"]["endpoint"],
            "/api/jobs"
        );

        // Longer endpoint names and substring intent must not misroute.
        for text in [
            "quote /api/jobs-extra",
            "Describe dropped-reply recovery performance on /api/jobs",
        ] {
            let resp: Value = client
                .post(format!("{base}/a2a"))
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": "a2a-boundary",
                    "method": "message/send",
                    "params": { "message": { "role": "user", "parts": [{ "kind": "text", "text": text }] } }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(
                resp.get("error").is_none(),
                "boundary text {text} must stay on the offer path: {resp}"
            );
        }

        // Text asking to run a recovery routes to execution (auth-gated here),
        // not to an offer.
        let a2a_text_run: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-text-run",
                "method": "message/send",
                "params": { "message": { "role": "user", "parts": [{ "kind": "text", "text": "Run a live dropped-reply recovery on /api/fee-stats" }] } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_text_run["error"]["code"], JSONRPC_UNAUTHORIZED);

        // tasks/get exists: unknown id -> A2A TaskNotFound (-32001),
        // missing id -> invalid params. (This harness has no SellerState
        // store; the live server returns stored tasks.)
        let a2a_get_unknown: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-get-unknown",
                "method": "tasks/get",
                "params": { "id": "encore-a2a-does-not-exist" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_get_unknown["error"]["code"], A2A_TASK_NOT_FOUND);
        let a2a_get_missing: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-get-missing",
                "method": "tasks/get",
                "params": {}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_get_missing["error"]["code"], JSONRPC_INVALID_PARAMS);

        let a2a_card_resp: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-2",
                "method": "agent/authenticatedExtendedCard"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_card_resp["result"]["url"], "https://encore402.dev/a2a");

        // 13b. Unauthenticated live execution via MCP & A2A is strictly rejected.
        let unauth_run_mcp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "mcp-run-unauth",
                "method": "tools/call",
                "params": {
                    "name": "encore_run_testnet_recovery",
                    "arguments": { "endpoint": "/api/fee-stats", "mode": "drop_reply" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unauth_run_mcp["result"]["isError"], true);
        assert_eq!(
            unauth_run_mcp["result"]["structuredContent"]["error"],
            "unauthorized"
        );

        let invalid_mode_mcp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "mcp-run-bad-mode",
                "method": "tools/call",
                "params": {
                    "name": "encore_run_testnet_recovery",
                    "arguments": { "endpoint": "/api/fee-stats", "mode": "invalid_mode" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(invalid_mode_mcp["result"]["isError"], true);
        assert_eq!(
            invalid_mode_mcp["result"]["structuredContent"]["error"],
            "invalid_mode"
        );

        let unauth_recover_mcp: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "mcp-recover-unauth",
                "method": "tools/call",
                "params": {
                    "name": "encore_recover_payment",
                    "arguments": { "payment_id": "pay-order-a" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unauth_recover_mcp["result"]["isError"], true);
        assert_eq!(
            unauth_recover_mcp["result"]["structuredContent"]["error"],
            "unauthorized"
        );

        let unauth_a2a_run: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-run-unauth",
                "method": "tasks/send",
                "params": {
                    "action": "run_testnet_recovery",
                    "endpoint": "/api/fee-stats",
                    "mode": "drop_reply"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unauth_a2a_run["error"]["code"], JSONRPC_UNAUTHORIZED);

        let bad_a2a_action: Value = client
            .post(format!("{base}/a2a"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-bad-action",
                "method": "tasks/send",
                "params": {
                    "action": "nonexistent_action"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_a2a_action["error"]["code"], JSONRPC_INVALID_PARAMS);

        // 14. POST /mcp — oversized body > 64 KiB -> 413 Payload Too Large
        let oversized = vec![b' '; MAX_MCP_BODY_BYTES + 1];
        let big_resp = client
            .post(format!("{base}/mcp"))
            .body(oversized)
            .send()
            .await
            .unwrap();
        assert_eq!(big_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

        server.abort();
    }

    #[tokio::test]
    async fn mcp_router_db_backed_receipts_when_database_url_set() {
        let Ok(db_url) = std::env::var("DATABASE_URL") else {
            return;
        };
        if db_url.trim().is_empty() {
            return;
        }

        let mut cfg = test_config("encore402.dev", workspace_evidence_dir());
        cfg.database_url = db_url;

        // Spin up a local mock demo buyer so authenticated MCP & A2A live execution can be verified end-to-end.
        let mock_buyer_app = Router::new()
            .route(
                "/run",
                post(|axum::Json(req): axum::Json<DemoRunRequest>| async move {
                    axum::Json(json!({
                        "endpoint": req.endpoint.unwrap_or_else(|| "/api/fee-stats".to_string()),
                        "mode": req.mode.unwrap_or_else(|| "drop_reply".to_string()),
                        "order_a": {
                            "payment_id": "mock-order-a",
                            "http_status": 200,
                            "settled_tx_hash": "77cbc217deadbeef",
                            "settled_ledger": 6314500,
                            "payload_sha256": "ab".repeat(32)
                        },
                        "order_b": {
                            "payment_id": "mock-order-b",
                            "http_status": 409,
                            "settled_tx_hash": null
                        }
                    }))
                }),
            )
            .route(
                "/recover",
                post(
                    |axum::Json(req): axum::Json<crate::handlers::DemoRecoverRequest>| async move {
                        if req.payment_id.contains("unpaid") {
                            (
                                StatusCode::CONFLICT,
                                axum::Json(json!({
                                    "error": "payment_not_settled",
                                    "payment_id": req.payment_id
                                })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "payment_id": req.payment_id,
                                    "recovered": true,
                                    "payload_sha256": "ab".repeat(32)
                                })),
                            )
                        }
                    },
                ),
            );
        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock demo buyer");
        let mock_addr = mock_listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_buyer_app).await;
        });
        cfg.demo_buyer_url = Some(format!("http://{mock_addr}"));

        let state = SellerState::from_config(cfg).await.expect("seller state");
        let db = state.db.clone();
        let app = crate::build_router(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // Provision a tenant + API key + receipt in DB.
        let wallet = crate::tenant_auth::generate_ephemeral_guest_wallet();
        let tenant = db
            .upsert_tenant(
                &wallet,
                "freighter",
                "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK",
                600,
            )
            .await
            .unwrap();
        let (plaintext_key, key_prefix, key_hash) = crate::tenant_auth::generate_tenant_api_key();
        db.create_tenant_api_key(&tenant.tenant_id, "MCP Test Key", &key_prefix, &key_hash)
            .await
            .unwrap();

        let pid = format!("mcp-test-{}", uuid::Uuid::new_v4().simple());
        db.lock_pending_receipt(&encore_db::NewPendingReceipt {
            payment_id: pid.clone(),
            payer_address: wallet,
            recipient_address: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK"
                .to_string(),
            network: STELLAR_TESTNET_NETWORK.to_string(),
            asset_contract: STELLAR_TESTNET_USDC_SAC.to_string(),
            amount_stroops: 100_000,
            request_fingerprint: format!("fp-{pid}"),
            auth_nonce: 4242,
            signature_expiration_ledger: 999_999,
            auth_entry_fingerprint: format!("entry-{pid}"),
            auth_intent_fingerprint: format!("intent-{pid}"),
            start_ledger: 100,
            execution_mode: "compute_before_settle".to_string(),
            compute_units: 1,
            compute_count: 1,
            payload_ready: true,
            payload_ciphertext: Some(vec![1, 2, 3]),
            payload_nonce: Some(vec![0; 12]),
            payload_sha256: "ab".repeat(32),
            request_body_ciphertext: None,
            request_body_nonce: None,
            request_body_sha256: None,
            retention_seconds: 600,
        })
        .await
        .unwrap();
        db.attach_receipt_to_tenant(&pid, &tenant.tenant_id)
            .await
            .unwrap();

        // Verify mounted routes on build_router directly:
        let card = client
            .get(format!("{base}/.well-known/agent.json"))
            .send()
            .await
            .unwrap();
        assert_eq!(card.status(), StatusCode::OK);

        let sdk = client
            .get(format!("{base}/sdk/encore402.mjs"))
            .send()
            .await
            .unwrap();
        assert_eq!(sdk.status(), StatusCode::OK);

        // encore_get_receipt returns the live DB receipt.
        let get_rec: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "encore_get_receipt",
                    "arguments": { "payment_id": pid }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(get_rec["result"]["isError"], false);
        assert_eq!(get_rec["result"]["structuredContent"]["payment_id"], pid);

        // encore_list_tenant_receipts authenticated via Authorization: Bearer enc_live_...
        let list_rec: Value = client
            .post(format!("{base}/mcp"))
            .header("authorization", format!("Bearer {plaintext_key}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "encore_list_tenant_receipts",
                    "arguments": { "limit": 5 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list_rec["result"]["isError"], false);
        assert_eq!(
            list_rec["result"]["structuredContent"]["tenant_id"],
            tenant.tenant_id
        );
        assert!(
            list_rec["result"]["structuredContent"]["receipts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["payment_id"] == pid)
        );

        // Authenticated MCP encore_run_testnet_recovery executes against mock demo buyer.
        let mcp_run: Value = client
            .post(format!("{base}/mcp"))
            .header("authorization", format!("Bearer {plaintext_key}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "encore_run_testnet_recovery",
                    "arguments": { "endpoint": "/api/fee-stats", "mode": "drop_reply" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mcp_run["result"]["isError"], false);
        assert_eq!(mcp_run["result"]["structuredContent"]["http_status"], 200);
        assert_eq!(
            mcp_run["result"]["structuredContent"]["result"]["order_a"]["settled_ledger"],
            6314500
        );

        // Authenticated MCP encore_recover_payment returns recovered_200 on owned receipt.
        let mcp_rec: Value = client
            .post(format!("{base}/mcp"))
            .header("authorization", format!("Bearer {plaintext_key}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "encore_recover_payment",
                    "arguments": { "payment_id": pid }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mcp_rec["result"]["isError"], false);
        assert_eq!(
            mcp_rec["result"]["structuredContent"]["verdict"],
            "recovered_200"
        );

        // Authenticated A2A tasks/send with action = run_testnet_recovery returns live artifact.
        let a2a_run: Value = client
            .post(format!("{base}/a2a"))
            .header("authorization", format!("Bearer {plaintext_key}"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tasks/send",
                "params": {
                    "action": "run_testnet_recovery",
                    "endpoint": "/api/ledger-head",
                    "mode": "drop_reply"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(a2a_run["result"]["status"]["state"], "completed");
        assert_eq!(
            a2a_run["result"]["artifacts"][0]["name"],
            "encore402_testnet_recovery"
        );
        assert_eq!(
            a2a_run["result"]["artifacts"][0]["parts"][0]["data"]["endpoint"],
            "/api/ledger-head"
        );

        mock_server.abort();
        server.abort();
    }
}
