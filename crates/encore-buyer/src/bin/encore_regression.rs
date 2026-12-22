use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use ed25519_dalek::SigningKey;
use encore_buyer::{
    BuyerWalletState, DEFAULT_SELLER_URL, PaymentRequiredBody, RecoveryChallengeResponse,
    SignedOrderMeta, build_signed_x402_order, compute_expiration_ledger, ensure_funded,
    extract_host_for_log, random_positive_nonce, read_bounded_body, validate_seller_url,
    validate_stellar_rpc_url,
};
use encore_receipt::{
    OwnershipChallenge, compute_job_result_bytes, compute_request_fingerprint_v2,
    compute_sha256_hex, job_compute_units, sign_challenge,
};
use encore_stellar::reconcile::{PendingAuthExpectation, evaluate_candidate_match};
use encore_stellar::types::{ExecutionMode, PaymentRequirements, ResourceInfo};
use encore_stellar::xdr_auth::{
    decode_transaction_envelope, extract_exact_transfer, signing_key_to_g_address,
};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, STELLAR_TESTNET_NETWORK, STELLAR_TESTNET_USDC_SAC, StellarRpcClient,
};
use rand::rngs::OsRng;
use reqwest::Client;
use reqwest::redirect::Policy;
use serde::Serialize;
use serde_json::{Value, json};
use stellar_strkey::ed25519::PrivateKey;
use tokio::sync::Mutex;
use uuid::Uuid;

const DEFAULT_TRIALS: usize = 20;
const DEFAULT_OUT_PATH: &str = "evidence/regression_20x.json";
const RECONCILE_POLL_TIMEOUT_SECS: u64 = 45;
const RESTART_HEALTHZ_TIMEOUT_SECS: u64 = 30;

const PAYMENT_SIGNATURE_HEADER: &str = "payment-signature";
const PAYMENT_ID_HEADER: &str = "x-payment-id";
const ENCORE_PAYMENT_ID_HEADER: &str = "x-encore-payment-id";
const ENCORE_DIGEST_HEADER: &str = "x-encore-digest";
const ENCORE_REPLAY_HEADER: &str = "x-encore-replay";
const ENCORE_EXECUTION_MODE_HEADER: &str = "x-encore-execution-mode";
const ENCORE_IDEMPOTENCY_MODE_HEADER: &str = "x-encore-idempotency-mode";

const DROP_SETTLE_REPLY_HEADER: &str = "x-encore-drop-settle-reply";

const POST_ENDPOINT: &str = "/api/jobs";
const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
const POST_BODY_CONTENT_TYPE: &str = "application/json";
const ORDER_B_SKIP_UPSTREAM: &str = "skip-upstream";
const POST_EVIDENCE_ENV: &str = "POST_EVIDENCE";
const POST_ONLY_ENV: &str = "POST_ONLY";
const POST_EVIDENCE_OUT_ENV: &str = "POST_EVIDENCE_OUT";
const DEFAULT_POST_EVIDENCE_OUT: &str = "evidence/post_jobs.json";
const RECOVERY_STATUS_POLL_INTERVAL_MS: u64 = 50;

#[derive(Debug, Serialize)]
struct NormalRunReport {
    endpoint: String,
    payment_id: String,
    passed: bool,
    http_status: Option<u16>,
    header_payment_id: Option<String>,
    header_digest: Option<String>,
    body_sha256: Option<String>,
    digest_matches_body: bool,
    elapsed_ms: u128,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct NegativeControlReport {
    payment_id: String,
    auth_nonce: i64,
    auth_entry_fingerprint: String,
    initial_http_status: Option<u16>,
    initial_status_field: Option<String>,
    initial_has_plaintext_payload: bool,
    claim_http_status: Option<u16>,
    claim_has_plaintext_payload: bool,
    strictly_locked: bool,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct PostCaseReport {
    case: String,
    payment_id: String,
    passed: bool,
    http_statuses: Vec<u16>,
    details: Value,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct PostEvidenceReport {
    endpoint: String,
    total_cases: usize,
    passed_cases: usize,
    all_passed: bool,
    cases: Vec<PostCaseReport>,
}

#[derive(Debug, Serialize)]
struct TrialReport {
    trial: usize,
    endpoint: String,
    payment_id: String,
    auth_nonce: Option<i64>,
    auth_entry_fingerprint: Option<String>,
    drop_http_status: Option<u16>,
    drop_status_field: Option<String>,
    drop_has_plaintext_payload: bool,
    digest_before: Option<String>,
    restart_triggered: bool,
    restart_command_ok: Option<bool>,
    restart_healthz_ok: Option<bool>,
    final_receipt_status: Option<String>,
    settled_tx_hash: Option<String>,
    settled_ledger: Option<i64>,
    recovery_ms: Option<u128>,
    claim1_http_status: Option<u16>,
    claim1_digest_verified: bool,
    claim1_sha256_matches_before: bool,
    claim1_compute_count: Option<i64>,
    claim1_recovery_count: Option<i64>,
    claim2_http_status: Option<u16>,
    claim2_digest_verified: bool,
    claim2_sha256_matches_before: bool,
    claim2_compute_count: Option<i64>,
    claim2_recovery_count: Option<i64>,
    claim2_same_tx_hash: bool,
    negative_control: Option<NegativeControlReport>,
    passed: bool,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct LatencyStats {
    count: usize,
    min_ms: Option<u128>,
    median_ms: Option<u128>,
    p95_ms: Option<u128>,
    max_ms: Option<u128>,
}

#[derive(Debug, Serialize)]
struct RegressionSummary {
    all_passed: bool,
    normal_fee_stats_passed: bool,
    normal_ledger_head_passed: bool,
    trials_total: usize,
    trials_passed: usize,
    trials_failed: usize,
    negative_controls_total: usize,
    negative_controls_locked: usize,
    restart_trial: Option<usize>,
    restart_survived: Option<bool>,
    recovery_latency: LatencyStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_evidence_passed: Option<bool>,
}

#[derive(Debug, Serialize)]
struct RegressionReport {
    schema_version: u32,
    started_at: String,
    finished_at: String,
    network: String,
    seller_host: String,
    stellar_rpc_host: String,
    buyer_address: String,
    normal_fee_stats: NormalRunReport,
    normal_ledger_head: NormalRunReport,
    trials: Vec<TrialReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_evidence: Option<PostEvidenceReport>,
    summary: RegressionSummary,
}

fn optional_env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn load_buyer_key() -> Result<SigningKey, String> {
    match std::env::var("DEMO_BUYER_SECRET") {
        Ok(raw) if !raw.trim().is_empty() => {
            let private = PrivateKey::from_string(raw.trim()).map_err(|_| {
                "DEMO_BUYER_SECRET must be a valid Stellar secret seed (S...)".to_string()
            })?;
            Ok(SigningKey::from_bytes(&private.0))
        }
        _ => Ok(SigningKey::generate(&mut OsRng)),
    }
}

fn has_plaintext_payload(body: &Value) -> bool {
    body.get("payload").is_some()
        || body.get("feeStats").is_some()
        || body.get("ledgerHead").is_some()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn compute_latency_stats(mut samples: Vec<u128>) -> LatencyStats {
    if samples.is_empty() {
        return LatencyStats {
            count: 0,
            min_ms: None,
            median_ms: None,
            p95_ms: None,
            max_ms: None,
        };
    }
    samples.sort_unstable();
    let len = samples.len();
    let min_ms = Some(samples[0]);
    let max_ms = Some(samples[len - 1]);
    let median_ms = if len.is_multiple_of(2) {
        Some((samples[len / 2 - 1] + samples[len / 2]) / 2)
    } else {
        Some(samples[len / 2])
    };
    let p95_idx = ((len * 95).div_ceil(100)).saturating_sub(1).min(len - 1);
    let p95_ms = Some(samples[p95_idx]);

    LatencyStats {
        count: len,
        min_ms,
        median_ms,
        p95_ms,
        max_ms,
    }
}

async fn fetch_payment_required(
    http: &Client,
    seller_url: &str,
    endpoint: &str,
) -> Result<PaymentRequiredBody, String> {
    let url = format!("{seller_url}{endpoint}");
    let mut resp = http
        .get(&url)
        .send()
        .await
        .map_err(|err| format!("GET {endpoint} (402 probe) failed: {err}"))?;
    let status = resp.status();
    let bytes = read_bounded_body(&mut resp).await?;
    if status != reqwest::StatusCode::PAYMENT_REQUIRED {
        return Err(format!(
            "expected HTTP 402 from {endpoint}, got {}",
            status.as_u16()
        ));
    }
    serde_json::from_slice::<PaymentRequiredBody>(&bytes)
        .map_err(|err| format!("failed parsing 402 JSON from {endpoint}: {err}"))
}

async fn run_normal_paid_request(
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
    endpoint: &str,
    label: &str,
) -> NormalRunReport {
    let started = Instant::now();
    let payment_id = format!("reg-norm-{label}-{}", Uuid::new_v4());

    if let Err(err) = ensure_funded(buyer_key, wallet_state).await {
        return NormalRunReport {
            endpoint: endpoint.to_string(),
            payment_id,
            passed: false,
            http_status: None,
            header_payment_id: None,
            header_digest: None,
            body_sha256: None,
            digest_matches_body: false,
            elapsed_ms: started.elapsed().as_millis(),
            error: Some(err),
        };
    }

    let pr = match fetch_payment_required(http, seller_url, endpoint).await {
        Ok(v) => v,
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: None,
                header_payment_id: None,
                header_digest: None,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(err),
            };
        }
    };
    let Some(requirements) = pr.accepts.first() else {
        return NormalRunReport {
            endpoint: endpoint.to_string(),
            payment_id,
            passed: false,
            http_status: None,
            header_payment_id: None,
            header_digest: None,
            body_sha256: None,
            digest_matches_body: false,
            elapsed_ms: started.elapsed().as_millis(),
            error: Some("402 response missing accepts requirements".to_string()),
        };
    };

    let latest = match rpc.get_latest_ledger().await {
        Ok(l) => l,
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: None,
                header_payment_id: None,
                header_digest: None,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(format!("getLatestLedger failed: {err}")),
            };
        }
    };

    let nonce = random_positive_nonce();
    let (payload, _meta) = match build_signed_x402_order(
        rpc,
        buyer_key,
        requirements,
        &pr.resource,
        nonce,
        compute_expiration_ledger(latest.sequence, requirements.max_timeout_seconds),
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: None,
                header_payment_id: None,
                header_digest: None,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(err),
            };
        }
    };

    let sig_b64 = match serde_json::to_vec(&payload) {
        Ok(bytes) => BASE64_STANDARD.encode(bytes),
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: None,
                header_payment_id: None,
                header_digest: None,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(format!("failed serializing payment payload: {err}")),
            };
        }
    };

    let url = format!("{seller_url}{endpoint}");
    let mut resp = match http
        .get(&url)
        .header(PAYMENT_ID_HEADER, &payment_id)
        .header(PAYMENT_SIGNATURE_HEADER, &sig_b64)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: None,
                header_payment_id: None,
                header_digest: None,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(format!("paid GET {endpoint} failed: {err}")),
            };
        }
    };

    let status = resp.status().as_u16();
    let header_payment_id = resp
        .headers()
        .get(ENCORE_PAYMENT_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let header_digest = resp
        .headers()
        .get(ENCORE_DIGEST_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body_bytes = match read_bounded_body(&mut resp).await {
        Ok(b) => b,
        Err(err) => {
            return NormalRunReport {
                endpoint: endpoint.to_string(),
                payment_id,
                passed: false,
                http_status: Some(status),
                header_payment_id,
                header_digest,
                body_sha256: None,
                digest_matches_body: false,
                elapsed_ms: started.elapsed().as_millis(),
                error: Some(err),
            };
        }
    };

    if status == 200 || status == 202 {
        let mut wallet = wallet_state.lock().await;
        wallet.successful_spends = wallet.successful_spends.saturating_add(1);
    }

    let body_sha256 = compute_sha256_hex(&body_bytes);
    let digest_matches_body = header_digest
        .as_deref()
        .map(|d| is_valid_sha256_hex(d) && d == body_sha256)
        .unwrap_or(false);
    let pid_matches = header_payment_id.as_deref() == Some(payment_id.as_str());
    let passed = status == 200 && digest_matches_body && pid_matches;

    let error = if passed {
        None
    } else {
        Some(format!(
            "normal paid request mismatch: status={status}, pid_matches={pid_matches}, digest_matches={digest_matches_body}"
        ))
    };

    NormalRunReport {
        endpoint: endpoint.to_string(),
        payment_id,
        passed,
        http_status: Some(status),
        header_payment_id,
        header_digest,
        body_sha256: Some(body_sha256),
        digest_matches_body,
        elapsed_ms: started.elapsed().as_millis(),
        error,
    }
}

async fn execute_recovery_claim(
    http: &Client,
    seller_url: &str,
    buyer_key: &SigningKey,
    payment_id: &str,
) -> Result<(u16, Value), String> {
    let challenge_url = format!("{seller_url}/api/recovery/challenge");
    let mut ch_resp = http
        .post(&challenge_url)
        .json(&json!({ "payment_id": payment_id }))
        .send()
        .await
        .map_err(|err| format!("POST /api/recovery/challenge failed: {err}"))?;
    let ch_status = ch_resp.status();
    let ch_bytes = read_bounded_body(&mut ch_resp).await?;
    if !ch_status.is_success() {
        return Err(format!(
            "POST /api/recovery/challenge returned HTTP {}",
            ch_status.as_u16()
        ));
    }
    let ch: RecoveryChallengeResponse = serde_json::from_slice(&ch_bytes)
        .map_err(|err| format!("invalid recovery challenge JSON: {err}"))?;

    let challenge = OwnershipChallenge {
        challenge_nonce: ch.challenge_nonce.clone(),
        payment_id: ch.payment_id.clone(),
        payer_address: ch.payer_address.clone(),
        domain: ch.domain.clone(),
        expires_at_unix: ch.expires_at_unix,
    };
    let signature_b64 = sign_challenge(&challenge, buyer_key);

    let claim_url = format!("{seller_url}/api/recovery/claim");
    let mut claim_resp = http
        .post(&claim_url)
        .json(&json!({
            "payment_id": challenge.payment_id,
            "challenge_nonce": challenge.challenge_nonce,
            "signature_b64": signature_b64
        }))
        .send()
        .await
        .map_err(|err| format!("POST /api/recovery/claim failed: {err}"))?;
    let claim_status = claim_resp.status().as_u16();
    let claim_bytes = read_bounded_body(&mut claim_resp).await?;
    let claim_body = serde_json::from_slice::<Value>(&claim_bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&claim_bytes).into_owned()));
    Ok((claim_status, claim_body))
}

async fn wait_for_seller_healthz(http: &Client, seller_url: &str, timeout_secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let url = format!("{seller_url}/healthz");
    while Instant::now() < deadline {
        if let Ok(resp) = http.get(&url).send().await
            && resp.status().is_success()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

#[allow(clippy::too_many_arguments)]
async fn run_dropped_reply_trial(
    trial: usize,
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
    include_negative_control: bool,
    restart_cmd: Option<&str>,
) -> TrialReport {
    let endpoint = "/api/fee-stats";
    let order_a_id = format!("reg-a-t{trial:02}-{}", Uuid::new_v4());
    let mut report = TrialReport {
        trial,
        endpoint: endpoint.to_string(),
        payment_id: order_a_id.clone(),
        auth_nonce: None,
        auth_entry_fingerprint: None,
        drop_http_status: None,
        drop_status_field: None,
        drop_has_plaintext_payload: false,
        digest_before: None,
        restart_triggered: false,
        restart_command_ok: None,
        restart_healthz_ok: None,
        final_receipt_status: None,
        settled_tx_hash: None,
        settled_ledger: None,
        recovery_ms: None,
        claim1_http_status: None,
        claim1_digest_verified: false,
        claim1_sha256_matches_before: false,
        claim1_compute_count: None,
        claim1_recovery_count: None,
        claim2_http_status: None,
        claim2_digest_verified: false,
        claim2_sha256_matches_before: false,
        claim2_compute_count: None,
        claim2_recovery_count: None,
        claim2_same_tx_hash: false,
        negative_control: None,
        passed: false,
        error: None,
    };

    if let Err(err) = ensure_funded(buyer_key, wallet_state).await {
        report.error = Some(err);
        return report;
    }

    let pr = match fetch_payment_required(http, seller_url, endpoint).await {
        Ok(v) => v,
        Err(err) => {
            report.error = Some(err);
            return report;
        }
    };
    let Some(requirements) = pr.accepts.first() else {
        report.error = Some("402 response missing accepts requirements".to_string());
        return report;
    };

    let latest = match rpc.get_latest_ledger().await {
        Ok(l) => l,
        Err(err) => {
            report.error = Some(format!("getLatestLedger failed: {err}"));
            return report;
        }
    };
    let expiration_ledger =
        compute_expiration_ledger(latest.sequence, requirements.max_timeout_seconds);
    let nonce_a = random_positive_nonce();
    let mut nonce_b = random_positive_nonce();
    while nonce_b == nonce_a {
        nonce_b = random_positive_nonce();
    }

    let target_url = format!("{seller_url}{endpoint}");

    // Optional Negative Control Order B (trial 1 and every 5th trial: 1, 5, 10, 15, 20).
    let mut order_b_report: Option<NegativeControlReport> = None;
    if include_negative_control {
        let order_b_id = format!("reg-b-t{trial:02}-{}", Uuid::new_v4());
        match build_signed_x402_order(
            rpc,
            buyer_key,
            requirements,
            &pr.resource,
            nonce_b,
            expiration_ledger,
        )
        .await
        {
            Ok((payload_b, meta_b)) => {
                let b64_b = match serde_json::to_vec(&payload_b) {
                    Ok(bytes) => BASE64_STANDARD.encode(bytes),
                    Err(err) => {
                        report.error = Some(format!("failed serializing Order B: {err}"));
                        return report;
                    }
                };
                match http
                    .get(&target_url)
                    .header(PAYMENT_ID_HEADER, &order_b_id)
                    .header(PAYMENT_SIGNATURE_HEADER, &b64_b)
                    .header(DROP_SETTLE_REPLY_HEADER, "skip-upstream")
                    .send()
                    .await
                {
                    Ok(mut resp_b) => {
                        let status_b = resp_b.status().as_u16();
                        let bytes_b = read_bounded_body(&mut resp_b).await.unwrap_or_default();
                        let body_b =
                            serde_json::from_slice::<Value>(&bytes_b).unwrap_or(Value::Null);
                        let status_field = body_b
                            .get("status")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let has_plain = has_plaintext_payload(&body_b);
                        order_b_report = Some(NegativeControlReport {
                            payment_id: order_b_id,
                            auth_nonce: meta_b.auth_nonce,
                            auth_entry_fingerprint: meta_b.auth_entry_fingerprint,
                            initial_http_status: Some(status_b),
                            initial_status_field: status_field,
                            initial_has_plaintext_payload: has_plain,
                            claim_http_status: None,
                            claim_has_plaintext_payload: false,
                            strictly_locked: false,
                            error: None,
                        });
                    }
                    Err(err) => {
                        order_b_report = Some(NegativeControlReport {
                            payment_id: order_b_id,
                            auth_nonce: meta_b.auth_nonce,
                            auth_entry_fingerprint: meta_b.auth_entry_fingerprint,
                            initial_http_status: None,
                            initial_status_field: None,
                            initial_has_plaintext_payload: false,
                            claim_http_status: None,
                            claim_has_plaintext_payload: false,
                            strictly_locked: false,
                            error: Some(format!("Order B request failed: {err}")),
                        });
                    }
                }
            }
            Err(err) => {
                report.error = Some(format!("failed signing Negative Control Order B: {err}"));
                return report;
            }
        }
    }

    // Build and send Order A with x-encore-drop-settle-reply: 1.
    let (payload_a, meta_a) = match build_signed_x402_order(
        rpc,
        buyer_key,
        requirements,
        &pr.resource,
        nonce_a,
        expiration_ledger,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            report.negative_control = order_b_report;
            report.error = Some(format!("failed signing Order A: {err}"));
            return report;
        }
    };
    report.auth_nonce = Some(meta_a.auth_nonce);
    report.auth_entry_fingerprint = Some(meta_a.auth_entry_fingerprint);

    let b64_a = match serde_json::to_vec(&payload_a) {
        Ok(bytes) => BASE64_STANDARD.encode(bytes),
        Err(err) => {
            report.negative_control = order_b_report;
            report.error = Some(format!("failed serializing Order A: {err}"));
            return report;
        }
    };

    let mut resp_a = match http
        .get(&target_url)
        .header(PAYMENT_ID_HEADER, &order_a_id)
        .header(PAYMENT_SIGNATURE_HEADER, &b64_a)
        .header(DROP_SETTLE_REPLY_HEADER, "1")
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            report.negative_control = order_b_report;
            report.error = Some(format!("Order A request failed: {err}"));
            return report;
        }
    };
    let drop_received_at = Instant::now();
    let status_a = resp_a.status().as_u16();
    report.drop_http_status = Some(status_a);
    let bytes_a = match read_bounded_body(&mut resp_a).await {
        Ok(b) => b,
        Err(err) => {
            report.negative_control = order_b_report;
            report.error = Some(err);
            return report;
        }
    };
    if status_a == 200 || status_a == 202 {
        let mut wallet = wallet_state.lock().await;
        wallet.successful_spends = wallet.successful_spends.saturating_add(1);
    }

    let body_a = serde_json::from_slice::<Value>(&bytes_a).unwrap_or(Value::Null);
    report.drop_status_field = body_a
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_owned);
    report.drop_has_plaintext_payload = has_plaintext_payload(&body_a);
    let digest_before = body_a
        .get("payload_sha256")
        .and_then(Value::as_str)
        .map(str::to_owned);
    report.digest_before = digest_before.clone();

    if status_a != 202
        || report.drop_status_field.as_deref() != Some("unknown_do_not_repay")
        || report.drop_has_plaintext_payload
        || digest_before
            .as_deref()
            .map(|d| !is_valid_sha256_hex(d))
            .unwrap_or(true)
    {
        report.negative_control = order_b_report;
        report.error = Some(format!(
            "unexpected Order A dropped-reply response: status={status_a}, status_field={:?}, has_plaintext={}, digest_valid={}",
            report.drop_status_field,
            report.drop_has_plaintext_payload,
            digest_before
                .as_deref()
                .map(is_valid_sha256_hex)
                .unwrap_or(false)
        ));
        return report;
    }

    // Optional mid-flight restart right after 202 Accepted (BEFORE reconciliation completes!).
    if let Some(cmd_str) = restart_cmd {
        report.restart_triggered = true;
        println!("  [Trial {trial:02}] Triggering mid-flight restart right after 202 Accepted...");
        let cmd_owned = cmd_str.to_string();
        let cmd_ok = tokio::task::spawn_blocking(move || {
            Command::new("sh")
                .arg("-c")
                .arg(&cmd_owned)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false);
        report.restart_command_ok = Some(cmd_ok);
        let health_ok =
            wait_for_seller_healthz(http, seller_url, RESTART_HEALTHZ_TIMEOUT_SECS).await;
        report.restart_healthz_ok = Some(health_ok);
        if !cmd_ok || !health_ok {
            report.negative_control = order_b_report;
            report.error = Some(format!(
                "mid-flight restart failed: command_ok={cmd_ok}, healthz_ok={health_ok}"
            ));
            return report;
        }
    }

    // Poll GET /api/receipts/{order_a_id} up to 45s until status == "paid".
    let poll_deadline = Instant::now() + Duration::from_secs(RECONCILE_POLL_TIMEOUT_SECS);
    let receipt_url = format!("{seller_url}/api/receipts/{order_a_id}");
    let mut paid = false;
    while Instant::now() < poll_deadline {
        if let Ok(mut resp) = http.get(&receipt_url).send().await
            && resp.status().is_success()
            && let Ok(bytes) = read_bounded_body(&mut resp).await
            && let Ok(rec) = serde_json::from_slice::<Value>(&bytes)
        {
            let status_str = rec.get("status").and_then(Value::as_str).map(str::to_owned);
            report.final_receipt_status = status_str.clone();
            if status_str.as_deref() == Some("paid") {
                report.recovery_ms = Some(drop_received_at.elapsed().as_millis());
                report.settled_tx_hash = rec
                    .get("settled_tx_hash")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                report.settled_ledger = rec.get("settled_ledger").and_then(Value::as_i64);
                paid = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    let Some(expected_digest) = digest_before else {
        report.negative_control = order_b_report;
        report.error = Some("missing digest_before".to_string());
        return report;
    };

    let mut errors = Vec::new();
    if !paid {
        errors.push(format!(
            "Order A did not reach paid within {RECONCILE_POLL_TIMEOUT_SECS}s (last status: {:?})",
            report.final_receipt_status
        ));
    } else {
        // Claim #1
        match execute_recovery_claim(http, seller_url, buyer_key, &order_a_id).await {
            Ok((status1, body1)) => {
                report.claim1_http_status = Some(status1);
                report.claim1_digest_verified =
                    body1.get("digest_verified").and_then(Value::as_bool) == Some(true);
                report.claim1_compute_count = body1.get("compute_count").and_then(Value::as_i64);
                report.claim1_recovery_count = body1.get("recovery_count").and_then(Value::as_i64);
                let claim1_tx = body1
                    .get("settled_tx_hash")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(payload_val) = body1.get("payload")
                    && let Ok(payload_bytes) = serde_json::to_vec(payload_val)
                {
                    report.claim1_sha256_matches_before =
                        compute_sha256_hex(&payload_bytes) == expected_digest;
                }
                if status1 != 200
                    || !report.claim1_digest_verified
                    || !report.claim1_sha256_matches_before
                    || report.claim1_compute_count != Some(1)
                    || report.claim1_recovery_count != Some(1)
                {
                    errors.push(format!(
                        "claim #1 assertion failed (status={status1}, digest_verified={}, sha256_match={}, compute={:?}, recovery={:?})",
                        report.claim1_digest_verified,
                        report.claim1_sha256_matches_before,
                        report.claim1_compute_count,
                        report.claim1_recovery_count
                    ));
                }

                // Claim #2 (re-claim idempotency check)
                match execute_recovery_claim(http, seller_url, buyer_key, &order_a_id).await {
                    Ok((status2, body2)) => {
                        report.claim2_http_status = Some(status2);
                        report.claim2_digest_verified =
                            body2.get("digest_verified").and_then(Value::as_bool) == Some(true);
                        report.claim2_compute_count =
                            body2.get("compute_count").and_then(Value::as_i64);
                        report.claim2_recovery_count =
                            body2.get("recovery_count").and_then(Value::as_i64);
                        let claim2_tx = body2
                            .get("settled_tx_hash")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        report.claim2_same_tx_hash = claim1_tx.is_some()
                            && claim1_tx == claim2_tx
                            && claim1_tx == report.settled_tx_hash;
                        if let Some(payload_val) = body2.get("payload")
                            && let Ok(payload_bytes) = serde_json::to_vec(payload_val)
                        {
                            report.claim2_sha256_matches_before =
                                compute_sha256_hex(&payload_bytes) == expected_digest;
                        }
                        if status2 != 200
                            || !report.claim2_digest_verified
                            || !report.claim2_sha256_matches_before
                            || report.claim2_compute_count != Some(1)
                            || report.claim2_recovery_count != Some(2)
                            || !report.claim2_same_tx_hash
                        {
                            errors.push(format!(
                                "claim #2 assertion failed (status={status2}, digest_verified={}, sha256_match={}, compute={:?}, recovery={:?}, same_tx={})",
                                report.claim2_digest_verified,
                                report.claim2_sha256_matches_before,
                                report.claim2_compute_count,
                                report.claim2_recovery_count,
                                report.claim2_same_tx_hash
                            ));
                        }
                    }
                    Err(err) => errors.push(format!("claim #2 error: {err}")),
                }
            }
            Err(err) => errors.push(format!("claim #1 error: {err}")),
        }
    }

    // Verify Negative Control Order B remains strictly locked (HTTP 409 Conflict, no plaintext).
    if let Some(ref mut neg) = order_b_report {
        match execute_recovery_claim(http, seller_url, buyer_key, &neg.payment_id).await {
            Ok((claim_b_status, claim_b_body)) => {
                neg.claim_http_status = Some(claim_b_status);
                neg.claim_has_plaintext_payload = has_plaintext_payload(&claim_b_body);
                let claim_b_status_field = claim_b_body.get("status").and_then(Value::as_str);
                neg.strictly_locked = neg.initial_http_status == Some(202)
                    && neg.initial_status_field.as_deref() == Some("unknown_do_not_repay")
                    && !neg.initial_has_plaintext_payload
                    && claim_b_status == 409
                    && claim_b_status_field != Some("paid")
                    && !neg.claim_has_plaintext_payload;
                if !neg.strictly_locked {
                    let msg = format!(
                        "Negative Control Order B lock assertion failed (init={:?}, claim={claim_b_status}, has_plain={})",
                        neg.initial_http_status, neg.claim_has_plaintext_payload
                    );
                    neg.error = Some(msg.clone());
                    errors.push(msg);
                }
            }
            Err(err) => {
                neg.error = Some(err.clone());
                errors.push(format!("Order B claim check error: {err}"));
            }
        }
    }

    report.negative_control = order_b_report;
    report.passed = errors.is_empty();
    if !errors.is_empty() {
        report.error = Some(errors.join("; "));
    }
    report
}

fn response_header(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

struct PaidPostResponse {
    status: u16,
    payment_id_header: Option<String>,
    digest_header: Option<String>,
    replay_header: Option<String>,
    execution_mode_header: Option<String>,
    idempotency_mode_header: Option<String>,
    body_value: Value,
    body_bytes: Vec<u8>,
}

async fn send_signed_post(
    http: &Client,
    seller_url: &str,
    payment_id: &str,
    signature_b64: &str,
    body_bytes: &[u8],
    drop_flag: Option<&str>,
) -> Result<PaidPostResponse, String> {
    let url = format!("{seller_url}{POST_ENDPOINT}");
    let mut req = http
        .post(&url)
        .header("content-type", POST_BODY_CONTENT_TYPE)
        .header(PAYMENT_ID_HEADER, payment_id)
        .header(IDEMPOTENCY_KEY_HEADER, payment_id)
        .header(PAYMENT_SIGNATURE_HEADER, signature_b64);
    if let Some(flag) = drop_flag {
        req = req.header(DROP_SETTLE_REPLY_HEADER, flag);
    }
    let mut resp = req
        .body(body_bytes.to_vec())
        .send()
        .await
        .map_err(|err| format!("paid POST {POST_ENDPOINT} failed: {err}"))?;
    let status = resp.status().as_u16();
    let payment_id_header = response_header(&resp, ENCORE_PAYMENT_ID_HEADER);
    let digest_header = response_header(&resp, ENCORE_DIGEST_HEADER);
    let replay_header = response_header(&resp, ENCORE_REPLAY_HEADER);
    let execution_mode_header = response_header(&resp, ENCORE_EXECUTION_MODE_HEADER);
    let idempotency_mode_header = response_header(&resp, ENCORE_IDEMPOTENCY_MODE_HEADER);
    let bytes = read_bounded_body(&mut resp)
        .await
        .map_err(|err| format!("failed reading POST response body: {err}"))?;
    let body_value = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    Ok(PaidPostResponse {
        status,
        payment_id_header,
        digest_header,
        replay_header,
        execution_mode_header,
        idempotency_mode_header,
        body_value,
        body_bytes: bytes,
    })
}

async fn probe_post_endpoint(
    http: &Client,
    seller_url: &str,
) -> Result<(PaymentRequiredBody, u16, u16), String> {
    let url = format!("{seller_url}{POST_ENDPOINT}");
    let get_resp = http
        .get(&url)
        .send()
        .await
        .map_err(|err| format!("GET {POST_ENDPOINT} probe failed: {err}"))?;
    let get_status = get_resp.status().as_u16();
    let probe_id = format!("reg-post-probe-{}", Uuid::new_v4());
    let mut resp = http
        .post(&url)
        .header("content-type", POST_BODY_CONTENT_TYPE)
        .header(IDEMPOTENCY_KEY_HEADER, &probe_id)
        .body(r#"{"probe":true}"#)
        .send()
        .await
        .map_err(|err| format!("POST {POST_ENDPOINT} (402 probe) failed: {err}"))?;
    let status = resp.status().as_u16();
    if status != 402 {
        return Err(format!(
            "POST {POST_ENDPOINT} probe expected 402 payment_required, got {status}"
        ));
    }
    let bytes = read_bounded_body(&mut resp)
        .await
        .map_err(|err| format!("failed reading 402 probe body: {err}"))?;
    let pr: PaymentRequiredBody = serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed parsing 402 JSON from POST {POST_ENDPOINT}: {err}"))?;
    Ok((pr, get_status, status))
}

async fn build_post_signature(
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    requirements: &PaymentRequirements,
    resource: &ResourceInfo,
) -> Result<(String, SignedOrderMeta), String> {
    let latest = rpc
        .get_latest_ledger()
        .await
        .map_err(|err| format!("getLatestLedger failed: {err}"))?;
    let expiration_ledger =
        compute_expiration_ledger(latest.sequence, requirements.max_timeout_seconds);
    let (payload, meta) = build_signed_x402_order(
        rpc,
        buyer_key,
        requirements,
        resource,
        random_positive_nonce(),
        expiration_ledger,
    )
    .await?;
    let bytes = serde_json::to_vec(&payload)
        .map_err(|err| format!("failed serializing payment payload: {err}"))?;
    Ok((BASE64_STANDARD.encode(bytes), meta))
}

async fn get_receipt_json(
    http: &Client,
    seller_url: &str,
    payment_id: &str,
) -> Result<(u16, Value), String> {
    let mut resp = http
        .get(format!("{seller_url}/api/receipts/{payment_id}"))
        .send()
        .await
        .map_err(|err| format!("GET receipt failed: {err}"))?;
    let status = resp.status().as_u16();
    let bytes = read_bounded_body(&mut resp).await.unwrap_or_default();
    let value = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

async fn wait_for_receipt_status(
    http: &Client,
    seller_url: &str,
    payment_id: &str,
    accepted: &[&str],
    timeout_secs: u64,
) -> Result<(String, Value), String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let (status_code, rec) = get_receipt_json(http, seller_url, payment_id).await?;
        if status_code == 200
            && let Some(status) = rec.get("status").and_then(Value::as_str)
        {
            if accepted.contains(&status) {
                return Ok((status.to_string(), rec));
            }
            if status == "failed" || status.starts_with("paid_upstream_failed") {
                return Err(format!("receipt entered terminal status '{status}'"));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "receipt {payment_id} did not reach {:?} within {timeout_secs}s (last status: {:?})",
                accepted,
                rec.get("status").and_then(Value::as_str)
            ));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn post_case(case: &str, payment_id: &str) -> PostCaseReport {
    PostCaseReport {
        case: case.to_string(),
        payment_id: payment_id.to_string(),
        passed: false,
        http_statuses: Vec::new(),
        details: Value::Null,
        error: None,
    }
}

fn finish_post_case(
    mut report: PostCaseReport,
    errors: Vec<String>,
    details: Value,
) -> PostCaseReport {
    report.passed = errors.is_empty();
    if !errors.is_empty() {
        report.error = Some(errors.join("; "));
    }
    report.details = details;
    report
}

fn env_flag(key: &str) -> bool {
    std::env::var(key)
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(false)
}

fn status_history_sequence(rec: &Value) -> Result<Vec<String>, String> {
    let entries = rec
        .get("status_history")
        .and_then(Value::as_array)
        .ok_or_else(|| "receipt missing status_history array".to_string())?;
    let mut sequence = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        let status = entry
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| !status.is_empty())
            .ok_or_else(|| format!("receipt status_history[{idx}] missing non-empty status"))?;
        if entry
            .get("at")
            .and_then(Value::as_str)
            .filter(|at| !at.is_empty())
            .is_none()
        {
            return Err(format!(
                "receipt status_history[{idx}] missing non-empty at timestamp"
            ));
        }
        sequence.push(status.to_string());
    }
    Ok(sequence)
}

fn validate_settlement_contract(order_label: &str, contract_id: &str) -> Result<(), String> {
    if contract_id != STELLAR_TESTNET_USDC_SAC {
        return Err(format!(
            "{order_label}: receipt asset_contract '{contract_id}' does not match official Testnet USDC SAC '{STELLAR_TESTNET_USDC_SAC}'"
        ));
    }
    Ok(())
}

fn settlement_expectation(
    order_label: &str,
    receipt: &Value,
    meta: &SignedOrderMeta,
) -> Result<Value, String> {
    let contract_id = receipt
        .get("asset_contract")
        .and_then(Value::as_str)
        .ok_or("receipt missing asset_contract")?;
    validate_settlement_contract(order_label, contract_id)?;
    let payer = receipt
        .get("payer")
        .and_then(Value::as_str)
        .ok_or("receipt missing payer")?;
    let recipient = receipt
        .get("recipient")
        .and_then(Value::as_str)
        .ok_or("receipt missing recipient")?;
    let amount = receipt
        .get("amount_stroops")
        .and_then(Value::as_i64)
        .ok_or("receipt missing amount_stroops")?;
    let start_ledger = receipt
        .get("start_ledger")
        .and_then(Value::as_u64)
        .ok_or("receipt missing start_ledger")?;
    if payer != meta.payer || recipient != meta.recipient || i128::from(amount) != meta.amount {
        return Err("signed order meta does not match receipt payer/recipient/amount".to_string());
    }
    if receipt.get("auth_nonce").and_then(Value::as_i64) != Some(meta.auth_nonce) {
        return Err("signed order meta auth_nonce does not match receipt auth_nonce".to_string());
    }
    if receipt
        .get("signature_expiration_ledger")
        .and_then(Value::as_u64)
        != Some(u64::from(meta.signature_expiration_ledger))
    {
        return Err(
            "signed order meta signature_expiration_ledger does not match receipt".to_string(),
        );
    }
    Ok(json!({
        "order_label": order_label,
        "contract_id": contract_id,
        "payer": payer,
        "recipient": recipient,
        "amount": amount,
        "nonce": meta.auth_nonce,
        "signature_expiration_ledger": meta.signature_expiration_ledger,
        "auth_entry_fingerprint": meta.auth_entry_fingerprint,
        "auth_intent_fingerprint": meta.auth_intent_fingerprint,
        "start_ledger": start_ledger,
    }))
}

async fn observe_settlement_on_chain(
    rpc: &StellarRpcClient,
    tx_hash: &str,
    expectation_json: &Value,
) -> Result<Value, String> {
    let expectation: PendingAuthExpectation = serde_json::from_value(expectation_json.clone())
        .map_err(|err| format!("invalid settlement expectation: {err}"))?;
    let tx = rpc
        .get_transaction(tx_hash)
        .await
        .map_err(|err| format!("getTransaction {tx_hash} failed: {err}"))?;
    if tx.status != "SUCCESS" {
        return Err(format!(
            "on-chain tx {tx_hash} status is '{}' (expected SUCCESS)",
            tx.status
        ));
    }
    let ledger = tx
        .ledger
        .ok_or_else(|| "getTransaction response missing on-chain ledger".to_string())?;
    let env_b64 = tx
        .envelope_xdr
        .as_deref()
        .ok_or_else(|| "getTransaction response missing envelopeXdr".to_string())?;
    let envelope = decode_transaction_envelope(env_b64)
        .map_err(|err| format!("envelope decode failed: {err}"))?;
    let observed = extract_exact_transfer(&envelope)
        .map_err(|err| format!("x402 exact transfer extraction failed: {err}"))?;
    evaluate_candidate_match(&expectation, &observed)
        .map_err(|reason| format!("on-chain transfer does not match expectation: {reason}"))?;
    if !observed.is_fee_bump {
        return Err("settled tx is not a fee-bump envelope".to_string());
    }
    if observed.auth_intent_fingerprint != expectation.auth_intent_fingerprint {
        return Err("on-chain auth_intent_fingerprint does not match expectation".to_string());
    }
    Ok(json!({
        "tx_hash": tx_hash,
        "status": tx.status,
        "ledger": ledger,
        "is_fee_bump": observed.is_fee_bump,
        "contract_id": observed.contract_id,
        "from": observed.from,
        "to": observed.to,
        "amount": observed.amount.to_string(),
        "auth_nonce": observed.nonce,
        "signature_expiration_ledger": observed.signature_expiration_ledger,
        "auth_entry_fingerprint": observed.auth_entry_fingerprint,
        "auth_intent_fingerprint": observed.auth_intent_fingerprint,
    }))
}

async fn poll_receipt_status_observed(
    http: &Client,
    seller_url: &str,
    payment_id: &str,
    accepted: &[&str],
    timeout_secs: u64,
    poll_interval: Duration,
) -> Result<(String, Value, Vec<Value>), String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut observed: Vec<Value> = Vec::new();
    let mut last_status: Option<String> = None;
    loop {
        let (code, rec) = get_receipt_json(http, seller_url, payment_id).await?;
        if code == 200
            && let Some(status) = rec.get("status").and_then(Value::as_str)
        {
            if last_status.as_deref() != Some(status) {
                observed.push(json!({
                    "status": status,
                    "observed_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                }));
                last_status = Some(status.to_string());
            }
            if accepted.contains(&status) {
                return Ok((status.to_string(), rec, observed));
            }
            if status == "failed" || status.starts_with("paid_upstream_failed") {
                return Err(format!(
                    "receipt entered terminal failure status '{status}' while waiting for {accepted:?}"
                ));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {timeout_secs}s waiting for receipt status {accepted:?} (last observed {last_status:?})"
            ));
        }
        tokio::time::sleep(poll_interval).await;
    }
}

#[derive(Debug, Serialize)]
struct PostJobsEvidenceFile<'a> {
    schema_version: u32,
    network: &'a str,
    rpc_url: &'a str,
    seller_host: &'a str,
    endpoint: &'a str,
    started_at: &'a str,
    finished_at: &'a str,
    buyer_address: &'a str,
    total_cases: usize,
    passed_cases: usize,
    all_passed: bool,
    cases: &'a [PostCaseReport],
}

fn validate_evidence_output_path(base: &Path, path: &str) -> Result<PathBuf, String> {
    if path.is_empty() || path.trim() != path {
        return Err(format!(
            "evidence output path '{path}' must be non-empty without surrounding whitespace"
        ));
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(format!(
            "evidence output path '{path}' must be relative to the current working directory"
        ));
    }
    let mut relative = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => relative.push(part),
            _ => {
                return Err(format!(
                    "evidence output path '{path}' must not contain '..' or root components"
                ));
            }
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(format!("evidence output path '{path}' is empty"));
    }
    if relative.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return Err(format!("evidence output path '{path}' must end in .json"));
    }
    let mut current = base.to_path_buf();
    let total = relative.components().count();
    let mut missing_ancestor = false;
    for (idx, component) in relative.components().enumerate() {
        current.push(component);
        let is_last = idx + 1 == total;
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if missing_ancestor {
                    return Err(format!(
                        "evidence output path '{path}' has existing component '{}' below a missing parent",
                        current.display()
                    ));
                }
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "evidence output path '{path}' must not traverse or target a symlink ('{}')",
                        current.display()
                    ));
                }
                if is_last && !meta.is_file() {
                    return Err(format!(
                        "evidence output path '{path}' already exists and is not a regular file"
                    ));
                }
                if !is_last && !meta.is_dir() {
                    return Err(format!(
                        "evidence output path '{path}' traverses non-directory '{}'",
                        current.display()
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing_ancestor = true;
            }
            Err(err) => {
                return Err(format!(
                    "evidence output path '{path}' cannot be inspected: {err}"
                ));
            }
        }
    }
    Ok(relative)
}

fn validate_evidence_output_path_in_cwd(path: &str) -> Result<PathBuf, String> {
    validate_evidence_output_path(Path::new("."), path)
}

fn write_json_file(path: &str, value: &impl Serialize, what: &str) -> Result<(), String> {
    let relative = validate_evidence_output_path_in_cwd(path)?;
    if let Some(parent) = relative.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed creating directory '{}' for {what}: {err}",
                parent.display()
            )
        })?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| format!("failed serializing {what}: {err}"))?;
    fs::write(&relative, text)
        .map_err(|err| format!("failed writing {what} to '{}': {err}", relative.display()))
}

#[allow(clippy::too_many_arguments)]
fn write_post_jobs_evidence(
    path: &str,
    post: &PostEvidenceReport,
    started_at: &str,
    finished_at: &str,
    buyer_address: &str,
    seller_host: &str,
    rpc_url: &str,
) -> Result<(), String> {
    let file = PostJobsEvidenceFile {
        schema_version: 1,
        network: STELLAR_TESTNET_NETWORK,
        rpc_url,
        seller_host,
        endpoint: &post.endpoint,
        started_at,
        finished_at,
        buyer_address,
        total_cases: post.total_cases,
        passed_cases: post.passed_cases,
        all_passed: post.all_passed,
        cases: &post.cases,
    };
    write_json_file(path, &file, "POST evidence")
}

struct PaidPostArtifacts {
    payment_id: String,
    signature_b64: String,
    payload_sha256: String,
    request_fingerprint: String,
    settled_tx_hash: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn post_case_paid_replay(
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
    requirements: &PaymentRequirements,
    resource: &ResourceInfo,
    sequence: u64,
    payment_id: String,
) -> (PostCaseReport, Option<PaidPostArtifacts>) {
    let body_bytes = serde_json::to_vec(&json!({
        "task": "encore402-live-post-evidence",
        "sequence": sequence,
        "items": ["alpha", "beta", "gamma", "delta"]
    }))
    .unwrap_or_default();
    let mut report = post_case("post_paid_200_deterministic_replay_identical", &payment_id);
    let mut errors: Vec<String> = Vec::new();
    let mut details = json!({});
    let mut artifacts = None;

    if let Err(err) = ensure_funded(buyer_key, wallet_state).await {
        errors.push(err);
        return (finish_post_case(report, errors, details), None);
    }
    let (sig, meta) = match build_post_signature(rpc, buyer_key, requirements, resource).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return (finish_post_case(report, errors, details), None);
        }
    };
    details["auth_entry_fingerprint"] = json!(meta.auth_entry_fingerprint);
    details["auth_nonce"] = json!(meta.auth_nonce);

    let first = match send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, None).await
    {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return (finish_post_case(report, errors, details), None);
        }
    };
    report.http_statuses.push(first.status);
    details["first_status"] = json!(first.status);
    if first.payment_id_header.as_deref() != Some(payment_id.as_str()) {
        errors.push(format!(
            "response {ENCORE_PAYMENT_ID_HEADER} header {:?} != {payment_id}",
            first.payment_id_header
        ));
    }
    details["execution_mode_header"] = json!(first.execution_mode_header);
    details["idempotency_mode_header"] = json!(first.idempotency_mode_header);
    if first.status != 200 {
        errors.push(format!(
            "expected 200 for paid POST, got {} body={}",
            first.status, first.body_value
        ));
        return (finish_post_case(report, errors, details), None);
    }
    let header_digest = first.digest_header.clone().unwrap_or_default();
    let body_sha = compute_sha256_hex(&first.body_bytes);
    if !is_valid_sha256_hex(&header_digest) {
        errors.push(format!(
            "missing or invalid {ENCORE_DIGEST_HEADER} header on 200"
        ));
    } else if header_digest != body_sha {
        errors.push(format!(
            "{ENCORE_DIGEST_HEADER} {header_digest} != sha256(body) {body_sha}"
        ));
    }
    details["payload_sha256"] = json!(header_digest);
    details["job_id"] = first
        .body_value
        .get("job_id")
        .cloned()
        .unwrap_or(Value::Null);
    details["compute_units"] = first
        .body_value
        .get("compute_units")
        .cloned()
        .unwrap_or(Value::Null);

    let fingerprint = first
        .body_value
        .get("request_fingerprint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if fingerprint.is_empty() {
        errors.push("job result missing request_fingerprint".to_string());
    } else {
        match compute_job_result_bytes(&payment_id, &fingerprint, &body_bytes) {
            Ok(expected) if expected == first.body_bytes => {}
            Ok(_) => errors.push(
                "job result bytes differ from deterministic compute_job_result_bytes".to_string(),
            ),
            Err(err) => errors.push(err),
        }
    }
    let scalars_ok = first.body_value.get("payment_id").and_then(Value::as_str)
        == Some(payment_id.as_str())
        && first.body_value.get("status").and_then(Value::as_str) == Some("completed")
        && first
            .body_value
            .get("execution_mode")
            .and_then(Value::as_str)
            == Some("settle_before_compute")
        && first
            .body_value
            .get("compute_count")
            .and_then(Value::as_u64)
            == Some(1);
    if !scalars_ok {
        errors.push("job result scalar fields mismatch".to_string());
    }

    let replay =
        match send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, None).await {
            Ok(v) => v,
            Err(err) => {
                errors.push(err);
                return (finish_post_case(report, errors, details), None);
            }
        };
    report.http_statuses.push(replay.status);
    details["replay_status"] = json!(replay.status);
    details["replay_header"] = json!(replay.replay_header);
    if replay.status != 200 {
        errors.push(format!("replay expected 200, got {}", replay.status));
    }
    if replay.replay_header.as_deref() != Some("true") {
        errors.push(format!(
            "replay missing {ENCORE_REPLAY_HEADER}: true header"
        ));
    }
    if replay.body_bytes != first.body_bytes {
        errors.push("replay body not byte-identical to first response".to_string());
    }

    match get_receipt_json(http, seller_url, &payment_id).await {
        Err(err) => errors.push(err),
        Ok((code, rec)) => {
            details["receipt"] = rec.clone();
            if code != 200 {
                errors.push(format!("receipt lookup returned {code}"));
            }
            if rec.get("status").and_then(Value::as_str) != Some("paid") {
                errors.push(format!(
                    "receipt status {:?} != paid",
                    rec.get("status").and_then(Value::as_str)
                ));
            }
            if rec.get("compute_count").and_then(Value::as_u64) != Some(1) {
                errors.push("receipt compute_count != 1 after replay".to_string());
            }
            if rec.get("recovery_count").and_then(Value::as_u64) != Some(0) {
                errors.push("receipt recovery_count != 0 after replay".to_string());
            }
            if rec.get("payload_sha256").and_then(Value::as_str) != Some(header_digest.as_str()) {
                errors.push("receipt payload_sha256 != served digest".to_string());
            }
            let tx = rec
                .get("settled_tx_hash")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match &tx {
                Some(t) if is_valid_sha256_hex(t) => {}
                _ => errors.push("receipt missing valid settled_tx_hash".to_string()),
            }
            match status_history_sequence(&rec) {
                Ok(paid_history) => {
                    details["status_transition_sequence"] = json!(paid_history);
                    if paid_history.as_slice()
                        != ["pending_settle", "paid_pending_execution", "paid"]
                    {
                        errors.push(format!(
                            "receipt status_history must record pending_settle -> paid_pending_execution -> paid, got {paid_history:?}"
                        ));
                    }
                }
                Err(err) => {
                    details["status_transition_sequence"] = Value::Null;
                    errors.push(err);
                }
            }
            match settlement_expectation("post_paid_200", &rec, &meta) {
                Ok(expectation) => {
                    details["settlement_expectation"] = expectation.clone();
                    match tx.as_deref() {
                        Some(hash) => {
                            match observe_settlement_on_chain(rpc, hash, &expectation).await {
                                Ok(observed) => {
                                    if observed.get("ledger").and_then(Value::as_u64)
                                        != rec.get("settled_ledger").and_then(Value::as_u64)
                                    {
                                        errors.push(
                                            "on-chain ledger != receipt settled_ledger".to_string(),
                                        );
                                    }
                                    details["on_chain"] = observed;
                                }
                                Err(err) => errors.push(err),
                            }
                        }
                        None => errors
                            .push("receipt missing settled_tx_hash for on-chain check".to_string()),
                    }
                }
                Err(err) => errors.push(err),
            }
            if errors.is_empty() {
                artifacts = Some(PaidPostArtifacts {
                    payment_id: payment_id.clone(),
                    signature_b64: sig,
                    payload_sha256: header_digest.clone(),
                    request_fingerprint: fingerprint,
                    settled_tx_hash: tx.clone(),
                });
            }
            details["settled_tx_hash"] = json!(tx);
            details["settled_ledger"] = rec.get("settled_ledger").cloned().unwrap_or(Value::Null);
        }
    }
    (finish_post_case(report, errors, details), artifacts)
}

async fn post_case_mismatch_422(
    http: &Client,
    seller_url: &str,
    artifacts: &PaidPostArtifacts,
) -> PostCaseReport {
    let payment_id = artifacts.payment_id.clone();
    let mut report = post_case("post_body_mismatch_422_zero_recompute", &payment_id);
    let mut errors: Vec<String> = Vec::new();
    let mut details = json!({});

    let tampered_body = serde_json::to_vec(&json!({
        "task": "encore402-live-post-evidence",
        "sequence": 999,
        "items": ["alpha", "beta", "TAMPERED"]
    }))
    .unwrap_or_default();
    let resp = match send_signed_post(
        http,
        seller_url,
        &payment_id,
        &artifacts.signature_b64,
        &tampered_body,
        None,
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    report.http_statuses.push(resp.status);
    details["status"] = json!(resp.status);
    details["error_field"] = resp.body_value.get("error").cloned().unwrap_or(Value::Null);
    if resp.status != 422 {
        errors.push(format!(
            "expected 422 idempotency_key_reuse, got {}",
            resp.status
        ));
    }
    if resp.body_value.get("error").and_then(Value::as_str) != Some("idempotency_key_reuse") {
        errors.push("error field != idempotency_key_reuse".to_string());
    }
    if resp
        .body_value
        .get("body_mismatch")
        .and_then(Value::as_bool)
        != Some(true)
    {
        errors.push("body_mismatch != true".to_string());
    }
    if resp.body_value.get("do_not_repay").and_then(Value::as_bool) != Some(true) {
        errors.push("do_not_repay != true".to_string());
    }
    if resp
        .body_value
        .get("stored_request_fingerprint")
        .and_then(Value::as_str)
        != Some(artifacts.request_fingerprint.as_str())
    {
        errors.push("stored_request_fingerprint != Order A fingerprint".to_string());
    }
    let new_fp = resp
        .body_value
        .get("request_fingerprint")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !is_valid_sha256_hex(new_fp) || new_fp == artifacts.request_fingerprint {
        errors.push("new request_fingerprint invalid or equal to stored".to_string());
    }
    if has_plaintext_payload(&resp.body_value) {
        errors.push("422 response leaked plaintext payload".to_string());
    }
    details["new_request_fingerprint"] = json!(new_fp);
    details["stored_request_fingerprint"] = json!(artifacts.request_fingerprint);

    match get_receipt_json(http, seller_url, &payment_id).await {
        Err(err) => errors.push(err),
        Ok((code, rec)) => {
            details["receipt"] = rec.clone();
            if code != 200 {
                errors.push(format!("receipt lookup returned {code}"));
            }
            if rec.get("compute_count").and_then(Value::as_u64) != Some(1) {
                errors.push("receipt compute_count != 1 (must not recompute)".to_string());
            }
            if rec.get("recovery_count").and_then(Value::as_u64) != Some(0) {
                errors.push("receipt recovery_count != 0 after 422".to_string());
            }
            if rec.get("settled_tx_hash").and_then(Value::as_str)
                != artifacts.settled_tx_hash.as_deref()
            {
                errors.push("settled_tx_hash changed after 422".to_string());
            }
            if rec.get("payload_sha256").and_then(Value::as_str)
                != Some(artifacts.payload_sha256.as_str())
            {
                errors.push("payload_sha256 changed after 422".to_string());
            }
        }
    }
    finish_post_case(report, errors, details)
}

#[allow(clippy::too_many_arguments)]
async fn post_case_recovery(
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
    requirements: &PaymentRequirements,
    resource: &ResourceInfo,
    sequence: u64,
    payment_id: String,
) -> PostCaseReport {
    let mut report = post_case("post_order_a_b_recover_then_locked", &payment_id);
    let mut errors: Vec<String> = Vec::new();
    let mut details = json!({});

    let body_bytes = serde_json::to_vec(&json!({
        "task": "encore402-live-post-evidence",
        "sequence": sequence,
        "items": ["one", "two", "three", "four", "five"]
    }))
    .unwrap_or_default();
    if let Err(err) = ensure_funded(buyer_key, wallet_state).await {
        errors.push(err);
        return finish_post_case(report, errors, details);
    }
    let (sig, meta) = match build_post_signature(rpc, buyer_key, requirements, resource).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    details["auth_entry_fingerprint"] = json!(meta.auth_entry_fingerprint);
    details["auth_intent_fingerprint"] = json!(meta.auth_intent_fingerprint);
    details["auth_nonce"] = json!(meta.auth_nonce);

    let dropped =
        match send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, Some("1")).await {
            Ok(v) => v,
            Err(err) => {
                errors.push(err);
                return finish_post_case(report, errors, details);
            }
        };
    report.http_statuses.push(dropped.status);
    details["drop_status"] = json!(dropped.status);
    details["drop_status_field"] = dropped
        .body_value
        .get("status")
        .cloned()
        .unwrap_or(Value::Null);
    if dropped.status != 202 {
        errors.push(format!(
            "expected 202 unknown_do_not_repay, got {}",
            dropped.status
        ));
    }
    if dropped.body_value.get("status").and_then(Value::as_str) != Some("unknown_do_not_repay") {
        errors.push("status field != unknown_do_not_repay".to_string());
    }
    if has_plaintext_payload(&dropped.body_value) {
        errors.push("202 response leaked plaintext payload".to_string());
    }
    // Settle-before-compute: the payload digest is not known at 202 time. Derive the
    // deterministic expected result locally from the signed request.
    let request_fingerprint = compute_request_fingerprint_v2(
        "POST",
        POST_ENDPOINT,
        None,
        Some(POST_BODY_CONTENT_TYPE),
        &body_bytes,
    );
    let expected_payload_bytes =
        match compute_job_result_bytes(&payment_id, &request_fingerprint, &body_bytes) {
            Ok(v) => v,
            Err(err) => {
                errors.push(err);
                return finish_post_case(report, errors, details);
            }
        };
    let digest_before = compute_sha256_hex(&expected_payload_bytes);
    details["request_fingerprint"] = json!(request_fingerprint);
    details["expected_payload_sha256"] = json!(digest_before);
    if let Some(body_digest) = dropped
        .body_value
        .get("payload_sha256")
        .and_then(Value::as_str)
        && !body_digest.is_empty()
        && body_digest != digest_before
    {
        errors.push("202 payload_sha256 does not match expected digest".to_string());
    }

    let (_status, recovered, observed_polls) = match poll_receipt_status_observed(
        http,
        seller_url,
        &payment_id,
        &["paid"],
        45,
        Duration::from_millis(RECOVERY_STATUS_POLL_INTERVAL_MS),
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    details["observed_status_polls"] = json!(observed_polls);
    let receipt_tx = recovered
        .get("settled_tx_hash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    details["settled_tx_hash"] = json!(receipt_tx);
    details["settled_ledger"] = recovered
        .get("settled_ledger")
        .cloned()
        .unwrap_or(Value::Null);
    if recovered.get("compute_count").and_then(Value::as_u64) != Some(1) {
        errors.push("receipt compute_count != 1 after recovery".to_string());
    }
    if recovered.get("recovery_count").and_then(Value::as_u64) != Some(0) {
        errors.push("recovery_count != 0 before claim".to_string());
    }
    match status_history_sequence(&recovered) {
        Ok(recovered_history) => {
            details["status_transition_sequence"] = json!(recovered_history);
            let expected_history = [
                "pending_settle",
                "unknown_do_not_repay",
                "paid_pending_execution",
                "paid",
            ];
            if recovered_history.as_slice() != expected_history {
                errors.push(format!(
                    "receipt status_history must record pending_settle -> unknown_do_not_repay -> paid_pending_execution -> paid, got {recovered_history:?}"
                ));
            }
        }
        Err(err) => {
            details["status_transition_sequence"] = Value::Null;
            errors.push(err);
        }
    }
    details["payload_sha256"] = json!(digest_before);
    match settlement_expectation("post_jobs_recovery", &recovered, &meta) {
        Ok(expectation) => {
            details["settlement_expectation"] = expectation.clone();
            match receipt_tx.as_deref() {
                Some(hash) => match observe_settlement_on_chain(rpc, hash, &expectation).await {
                    Ok(observed) => {
                        if observed.get("ledger").and_then(Value::as_u64)
                            != recovered.get("settled_ledger").and_then(Value::as_u64)
                        {
                            errors.push("on-chain ledger != receipt settled_ledger".to_string());
                        }
                        details["on_chain"] = observed;
                    }
                    Err(err) => errors.push(err),
                },
                None => {
                    errors.push("receipt missing settled_tx_hash for on-chain check".to_string())
                }
            }
        }
        Err(err) => errors.push(err),
    }

    // Claim WITHOUT payment-signature (hash-free recovery). The payload bytes must be
    // byte-identical to the deterministic job result.
    let claim1 = match execute_recovery_claim(http, seller_url, buyer_key, &payment_id).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    let (claim1_status, claim1_body) = claim1;
    report.http_statuses.push(claim1_status);
    details["claim1_status"] = json!(claim1_status);
    if claim1_status != 200 {
        errors.push(format!("claim #1 expected 200, got {claim1_status}"));
    }
    let claim1_payload_bytes = match claim1_body.get("payload") {
        Some(payload_val) => serde_json::to_vec(payload_val).unwrap_or_default(),
        None => {
            errors.push("claim #1 missing payload".to_string());
            Vec::new()
        }
    };
    let claim1_digest_verified = claim1_body.get("digest_verified").and_then(Value::as_bool);
    details["claim1_digest_verified"] = json!(claim1_digest_verified);
    details["claim1_recovery_count"] = claim1_body
        .get("recovery_count")
        .cloned()
        .unwrap_or(Value::Null);
    if claim1_digest_verified != Some(true) {
        errors.push("claim #1 digest_verified != true".to_string());
    }
    if compute_sha256_hex(&claim1_payload_bytes) != digest_before {
        errors.push("claim #1 payload sha256 != expected digest".to_string());
    }
    let claim1_fp = claim1_body
        .get("payload")
        .and_then(|p| p.get("request_fingerprint"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if claim1_fp != request_fingerprint {
        errors.push("claim #1 payload request_fingerprint mismatch".to_string());
    }
    if claim1_payload_bytes != expected_payload_bytes {
        errors.push(
            "claim #1 payload differs from deterministic compute_job_result_bytes".to_string(),
        );
    }
    if claim1_body.get("compute_count").and_then(Value::as_u64) != Some(1) {
        errors.push("claim #1 compute_count != 1 (must not recompute)".to_string());
    }
    if claim1_body.get("recovery_count").and_then(Value::as_u64) != Some(1) {
        errors.push("claim #1 recovery_count != 1".to_string());
    }
    if claim1_body.get("settled_tx_hash").and_then(Value::as_str) != receipt_tx.as_deref() {
        errors.push("claim #1 settled_tx_hash != receipt settled_tx_hash".to_string());
    }

    let claim2 = match execute_recovery_claim(http, seller_url, buyer_key, &payment_id).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    let (claim2_status, claim2_body) = claim2;
    report.http_statuses.push(claim2_status);
    details["claim2_status"] = json!(claim2_status);
    details["claim2_recovery_count"] = claim2_body
        .get("recovery_count")
        .cloned()
        .unwrap_or(Value::Null);
    let claim2_payload_bytes = match claim2_body.get("payload") {
        Some(payload_val) => serde_json::to_vec(payload_val).unwrap_or_default(),
        None => {
            errors.push("claim #2 missing payload".to_string());
            Vec::new()
        }
    };
    if claim2_status != 200
        || claim2_body.get("digest_verified").and_then(Value::as_bool) != Some(true)
        || claim2_body.get("compute_count").and_then(Value::as_u64) != Some(1)
        || claim2_body.get("recovery_count").and_then(Value::as_u64) != Some(2)
        || claim2_payload_bytes != claim1_payload_bytes
        || claim2_body.get("settled_tx_hash").and_then(Value::as_str) != receipt_tx.as_deref()
    {
        errors.push(format!(
            "claim #2 assertion failed (status={claim2_status}, body fields or payload differ)"
        ));
    }

    // Paid replay after recovery: same envelope + same body, no drop flag.
    let replay =
        match send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, None).await {
            Ok(v) => v,
            Err(err) => {
                errors.push(err);
                return finish_post_case(report, errors, details);
            }
        };
    report.http_statuses.push(replay.status);
    details["replay_status"] = json!(replay.status);
    details["replay_header"] = json!(replay.replay_header);
    if replay.status != 200 || replay.replay_header.as_deref() != Some("true") {
        errors.push(format!(
            "replay after recovery expected 200 + {ENCORE_REPLAY_HEADER}: true, got status {} header {:?}",
            replay.status, replay.replay_header
        ));
    }
    if replay.body_bytes != claim1_payload_bytes {
        errors.push("replay body != recovered payload (not byte-identical)".to_string());
    }

    match get_receipt_json(http, seller_url, &payment_id).await {
        Err(err) => errors.push(err),
        Ok((code, rec)) => {
            details["final_receipt"] = rec.clone();
            if code != 200 {
                errors.push(format!("final receipt lookup returned {code}"));
            }
            if rec.get("compute_count").and_then(Value::as_u64) != Some(1) {
                errors.push("final compute_count != 1 (must never recompute)".to_string());
            }
            if rec.get("recovery_count").and_then(Value::as_u64) != Some(2) {
                errors.push("final recovery_count != 2".to_string());
            }
            if rec.get("payload_sha256").and_then(Value::as_str) != Some(digest_before.as_str()) {
                errors.push("final payload_sha256 != digest_before".to_string());
            }
            if rec.get("settled_tx_hash").and_then(Value::as_str) != receipt_tx.as_deref() {
                errors.push("final settled_tx_hash changed".to_string());
            }
        }
    }

    // Order B: skip-upstream — the facilitator never settles, so the receipt must
    // stay unconfirmed and recovery must stay locked (409, no payload).
    let order_b_id = format!("reg-post-b-{}", Uuid::new_v4());
    let order_b_body = serde_json::to_vec(&json!({
        "task": "encore402-live-post-evidence",
        "sequence": sequence,
        "items": ["order-b-locked"]
    }))
    .unwrap_or_default();
    details["order_b_payment_id"] = json!(order_b_id);
    let (sig_b, _meta_b) = match build_post_signature(rpc, buyer_key, requirements, resource).await
    {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    let post_b = match send_signed_post(
        http,
        seller_url,
        &order_b_id,
        &sig_b,
        &order_b_body,
        Some(ORDER_B_SKIP_UPSTREAM),
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    report.http_statuses.push(post_b.status);
    details["order_b_post_status"] = json!(post_b.status);
    if post_b.status != 202
        || post_b.body_value.get("status").and_then(Value::as_str) != Some("unknown_do_not_repay")
    {
        errors.push(format!(
            "order B POST expected 202 unknown_do_not_repay, got {} body={}",
            post_b.status, post_b.body_value
        ));
    }
    if has_plaintext_payload(&post_b.body_value) {
        errors.push("order B 202 leaked plaintext payload".to_string());
    }
    match get_receipt_json(http, seller_url, &order_b_id).await {
        Err(err) => errors.push(err),
        Ok((code_b, rec_b)) => {
            details["order_b_receipt"] = rec_b.clone();
            if code_b != 200 {
                errors.push(format!("order B receipt lookup returned {code_b}"));
            }
            if rec_b.get("status").and_then(Value::as_str) == Some("paid") {
                errors.push("order B receipt is paid though upstream skipped settle".to_string());
            }
            if rec_b
                .get("settled_tx_hash")
                .and_then(Value::as_str)
                .is_some()
            {
                errors.push(
                    "order B receipt has settled_tx_hash though upstream skipped settle"
                        .to_string(),
                );
            }
        }
    }
    let claim_b = match execute_recovery_claim(http, seller_url, buyer_key, &order_b_id).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };
    let (claim_b_status, claim_b_body) = claim_b;
    report.http_statuses.push(claim_b_status);
    details["order_b_claim_status"] = json!(claim_b_status);
    if claim_b_status != 409 {
        errors.push(format!(
            "order B claim expected 409 locked, got {claim_b_status}"
        ));
    }
    if claim_b_body.get("status").and_then(Value::as_str) == Some("paid") {
        errors.push("order B locked claim body status == paid".to_string());
    }
    if has_plaintext_payload(&claim_b_body) {
        errors.push("order B 409 leaked plaintext payload".to_string());
    }
    finish_post_case(report, errors, details)
}

#[allow(clippy::too_many_arguments)]
async fn post_case_concurrent_duplicate(
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
    requirements: &PaymentRequirements,
    resource: &ResourceInfo,
    sequence: u64,
    payment_id: String,
) -> PostCaseReport {
    let mut report = post_case("post_concurrent_duplicate_single_settlement", &payment_id);
    let mut errors: Vec<String> = Vec::new();
    let mut details = json!({});

    let body_bytes = serde_json::to_vec(&json!({
        "task": "encore402-live-post-evidence",
        "sequence": sequence,
        "items": ["dup-a", "dup-b"]
    }))
    .unwrap_or_default();
    if let Err(err) = ensure_funded(buyer_key, wallet_state).await {
        errors.push(err);
        return finish_post_case(report, errors, details);
    }
    let (sig, _meta) = match build_post_signature(rpc, buyer_key, requirements, resource).await {
        Ok(v) => v,
        Err(err) => {
            errors.push(err);
            return finish_post_case(report, errors, details);
        }
    };

    let (first, second) = tokio::join!(
        send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, None),
        send_signed_post(http, seller_url, &payment_id, &sig, &body_bytes, None)
    );
    let responses = [first, second];
    let mut ok_bodies: Vec<Vec<u8>> = Vec::new();
    for (idx, resp) in responses.iter().enumerate() {
        match resp {
            Ok(v) => {
                report.http_statuses.push(v.status);
                details[format!("r{idx}_status").as_str()] = json!(v.status);
                details[format!("r{idx}_error").as_str()] =
                    v.body_value.get("error").cloned().unwrap_or(Value::Null);
                if v.status == 200 {
                    ok_bodies.push(v.body_bytes.clone());
                } else if v.status == 409 {
                    if v.body_value.get("error").and_then(Value::as_str)
                        != Some("reservation_in_flight")
                    {
                        errors.push(format!(
                            "r{idx} 409 error field {:?} != reservation_in_flight",
                            v.body_value.get("error").and_then(Value::as_str)
                        ));
                    }
                    if has_plaintext_payload(&v.body_value) {
                        errors.push(format!("r{idx} 409 leaked plaintext payload"));
                    }
                } else if v.status == 202 {
                    // Same-fingerprint duplicate while the receipt row already exists:
                    // the seller answers from the receipt (poll it; do not repay).
                    let status_field = v.body_value.get("status").and_then(Value::as_str);
                    if !matches!(
                        status_field,
                        Some("pending_settle") | Some("unknown_do_not_repay")
                    ) {
                        errors.push(format!(
                            "r{idx} 202 status field {status_field:?} unexpected"
                        ));
                    }
                    if has_plaintext_payload(&v.body_value) {
                        errors.push(format!("r{idx} 202 leaked plaintext payload"));
                    }
                } else {
                    errors.push(format!(
                        "r{idx} unexpected status {} body {}",
                        v.status, v.body_value
                    ));
                }
            }
            Err(err) => errors.push(err.clone()),
        }
    }
    if ok_bodies.is_empty() {
        errors.push("neither concurrent POST succeeded (no 200)".to_string());
    } else {
        let reference = ok_bodies[0].clone();
        for (idx, body) in ok_bodies.iter().enumerate().skip(1) {
            if body != &reference {
                errors.push(format!("r{idx} 200 body differs from r0 (double compute?)"));
            }
        }
        let parsed = serde_json::from_slice::<Value>(&reference).unwrap_or(Value::Null);
        let fp = parsed
            .get("request_fingerprint")
            .and_then(Value::as_str)
            .unwrap_or("");
        match compute_job_result_bytes(&payment_id, fp, &body_bytes) {
            Ok(expected) if expected == reference => {}
            Ok(_) => errors
                .push("200 body differs from deterministic compute_job_result_bytes".to_string()),
            Err(err) => errors.push(err),
        }
        details["body_sha256"] = json!(compute_sha256_hex(&reference));
        details["compute_units"] = json!(job_compute_units(body_bytes.len()));
    }

    let (_paid_status, _paid_rec) =
        match wait_for_receipt_status(http, seller_url, &payment_id, &["paid"], 45).await {
            Ok(v) => v,
            Err(err) => {
                errors.push(err);
                return finish_post_case(report, errors, details);
            }
        };

    match get_receipt_json(http, seller_url, &payment_id).await {
        Err(err) => errors.push(err),
        Ok((code, rec)) => {
            details["final_receipt"] = rec.clone();
            if code != 200 {
                errors.push(format!("final receipt lookup returned {code}"));
            }
            if rec.get("status").and_then(Value::as_str) != Some("paid") {
                errors.push(format!(
                    "final status {:?} != paid",
                    rec.get("status").and_then(Value::as_str)
                ));
            }
            if rec.get("compute_count").and_then(Value::as_u64) != Some(1) {
                errors.push("final compute_count != 1 (double settlement?)".to_string());
            }
            let tx = rec
                .get("settled_tx_hash")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match &tx {
                Some(t) if is_valid_sha256_hex(t) => {}
                _ => errors.push("final receipt missing valid settled_tx_hash".to_string()),
            }
            details["settled_tx_hash"] = json!(tx);
        }
    }
    if !ok_bodies.is_empty() {
        let mut wallet = wallet_state.lock().await;
        wallet.successful_spends = wallet.successful_spends.saturating_add(1);
    }
    finish_post_case(report, errors, details)
}

async fn run_post_evidence(
    http: &Client,
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
    seller_url: &str,
) -> PostEvidenceReport {
    let mut cases: Vec<PostCaseReport> = Vec::new();
    let probe_id = format!("reg-post-probe-{}", Uuid::new_v4());

    let (requirements, resource, get_status, probe_status) =
        match probe_post_endpoint(http, seller_url).await {
            Ok((pr, get_status, probe_status)) => match pr.accepts.first().cloned() {
                Some(reqs) => (reqs, pr.resource.clone(), get_status, probe_status),
                None => {
                    let mut r = post_case("post_probe_405_and_402_extension", &probe_id);
                    r.http_statuses = vec![get_status, probe_status];
                    r.error = Some("402 probe missing accepts requirements".to_string());
                    cases.push(r);
                    return assemble_post_report(cases);
                }
            },
            Err(err) => {
                let mut r = post_case("post_probe_405_and_402_extension", &probe_id);
                r.error = Some(err);
                cases.push(r);
                return assemble_post_report(cases);
            }
        };

    let mut probe_report = post_case("post_probe_405_and_402_extension", &probe_id);
    probe_report.http_statuses = vec![get_status, probe_status];
    {
        let mut errors: Vec<String> = Vec::new();
        if get_status != 405 {
            errors.push(format!(
                "GET {POST_ENDPOINT} expected 405, got {get_status}"
            ));
        }
        let ext = requirements
            .extra
            .extensions
            .as_ref()
            .and_then(|e| e.idempotency.as_ref());
        let details = json!({
            "get_status": get_status,
            "post_probe_status": probe_status,
            "idempotency_extension": ext
                .map(|e| serde_json::to_value(e).unwrap_or(Value::Null))
                .unwrap_or(Value::Null),
        });
        match ext {
            Some(ext) => {
                if ext.profile != "stellar-x402-idempotency-v1" {
                    errors.push(format!("extension profile {:?}", ext.profile));
                }
                if ext.execution_mode != ExecutionMode::SettleBeforeCompute {
                    errors.push(format!("extension execution_mode {:?}", ext.execution_mode));
                }
                if !ext.settlements_single_flight {
                    errors.push("settlements_single_flight != true".to_string());
                }
                if !ext.recovery_without_hash {
                    errors.push("recovery_without_hash != true".to_string());
                }
                if !ext
                    .header_names
                    .payment_id
                    .eq_ignore_ascii_case(PAYMENT_ID_HEADER)
                    || !ext
                        .header_names
                        .idempotency_key
                        .eq_ignore_ascii_case(IDEMPOTENCY_KEY_HEADER)
                {
                    errors.push("extension header names mismatch".to_string());
                }
            }
            None => errors.push("402 lacks extensions.idempotency".to_string()),
        }
        probe_report = finish_post_case(probe_report, errors, details);
    }
    cases.push(probe_report);

    println!("  [POST] case 2/5: paid 200 + deterministic + identical replay");
    let order_a_id = format!("reg-post-a-{}", Uuid::new_v4());
    let (paid_case, artifacts) = post_case_paid_replay(
        http,
        rpc,
        buyer_key,
        wallet_state,
        seller_url,
        &requirements,
        &resource,
        1,
        order_a_id,
    )
    .await;
    cases.push(paid_case);

    println!("  [POST] case 3/5: 422 idempotency_key_reuse (zero recompute)");
    match &artifacts {
        Some(a) => {
            let mismatch = post_case_mismatch_422(http, seller_url, a).await;
            cases.push(mismatch);
        }
        None => {
            let mut skipped = post_case("post_body_mismatch_422_zero_recompute", "skipped");
            skipped.error = Some("skipped: paid case failed, no Order A artifacts".to_string());
            cases.push(skipped);
        }
    }

    println!(
        "  [POST] case 4/5: Order A dropped settle reply 202 -> worker recovery + claims + replay; Order B skip-upstream stays locked"
    );
    let order_c_id = format!("reg-post-rec-{}", Uuid::new_v4());
    let recovery_case = post_case_recovery(
        http,
        rpc,
        buyer_key,
        wallet_state,
        seller_url,
        &requirements,
        &resource,
        2,
        order_c_id,
    )
    .await;
    cases.push(recovery_case);

    println!("  [POST] case 5/5: concurrent duplicate POST -> single settlement");
    let order_d_id = format!("reg-post-dup-{}", Uuid::new_v4());
    let duplicate_case = post_case_concurrent_duplicate(
        http,
        rpc,
        buyer_key,
        wallet_state,
        seller_url,
        &requirements,
        &resource,
        3,
        order_d_id,
    )
    .await;
    cases.push(duplicate_case);

    assemble_post_report(cases)
}

fn assemble_post_report(cases: Vec<PostCaseReport>) -> PostEvidenceReport {
    let total = cases.len();
    let passed = cases.iter().filter(|c| c.passed).count();
    PostEvidenceReport {
        endpoint: POST_ENDPOINT.to_string(),
        total_cases: total,
        passed_cases: passed,
        all_passed: passed == total && total > 0,
        cases,
    }
}

fn print_summary_table(report: &RegressionReport, out_path: &str) {
    println!("\n================================================================================");
    println!("ENCORE402 LIVE TESTNET REGRESSION SUMMARY");
    println!("================================================================================");
    println!("Seller host       : {}", report.seller_host);
    println!("Stellar RPC host  : {}", report.stellar_rpc_host);
    println!("Buyer address     : {}", report.buyer_address);
    println!(
        "Normal /fee-stats : {} ({} ms)",
        if report.normal_fee_stats.passed {
            "PASS"
        } else {
            "FAIL"
        },
        report.normal_fee_stats.elapsed_ms
    );
    println!(
        "Normal /ledger-hd : {} ({} ms)",
        if report.normal_ledger_head.passed {
            "PASS"
        } else {
            "FAIL"
        },
        report.normal_ledger_head.elapsed_ms
    );
    println!("--------------------------------------------------------------------------------");
    println!(
        "{:<6} {:<6} {:<10} {:<10} {:<10} {:<10} {:<8}",
        "Trial", "Result", "Recov(ms)", "Claim1", "Claim2", "NegCtrl", "Restart"
    );
    println!("--------------------------------------------------------------------------------");
    for t in &report.trials {
        let recov = t
            .recovery_ms
            .map(|ms| ms.to_string())
            .unwrap_or_else(|| "-".to_string());
        let c1 = t
            .claim1_http_status
            .map(|s| format!("{s}/r{}", t.claim1_recovery_count.unwrap_or(0)))
            .unwrap_or_else(|| "-".to_string());
        let c2 = t
            .claim2_http_status
            .map(|s| format!("{s}/r{}", t.claim2_recovery_count.unwrap_or(0)))
            .unwrap_or_else(|| "-".to_string());
        let neg = match &t.negative_control {
            Some(n) if n.strictly_locked => "409/LOCK".to_string(),
            Some(n) => format!("{:?}/FAIL", n.claim_http_status),
            None => "-".to_string(),
        };
        let rst = if t.restart_triggered {
            if t.passed { "SURVIVED" } else { "FAILED" }
        } else {
            "-"
        };
        println!(
            "{:<6} {:<6} {:<10} {:<10} {:<10} {:<10} {:<8}",
            format!("#{:02}", t.trial),
            if t.passed { "PASS" } else { "FAIL" },
            recov,
            c1,
            c2,
            neg,
            rst
        );
    }
    println!("--------------------------------------------------------------------------------");
    println!(
        "Trials passed     : {}/{}",
        report.summary.trials_passed, report.summary.trials_total
    );
    println!(
        "Negative controls : {}/{} strictly locked (409 Conflict)",
        report.summary.negative_controls_locked, report.summary.negative_controls_total
    );
    if let Some(post) = &report.post_evidence {
        println!(
            "POST evidence     : {}/{} cases passed",
            post.passed_cases, post.total_cases
        );
        for c in &post.cases {
            println!(
                "  POST {:<6} {} (http={:?})",
                if c.passed { "PASS" } else { "FAIL" },
                c.case,
                c.http_statuses
            );
        }
    }
    if let Some(rt) = report.summary.restart_trial {
        println!(
            "Mid-flight restart: trial #{rt} -> {}",
            if report.summary.restart_survived == Some(true) {
                "SURVIVED"
            } else {
                "FAILED"
            }
        );
    }
    println!(
        "Recovery latency  : min={:?}ms median={:?}ms p95={:?}ms max={:?}ms (n={})",
        report.summary.recovery_latency.min_ms,
        report.summary.recovery_latency.median_ms,
        report.summary.recovery_latency.p95_ms,
        report.summary.recovery_latency.max_ms,
        report.summary.recovery_latency.count
    );
    println!("Evidence written  : {out_path}");
    println!("================================================================================\n");
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(all_passed) => {
            if all_passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("encore_regression fatal error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<bool, String> {
    let raw_seller = optional_env("SELLER_URL", DEFAULT_SELLER_URL);
    let seller_url =
        validate_seller_url(&raw_seller).map_err(|r| format!("invalid SELLER_URL: {r}"))?;
    let raw_rpc = optional_env("STELLAR_RPC_URL", DEFAULT_TESTNET_RPC_URL);
    let stellar_rpc_url =
        validate_stellar_rpc_url(&raw_rpc).map_err(|r| format!("invalid STELLAR_RPC_URL: {r}"))?;

    let trials: usize = match std::env::var("TRIALS") {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<usize>()
            .map_err(|e| format!("invalid TRIALS integer: {e}"))?,
        _ => DEFAULT_TRIALS,
    };
    if trials == 0 {
        return Err("TRIALS must be >= 1".to_string());
    }

    let out_path =
        validate_evidence_output_path_in_cwd(&optional_env("OUT_PATH", DEFAULT_OUT_PATH))
            .map_err(|err| format!("invalid OUT_PATH: {err}"))?;
    let restart_after_trial: Option<usize> = match std::env::var("RESTART_AFTER_TRIAL") {
        Ok(raw) if !raw.trim().is_empty() => Some(
            raw.trim()
                .parse::<usize>()
                .map_err(|e| format!("invalid RESTART_AFTER_TRIAL integer: {e}"))?,
        ),
        _ => None,
    };
    let restart_cmd: Option<String> = std::env::var("RESTART_CMD")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let buyer_key = load_buyer_key()?;
    let buyer_address = signing_key_to_g_address(&buyer_key);
    let seller_host = extract_host_for_log(&seller_url);
    let stellar_rpc_host = extract_host_for_log(&stellar_rpc_url);

    let rpc = StellarRpcClient::new(&stellar_rpc_url)
        .map_err(|err| format!("failed to initialize StellarRpcClient: {err}"))?;
    let http = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))?;
    let wallet_state = Arc::new(Mutex::new(BuyerWalletState::default()));

    let started_at = Utc::now().to_rfc3339();
    println!(
        "Starting Encore402 live Testnet regression ({trials} dropped-reply trials + 2 normal runs)"
    );
    println!("  Seller host     : {seller_host}");
    println!("  Stellar RPC host: {stellar_rpc_host}");
    println!("  Buyer address   : {buyer_address}");

    if env_flag(POST_ONLY_ENV) {
        println!("\n[POST_ONLY] Paid POST /api/jobs evidence only");
        let post = run_post_evidence(&http, &rpc, &buyer_key, &wallet_state, &seller_url).await;
        for c in &post.cases {
            println!(
                "  [POST] {} {} (http={:?}, err={:?})",
                if c.passed { "PASS" } else { "FAIL" },
                c.case,
                c.http_statuses,
                c.error
            );
        }
        let finished_at = Utc::now().to_rfc3339();
        let out = validate_evidence_output_path_in_cwd(&optional_env(
            POST_EVIDENCE_OUT_ENV,
            DEFAULT_POST_EVIDENCE_OUT,
        ))
        .map_err(|err| format!("invalid {POST_EVIDENCE_OUT_ENV}: {err}"))?;
        let out = out.display().to_string();
        write_post_jobs_evidence(
            &out,
            &post,
            &started_at,
            &finished_at,
            &buyer_address,
            &seller_host,
            &stellar_rpc_url,
        )?;
        println!(
            "POST evidence: {}/{} cases passed -> {out}",
            post.passed_cases, post.total_cases
        );
        return Ok(post.all_passed);
    }

    println!("\n[Step 1] Normal paid request on /api/fee-stats...");
    let normal_fee_stats = run_normal_paid_request(
        &http,
        &rpc,
        &buyer_key,
        &wallet_state,
        &seller_url,
        "/api/fee-stats",
        "feestats",
    )
    .await;
    println!(
        "  -> {} (status={:?}, digest_matches={}, {} ms)",
        if normal_fee_stats.passed {
            "PASS"
        } else {
            "FAIL"
        },
        normal_fee_stats.http_status,
        normal_fee_stats.digest_matches_body,
        normal_fee_stats.elapsed_ms
    );

    println!("\n[Step 2] Normal paid request on /api/ledger-head (2nd API endpoint reuse)...");
    let normal_ledger_head = run_normal_paid_request(
        &http,
        &rpc,
        &buyer_key,
        &wallet_state,
        &seller_url,
        "/api/ledger-head",
        "ledgerhead",
    )
    .await;
    println!(
        "  -> {} (status={:?}, digest_matches={}, {} ms)",
        if normal_ledger_head.passed {
            "PASS"
        } else {
            "FAIL"
        },
        normal_ledger_head.http_status,
        normal_ledger_head.digest_matches_body,
        normal_ledger_head.elapsed_ms
    );

    println!("\n[Step 3] Running {trials} dropped-reply live Testnet trials...");
    let mut trial_reports = Vec::with_capacity(trials);
    for trial in 1..=trials {
        let include_neg = trial == 1 || trial.is_multiple_of(5);
        let trial_restart_cmd = if restart_after_trial == Some(trial) {
            restart_cmd.as_deref()
        } else {
            None
        };
        println!(
            "  [Trial {trial:02}/{trials:02}] starting (negative_control={include_neg}, restart={})...",
            trial_restart_cmd.is_some()
        );
        let t = run_dropped_reply_trial(
            trial,
            &http,
            &rpc,
            &buyer_key,
            &wallet_state,
            &seller_url,
            include_neg,
            trial_restart_cmd,
        )
        .await;
        println!(
            "  [Trial {trial:02}/{trials:02}] {} (recovery_ms={:?}, status={:?}, err={:?})",
            if t.passed { "PASS" } else { "FAIL" },
            t.recovery_ms,
            t.final_receipt_status,
            t.error
        );
        trial_reports.push(t);
    }

    let post_enabled = std::env::var(POST_EVIDENCE_ENV)
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        })
        .unwrap_or(true);
    let post_evidence = if post_enabled {
        println!("\n[Step 4] Paid POST idempotency evidence on /api/jobs...");
        let post = run_post_evidence(&http, &rpc, &buyer_key, &wallet_state, &seller_url).await;
        for c in &post.cases {
            println!(
                "  [POST] {} {} (http={:?}, err={:?})",
                if c.passed { "PASS" } else { "FAIL" },
                c.case,
                c.http_statuses,
                c.error
            );
        }
        Some(post)
    } else {
        None
    };

    let finished_at = Utc::now().to_rfc3339();
    if let Ok(out) = std::env::var(POST_EVIDENCE_OUT_ENV) {
        let out = out.trim();
        if !out.is_empty()
            && let Some(post) = &post_evidence
        {
            let out = validate_evidence_output_path_in_cwd(out)
                .map_err(|err| format!("invalid {POST_EVIDENCE_OUT_ENV}: {err}"))?;
            let out = out.display().to_string();
            write_post_jobs_evidence(
                &out,
                post,
                &started_at,
                &finished_at,
                &buyer_address,
                &seller_host,
                &stellar_rpc_url,
            )?;
            println!("POST evidence written to {out}");
        }
    }
    let trials_passed = trial_reports.iter().filter(|t| t.passed).count();
    let trials_failed = trial_reports.len().saturating_sub(trials_passed);
    let negative_controls_total = trial_reports
        .iter()
        .filter(|t| t.negative_control.is_some())
        .count();
    let negative_controls_locked = trial_reports
        .iter()
        .filter(|t| {
            t.negative_control
                .as_ref()
                .map(|n| n.strictly_locked)
                .unwrap_or(false)
        })
        .count();
    let restart_survived = restart_after_trial.and_then(|rt| {
        trial_reports
            .iter()
            .find(|t| t.trial == rt && t.restart_triggered)
            .map(|t| t.passed)
    });
    let recovery_samples: Vec<u128> = trial_reports.iter().filter_map(|t| t.recovery_ms).collect();
    let recovery_latency = compute_latency_stats(recovery_samples);

    let normal_fee_stats_passed = normal_fee_stats.passed;
    let normal_ledger_head_passed = normal_ledger_head.passed;
    let post_evidence_passed = post_evidence.as_ref().map(|p| p.all_passed);
    let all_passed = normal_fee_stats_passed
        && normal_ledger_head_passed
        && trials_failed == 0
        && negative_controls_locked == negative_controls_total
        && post_evidence_passed.unwrap_or(true)
        && match restart_after_trial {
            Some(_) => restart_survived == Some(true),
            None => true,
        };

    let report = RegressionReport {
        schema_version: 2,
        started_at,
        finished_at,
        network: STELLAR_TESTNET_NETWORK.to_string(),
        seller_host,
        stellar_rpc_host,
        buyer_address,
        normal_fee_stats,
        normal_ledger_head,
        trials: trial_reports,
        post_evidence,
        summary: RegressionSummary {
            all_passed,
            normal_fee_stats_passed,
            normal_ledger_head_passed,
            trials_total: trials,
            trials_passed,
            trials_failed,
            negative_controls_total,
            negative_controls_locked,
            restart_trial: restart_after_trial,
            restart_survived,
            recovery_latency,
            post_evidence_passed,
        },
    };

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed creating output directory '{}': {err}",
                parent.display()
            )
        })?;
    }
    let json_text = serde_json::to_string_pretty(&report)
        .map_err(|err| format!("failed serializing regression report JSON: {err}"))?;
    fs::write(&out_path, json_text).map_err(|err| {
        format!(
            "failed writing regression report to '{}': {err}",
            out_path.display()
        )
    })?;

    let out_path_display = out_path.to_string_lossy().into_owned();
    print_summary_table(&report, &out_path_display);
    Ok(all_passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_output_path_must_stay_inside_working_dir() {
        let base = std::env::temp_dir().join(format!(
            "encore-regression-output-path-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("evidence")).expect("create temp evidence dir");
        fs::create_dir_all(base.join("dir.json")).expect("create dir named like json");
        fs::write(base.join("evidence/real.json"), b"{}").expect("write real file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(base.join("evidence"), base.join("linked")).expect("symlink dir");
            symlink(
                base.join("evidence/real.json"),
                base.join("evidence/link.json"),
            )
            .expect("symlink file");
        }

        for good in [
            "evidence/post_jobs.json",
            "./evidence/post_jobs.json",
            "evidence/sub/new.json",
        ] {
            assert!(
                validate_evidence_output_path(&base, good).is_ok(),
                "expected '{good}' to be accepted"
            );
        }
        let mut bad = vec![
            "",
            " evidence/post_jobs.json",
            "/tmp/post_jobs.json",
            "../post_jobs.json",
            "evidence/../../post_jobs.json",
            "evidence/post_jobs.txt",
            "evidence",
            "dir.json",
        ];
        #[cfg(unix)]
        bad.extend(["linked/post_jobs.json", "evidence/link.json"]);
        for rejected in bad {
            assert!(
                validate_evidence_output_path(&base, rejected).is_err(),
                "expected '{rejected}' to be rejected"
            );
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn status_history_sequence_rejects_malformed_entries() {
        let valid = json!({
            "status_history": [
                {"status": "pending_settle", "at": "2026-01-01T00:00:00Z"},
                {"status": "paid", "at": "2026-01-01T00:01:00Z"}
            ]
        });
        assert_eq!(
            status_history_sequence(&valid).expect("valid history"),
            vec!["pending_settle".to_string(), "paid".to_string()]
        );
        for malformed in [
            json!({}),
            json!({"status_history": "pending_settle"}),
            json!({"status_history": [{"at": "2026-01-01T00:00:00Z"}]}),
            json!({"status_history": [{"status": "", "at": "2026-01-01T00:00:00Z"}]}),
            json!({"status_history": [{"status": 123, "at": "2026-01-01T00:00:00Z"}]}),
            json!({"status_history": [{"status": "paid"}]}),
            json!({"status_history": [{"status": "paid", "at": ""}]}),
        ] {
            assert!(
                status_history_sequence(&malformed).is_err(),
                "expected malformed status_history to be rejected: {malformed}"
            );
        }
    }

    #[test]
    fn settlement_contract_must_be_official_testnet_usdc_sac() {
        assert!(validate_settlement_contract("order A", STELLAR_TESTNET_USDC_SAC).is_ok());
        let err = validate_settlement_contract(
            "order A",
            "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4",
        )
        .expect_err("unrelated contract must be rejected");
        assert!(err.contains("official Testnet USDC SAC"), "{err}");
    }
}
