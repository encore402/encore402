use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use ed25519_dalek::SigningKey;
use encore_buyer::{
    BuyerWalletState, DEFAULT_SELLER_URL, PaymentRequiredBody, RecoveryChallengeResponse,
    build_signed_x402_order, compute_expiration_ledger, ensure_funded, extract_host_for_log,
    random_positive_nonce, read_bounded_body, validate_seller_url, validate_stellar_rpc_url,
};
use encore_receipt::{OwnershipChallenge, compute_sha256_hex, sign_challenge};
use encore_stellar::xdr_auth::signing_key_to_g_address;
use encore_stellar::{DEFAULT_TESTNET_RPC_URL, STELLAR_TESTNET_NETWORK, StellarRpcClient};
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
const DROP_SETTLE_REPLY_HEADER: &str = "x-encore-drop-settle-reply";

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

    let out_path = optional_env("OUT_PATH", DEFAULT_OUT_PATH);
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

    let finished_at = Utc::now().to_rfc3339();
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
    let all_passed = normal_fee_stats_passed
        && normal_ledger_head_passed
        && trials_failed == 0
        && negative_controls_locked == negative_controls_total
        && match restart_after_trial {
            Some(_) => restart_survived == Some(true),
            None => true,
        };

    let report = RegressionReport {
        schema_version: 1,
        started_at,
        finished_at,
        network: STELLAR_TESTNET_NETWORK.to_string(),
        seller_host,
        stellar_rpc_host,
        buyer_address,
        normal_fee_stats,
        normal_ledger_head,
        trials: trial_reports,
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
        },
    };

    if let Some(parent) = Path::new(&out_path).parent()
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
    fs::write(&out_path, json_text)
        .map_err(|err| format!("failed writing regression report to '{out_path}': {err}"))?;

    print_summary_table(&report, &out_path);
    Ok(all_passed)
}
