use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, Response, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use encore_receipt::{OwnershipChallenge, sign_challenge};
use encore_stellar::horizon::fund_testnet_account_with_usdc;
use encore_stellar::types::{DEFAULT_TESTNET_HORIZON_URL, STELLAR_TESTNET_USDC_ISSUER};
use encore_stellar::xdr_auth::{
    attach_auth_and_soroban_data, build_unsigned_transfer_tx, decode_auth_entry,
    decode_soroban_transaction_data, encode_transaction_envelope, extract_exact_transfer,
    sign_soroban_auth_entry, signing_key_to_g_address, verify_simulated_auth_entry_before_signing,
};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, PaymentPayload, PaymentRequirements, ResourceInfo,
    STELLAR_TESTNET_PASSPHRASE, StellarPayload, StellarRpcClient,
};
use rand::RngCore;
use rand::rngs::OsRng;
use reqwest::Client;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use stellar_strkey::Strkey;
use stellar_strkey::ed25519::PrivateKey;
use stellar_xdr::{
    AccountId, AlphaNum4, Asset, AssetCode4, ChangeTrustAsset, ChangeTrustOp, DecoratedSignature,
    Limits, Memo, MuxedAccount, Operation, OperationBody, PathPaymentStrictReceiveOp,
    Preconditions, PublicKey, SequenceNumber, Signature, SignatureHint, Transaction,
    TransactionEnvelope, TransactionExt, TransactionSignaturePayload,
    TransactionSignaturePayloadTaggedTransaction, TransactionV1Envelope, Uint256, VecM, WriteXdr,
};
use tokio::sync::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

pub const DEFAULT_BUYER_BIND_ADDR: &str = "0.0.0.0:4022";
pub const DEFAULT_SELLER_URL: &str = "http://127.0.0.1:4020";
pub const MAX_RESPONSE_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_TOPUP_USDC_STROOPS: i64 = 50_000_000; // 5.00 USDC (7 decimals = 500 live runs)
pub const MIN_USDC_BALANCE_STROOPS: i64 = 10_000_000; // 1.00 USDC threshold (100 live runs buffer)
pub const TOPUP_CHECK_INTERVAL_SPENDS: u32 = 15;

const PAYMENT_SIGNATURE_HEADER: &str = "payment-signature";
const PAYMENT_ID_HEADER: &str = "x-payment-id";
const DROP_SETTLE_REPLY_HEADER: &str = "x-encore-drop-settle-reply";
const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
pub const POST_JOBS_ENDPOINT: &str = "/api/jobs";

#[derive(Debug)]
pub enum BuyerError {
    InvalidEnv { key: &'static str, reason: String },
    HttpClientBuild(reqwest::Error),
    Stellar(encore_stellar::StellarError),
}

impl fmt::Display for BuyerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEnv { key, reason } => {
                write!(f, "invalid environment variable {key}: {reason}")
            }
            Self::HttpClientBuild(err) => write!(f, "failed to build HTTP client: {err}"),
            Self::Stellar(err) => write!(f, "stellar client initialization error: {err}"),
        }
    }
}

impl std::error::Error for BuyerError {}

#[derive(Clone)]
pub struct BuyerConfig {
    pub bind_addr: String,
    pub seller_url: String,
    pub stellar_rpc_url: String,
    pub buyer_key: SigningKey,
}

impl fmt::Debug for BuyerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuyerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("seller_host", &extract_host_for_log(&self.seller_url))
            .field(
                "stellar_rpc_host",
                &extract_host_for_log(&self.stellar_rpc_url),
            )
            .field("buyer_address", &self.buyer_address())
            .field("buyer_key", &"[REDACTED]")
            .finish()
    }
}

impl BuyerConfig {
    pub fn from_env() -> Result<Self, BuyerError> {
        let bind_addr = optional_env("BUYER_BIND_ADDR", DEFAULT_BUYER_BIND_ADDR);
        let raw_seller = optional_env("SELLER_URL", DEFAULT_SELLER_URL);
        let seller_url =
            validate_seller_url(&raw_seller).map_err(|reason| BuyerError::InvalidEnv {
                key: "SELLER_URL",
                reason,
            })?;

        let raw_rpc = optional_env("STELLAR_RPC_URL", DEFAULT_TESTNET_RPC_URL);
        let stellar_rpc_url =
            validate_stellar_rpc_url(&raw_rpc).map_err(|reason| BuyerError::InvalidEnv {
                key: "STELLAR_RPC_URL",
                reason,
            })?;

        let buyer_key = match std::env::var("DEMO_BUYER_SECRET") {
            Ok(raw) if !raw.trim().is_empty() => {
                let private =
                    PrivateKey::from_string(raw.trim()).map_err(|_| BuyerError::InvalidEnv {
                        key: "DEMO_BUYER_SECRET",
                        reason: "must be a valid Stellar Ed25519 secret seed (S...)".to_string(),
                    })?;
                SigningKey::from_bytes(&private.0)
            }
            _ => SigningKey::generate(&mut OsRng),
        };

        Ok(Self {
            bind_addr,
            seller_url,
            stellar_rpc_url,
            buyer_key,
        })
    }

    pub fn buyer_address(&self) -> String {
        signing_key_to_g_address(&self.buyer_key)
    }

    pub fn seller_host_for_log(&self) -> String {
        extract_host_for_log(&self.seller_url)
    }

    pub fn stellar_rpc_host_for_log(&self) -> String {
        extract_host_for_log(&self.stellar_rpc_url)
    }
}

#[derive(Debug, Default, Clone)]
pub struct BuyerWalletState {
    pub funded: bool,
    pub successful_spends: u32,
    last_topup_check_spend: u32,
}

#[derive(Clone)]
pub struct BuyerState {
    pub config: Arc<BuyerConfig>,
    pub rpc: StellarRpcClient,
    pub http: Client,
    pub wallet_state: Arc<Mutex<BuyerWalletState>>,
    pub funded_flag: Arc<AtomicBool>,
    pub run_lock: Arc<Mutex<()>>,
    /// Last paid POST /api/jobs demo (in-memory only, never serialized) so the
    /// 422 body-mismatch scenario can reuse its idempotency key + authorization
    /// with a different body and prove zero recompute without a second payment.
    pub last_post: Arc<Mutex<Option<LastPostDemo>>>,
}

#[derive(Debug, Clone)]
pub struct LastPostDemo {
    payment_id: String,
    signature_b64: String,
    request_body: Value,
    seller_pay_to: String,
    auth_nonce: i64,
    auth_entry_fingerprint: String,
    auth_intent_fingerprint: String,
    signature_expiration_ledger: u32,
    http_status: u16,
    body: Value,
}

impl fmt::Debug for BuyerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuyerState")
            .field("config", &self.config)
            .finish()
    }
}

impl BuyerState {
    pub fn from_config(config: BuyerConfig) -> Result<Self, BuyerError> {
        let rpc = StellarRpcClient::new(&config.stellar_rpc_url).map_err(BuyerError::Stellar)?;
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(BuyerError::HttpClientBuild)?;

        Ok(Self {
            config: Arc::new(config),
            rpc,
            http,
            wallet_state: Arc::new(Mutex::new(BuyerWalletState::default())),
            funded_flag: Arc::new(AtomicBool::new(false)),
            run_lock: Arc::new(Mutex::new(())),
            last_post: Arc::new(Mutex::new(None)),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedOrderMeta {
    pub auth_nonce: i64,
    pub auth_entry_fingerprint: String,
    pub auth_intent_fingerprint: String,
    pub signature_expiration_ledger: u32,
    pub payer: String,
    pub recipient: String,
    pub amount: i128,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRequiredBody {
    pub x402_version: u8,
    pub resource: ResourceInfo,
    pub accepts: Vec<PaymentRequirements>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RunRequest {
    pub endpoint: Option<String>,
    pub mode: Option<String>,
    /// For mode="body_mismatch": reuse this paid POST payment_id when it matches
    /// the in-memory last paid POST demo; otherwise a fresh paid POST runs first.
    #[serde(default)]
    pub payment_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RecoverRequest {
    pub payment_id: String,
}

#[derive(Debug, Deserialize)]
pub struct RecoveryChallengeResponse {
    pub challenge_nonce: String,
    pub payment_id: String,
    pub payer_address: String,
    pub domain: String,
    pub expires_at_unix: i64,
}

#[derive(Debug, Clone, Serialize)]
struct OrderRunSummary {
    payment_id: String,
    auth_nonce: i64,
    auth_entry_fingerprint: String,
    auth_intent_fingerprint: String,
    signature_expiration_ledger: u32,
    http_status: u16,
    body: Value,
}

#[derive(Debug, Serialize)]
struct RunResponse {
    started_at: String,
    endpoint: String,
    mode: String,
    buyer_address: String,
    seller_pay_to: String,
    amount_usdc: &'static str,
    order_a: OrderRunSummary,
    order_b: OrderRunSummary,
    execution_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_body: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_mismatch: Option<Value>,
}

pub fn demo_post_body() -> Value {
    json!({"input": "hello encore", "limit": 3, "source": "dashboard-simulator"})
}

pub fn demo_post_mismatch_body() -> Value {
    json!({"input": "hello encore - changed body", "limit": 4, "source": "dashboard-simulator"})
}

pub fn validate_seller_url(raw: &str) -> Result<String, String> {
    validate_base_url(raw, &["localhost", "127.0.0.1", "seller"])
}

pub fn validate_stellar_rpc_url(raw: &str) -> Result<String, String> {
    validate_base_url(raw, &["localhost", "127.0.0.1"])
}

fn validate_base_url(raw: &str, allowed_http_hosts: &[&str]) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "must be a valid URL".to_string())?;

    if parsed.cannot_be_a_base() {
        return Err("URL must be a hierarchical base URL".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL must not contain embedded userinfo credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("base URL must not contain query or fragment components".to_string());
    }
    let Some(host) = parsed.host_str() else {
        return Err("URL must contain a host".to_string());
    };
    let allowed = match parsed.scheme() {
        "https" => true,
        "http" => allowed_http_hosts.contains(&host),
        _ => false,
    };
    if !allowed {
        return Err(format!(
            "must use https:// or http:// for allowed hosts ({})",
            allowed_http_hosts.join(", ")
        ));
    }
    Ok(trimmed.to_string())
}

pub fn extract_host_for_log(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "<invalid>".to_string())
}

pub fn validate_allowed_endpoint(raw: &str) -> Result<&'static str, &'static str> {
    match raw {
        "/api/fee-stats" => Ok("/api/fee-stats"),
        "/api/ledger-head" => Ok("/api/ledger-head"),
        "/api/jobs" => Ok("/api/jobs"),
        _ => Err("endpoint must be '/api/fee-stats', '/api/ledger-head', or '/api/jobs'"),
    }
}

pub fn validate_allowed_mode(raw: &str) -> Result<&'static str, &'static str> {
    match raw {
        "drop_reply" => Ok("drop_reply"),
        "normal" => Ok("normal"),
        "body_mismatch" => Ok("body_mismatch"),
        _ => Err("mode must be 'drop_reply', 'normal', or 'body_mismatch'"),
    }
}

pub fn validate_demo_combination(endpoint: &str, mode: &str) -> Result<(), &'static str> {
    if mode == "body_mismatch" && endpoint != POST_JOBS_ENDPOINT {
        return Err("mode 'body_mismatch' requires endpoint '/api/jobs'");
    }
    Ok(())
}

pub fn validate_payment_id(raw: &str) -> Result<&str, &'static str> {
    if raw.is_empty() {
        return Err("payment_id must not be empty");
    }
    if raw.len() > 128 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("payment_id must be 1..=128 non-whitespace printable characters");
    }
    Ok(raw)
}

pub fn compute_expiration_ledger(latest_ledger: u32, max_timeout_seconds: u64) -> u32 {
    // Stellar Testnet averages ~5s/ledger; stay within Rail402's maxTimeoutSeconds window.
    let ledgers = (max_timeout_seconds / 5).clamp(6, 12) as u32;
    latest_ledger.saturating_add(ledgers)
}

pub fn random_positive_nonce() -> i64 {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    (i64::from_be_bytes(bytes) & i64::MAX).max(1)
}

/// Builds and signs a Stellar Protocol 30 x402 v2 exact USDC transfer authorization:
/// build_unsigned_transfer_tx -> simulate(record) -> verify_simulated_auth_entry_before_signing
/// -> sign_soroban_auth_entry -> simulate(enforce) -> attach_auth_and_soroban_data -> extract_exact_transfer.
pub async fn build_signed_x402_order(
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    requirements: &PaymentRequirements,
    resource: &ResourceInfo,
    nonce: i64,
    expiration_ledger: u32,
) -> Result<(PaymentPayload, SignedOrderMeta), String> {
    let payer = signing_key_to_g_address(buyer_key);
    let amount: i128 = requirements
        .amount
        .parse()
        .map_err(|_| "invalid payment requirements amount".to_string())?;

    let unsigned_tx =
        build_unsigned_transfer_tx(&requirements.asset, &payer, &requirements.pay_to, amount)
            .map_err(|err| format!("failed building unsigned transfer tx: {err}"))?;
    let unsigned_b64 = encode_transaction_envelope(&unsigned_tx)
        .map_err(|err| format!("failed encoding unsigned transfer tx: {err}"))?;

    let sim = rpc
        .simulate_transaction(&unsigned_b64, Some("record"))
        .await
        .map_err(|err| format!("record simulation failed: {err}"))?;
    if let Some(sim_err) = sim.error.as_deref() {
        return Err(format!("record simulation returned RPC error: {sim_err}"));
    }

    let tx_data_b64 = sim
        .transaction_data
        .as_deref()
        .ok_or_else(|| "record simulation missing transactionData".to_string())?;
    let min_fee: u32 = sim
        .min_resource_fee
        .as_deref()
        .ok_or_else(|| "record simulation missing minResourceFee".to_string())?
        .parse()
        .map_err(|err| format!("invalid record simulation minResourceFee: {err}"))?;

    let raw_auth_list = sim
        .results
        .first()
        .map(|r| r.auth.clone())
        .unwrap_or_default();
    if raw_auth_list.len() != 1 {
        return Err(format!(
            "expected 1 simulated auth entry, got {}",
            raw_auth_list.len()
        ));
    }

    let sim_auth = decode_auth_entry(&raw_auth_list[0])
        .map_err(|err| format!("failed decoding simulated auth entry: {err}"))?;

    verify_simulated_auth_entry_before_signing(
        &sim_auth,
        &requirements.asset,
        &payer,
        &requirements.pay_to,
        amount,
    )
    .map_err(|err| format!("simulated auth entry failed safety validation: {err}"))?;

    let signed_auth = sign_soroban_auth_entry(
        &sim_auth,
        STELLAR_TESTNET_PASSPHRASE,
        buyer_key,
        nonce,
        expiration_ledger,
    )
    .map_err(|err| format!("failed signing Soroban auth entry: {err}"))?;
    let soroban_data = decode_soroban_transaction_data(tx_data_b64)
        .map_err(|err| format!("failed decoding record soroban transactionData: {err}"))?;

    let draft_assembled = attach_auth_and_soroban_data(
        unsigned_tx.clone(),
        vec![signed_auth.clone()],
        soroban_data,
        min_fee,
    )
    .map_err(|err| format!("failed assembling draft transaction: {err}"))?;
    let draft_b64 = encode_transaction_envelope(&draft_assembled)
        .map_err(|err| format!("failed encoding draft transaction: {err}"))?;

    let enforcing_sim = rpc
        .simulate_transaction(&draft_b64, Some("enforce"))
        .await
        .map_err(|err| format!("enforcing simulation failed: {err}"))?;
    if let Some(sim_err) = enforcing_sim.error.as_deref() {
        return Err(format!(
            "enforcing simulation returned RPC error: {sim_err}"
        ));
    }

    let final_tx_data_b64 = enforcing_sim
        .transaction_data
        .as_deref()
        .ok_or_else(|| "enforcing simulation missing transactionData".to_string())?;
    let final_min_fee: u32 = enforcing_sim
        .min_resource_fee
        .as_deref()
        .ok_or_else(|| "enforcing simulation missing minResourceFee".to_string())?
        .parse()
        .map_err(|err| format!("invalid enforcing simulation minResourceFee: {err}"))?;
    let final_soroban_data = decode_soroban_transaction_data(final_tx_data_b64)
        .map_err(|err| format!("failed decoding enforcing soroban transactionData: {err}"))?;

    let assembled = attach_auth_and_soroban_data(
        unsigned_tx,
        vec![signed_auth],
        final_soroban_data,
        final_min_fee,
    )
    .map_err(|err| format!("failed assembling final transaction: {err}"))?;
    let assembled_b64 = encode_transaction_envelope(&assembled)
        .map_err(|err| format!("failed encoding final transaction: {err}"))?;

    let verified = extract_exact_transfer(&assembled)
        .map_err(|err| format!("failed verifying assembled exact transfer: {err}"))?;

    let meta = SignedOrderMeta {
        auth_nonce: verified.nonce,
        auth_entry_fingerprint: verified.auth_entry_fingerprint,
        auth_intent_fingerprint: verified.auth_intent_fingerprint,
        signature_expiration_ledger: verified.signature_expiration_ledger,
        payer: verified.from,
        recipient: verified.to,
        amount: verified.amount,
    };

    let payload = PaymentPayload {
        x402_version: 2,
        resource: resource.clone(),
        accepted: requirements.clone(),
        payload: StellarPayload {
            transaction: assembled_b64,
        },
    };

    Ok((payload, meta))
}

#[derive(Debug, Deserialize)]
struct HorizonAccountInfo {
    sequence: String,
    #[serde(default)]
    balances: Vec<HorizonBalance>,
}

#[derive(Debug, Deserialize)]
struct HorizonBalance {
    balance: String,
    #[serde(default)]
    asset_code: Option<String>,
    #[serde(default)]
    asset_issuer: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HorizonSubmitReply {
    hash: Option<String>,
    successful: Option<bool>,
}

/// Parses a Stellar Horizon 7-decimal asset balance string (e.g. `"0.5000000"`) into stroops.
pub fn parse_stellar_balance_to_stroops(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let mut parts = trimmed.split('.');
    let whole_str = parts.next()?;
    let frac_str = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return None;
    }
    if whole_str.is_empty() || !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: i64 = whole_str.parse().ok()?;
    let mut frac_padded = String::with_capacity(7);
    for ch in frac_str.chars().take(7) {
        frac_padded.push(ch);
    }
    while frac_padded.len() < 7 {
        frac_padded.push('0');
    }
    let frac: i64 = frac_padded.parse().ok()?;
    whole.checked_mul(10_000_000)?.checked_add(frac)
}

async fn fetch_horizon_account(
    http: &Client,
    g_addr: &str,
) -> Result<Option<HorizonAccountInfo>, String> {
    let url = format!("{DEFAULT_TESTNET_HORIZON_URL}/accounts/{g_addr}");
    // Read-only lookup: replay transient gateway/transport failures instead
    // of reporting the buyer unfunded (or falling back to Friendbot) because
    // Horizon answered one 502.
    let mut attempt = 1;
    let mut resp = loop {
        match http.get(&url).timeout(Duration::from_secs(15)).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if matches!(status, 429 | 502 | 503 | 504) && attempt < 3 {
                    tokio::time::sleep(Duration::from_millis(300 * attempt)).await;
                    attempt += 1;
                    continue;
                }
                break resp;
            }
            Err(err) => {
                let transient = err.is_connect() || err.is_timeout() || err.is_request();
                if transient && attempt < 3 {
                    tokio::time::sleep(Duration::from_millis(300 * attempt)).await;
                    attempt += 1;
                    continue;
                }
                return Err(format!("Horizon account lookup failed: {err}"));
            }
        }
    };
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!(
            "Horizon account lookup returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let bytes = read_bounded_body(&mut resp).await?;
    let info: HorizonAccountInfo = serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed to parse Horizon account JSON: {err}"))?;
    Ok(Some(info))
}

/// One paid demo run costs 0.01 USDC; at or above this the buyer can run.
const ONE_RUN_USDC_STROOPS: i64 = 100_000;

/// Refreshes the public `funded` label from the buyer's real Horizon
/// balance. The flag used to flip only after the first demo run, so a
/// freshly restarted buyer with plenty of USDC reported `funded: false`
/// until someone ran the simulator. A lookup failure keeps the previous
/// value rather than flapping the label on one transient error.
pub async fn refresh_funded_status(state: &BuyerState) -> bool {
    let g_addr = state.config.buyer_address();
    match fetch_horizon_account(&state.http, &g_addr).await {
        Ok(Some(acct)) => {
            let (has_trustline, usdc_stroops) = find_usdc_balance(&acct);
            let funded = has_trustline && usdc_stroops >= ONE_RUN_USDC_STROOPS;
            state.funded_flag.store(funded, Ordering::Relaxed);
            // Keep the internal cache in sync with the observed balance:
            // at/above the top-up buffer ensure_funded may skip its lookup,
            // below it the cache must clear so the next run re-checks and
            // tops up instead of trusting a stale funded=true.
            state.wallet_state.lock().await.funded =
                has_trustline && usdc_stroops >= MIN_USDC_BALANCE_STROOPS;
            funded
        }
        Ok(None) => {
            state.funded_flag.store(false, Ordering::Relaxed);
            state.wallet_state.lock().await.funded = false;
            false
        }
        Err(err) => {
            warn!(
                buyer_address = %g_addr,
                error = %err,
                "funded-status Horizon lookup failed; keeping previous label"
            );
            state.funded_flag.load(Ordering::Relaxed)
        }
    }
}

fn find_usdc_balance(info: &HorizonAccountInfo) -> (bool, i64) {
    for bal in &info.balances {
        if bal.asset_code.as_deref() == Some("USDC")
            && bal.asset_issuer.as_deref() == Some(STELLAR_TESTNET_USDC_ISSUER)
        {
            let stroops = parse_stellar_balance_to_stroops(&bal.balance).unwrap_or(0);
            return (true, stroops);
        }
    }
    (false, 0)
}

async fn topup_existing_testnet_account_usdc(
    http: &Client,
    signing_key: &SigningKey,
    current_sequence: &str,
    needs_trustline: bool,
    swap_usdc_stroops: i64,
) -> Result<String, String> {
    let next_seq = current_sequence
        .parse::<i64>()
        .map_err(|err| format!("invalid Horizon sequence: {err}"))?
        + 1;

    let issuer_pk = match Strkey::from_string(STELLAR_TESTNET_USDC_ISSUER) {
        Ok(Strkey::PublicKeyEd25519(pk)) => Uint256(pk.0),
        _ => return Err("invalid STELLAR_TESTNET_USDC_ISSUER constant".to_string()),
    };
    let usdc_asset = Asset::CreditAlphanum4(AlphaNum4 {
        asset_code: AssetCode4(*b"USDC"),
        issuer: AccountId(PublicKey::PublicKeyTypeEd25519(issuer_pk)),
    });
    let pk_bytes = signing_key.verifying_key().to_bytes();

    let mut ops = Vec::new();
    if needs_trustline {
        let trust_asset = match &usdc_asset {
            Asset::CreditAlphanum4(a4) => ChangeTrustAsset::CreditAlphanum4(a4.clone()),
            _ => unreachable!(),
        };
        ops.push(Operation {
            source_account: None,
            body: OperationBody::ChangeTrust(ChangeTrustOp {
                line: trust_asset,
                limit: i64::MAX,
            }),
        });
    }
    ops.push(Operation {
        source_account: None,
        body: OperationBody::PathPaymentStrictReceive(PathPaymentStrictReceiveOp {
            send_asset: Asset::Native,
            send_max: 2_000 * 10_000_000,
            destination: MuxedAccount::Ed25519(Uint256(pk_bytes)),
            dest_asset: usdc_asset,
            dest_amount: swap_usdc_stroops,
            path: VecM::default(),
        }),
    });

    let op_count = ops.len() as u32;
    let tx = Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(pk_bytes)),
        fee: 1_000 * op_count,
        seq_num: SequenceNumber(next_seq),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: VecM::try_from(ops).map_err(|err| format!("XDR op list error: {err}"))?,
        ext: TransactionExt::V0,
    };

    let network_id =
        stellar_xdr::Hash(Sha256::digest(STELLAR_TESTNET_PASSPHRASE.as_bytes()).into());
    let sig_payload = TransactionSignaturePayload {
        network_id,
        tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(tx.clone()),
    };
    let payload_xdr = sig_payload
        .to_xdr(Limits::none())
        .map_err(|err| format!("XDR encode error: {err}"))?;
    let tx_hash: [u8; 32] = Sha256::digest(&payload_xdr).into();
    let sig = signing_key.sign(&tx_hash);
    let hint = SignatureHint([pk_bytes[28], pk_bytes[29], pk_bytes[30], pk_bytes[31]]);
    let decorated = DecoratedSignature {
        hint,
        signature: Signature(
            sig.to_bytes()
                .to_vec()
                .try_into()
                .map_err(|err: stellar_xdr::Error| format!("signature XDR error: {err}"))?,
        ),
    };
    let signed_env = TransactionEnvelope::Tx(TransactionV1Envelope {
        tx,
        signatures: VecM::try_from(vec![decorated])
            .map_err(|err| format!("signature vec XDR error: {err}"))?,
    });
    let env_b64 = signed_env
        .to_xdr_base64(Limits::none())
        .map_err(|err| format!("envelope base64 XDR error: {err}"))?;

    let mut submit_resp = http
        .post(format!("{DEFAULT_TESTNET_HORIZON_URL}/transactions"))
        .form(&[("tx", env_b64)])
        .send()
        .await
        .map_err(|err| format!("Horizon USDC top-up submit failed: {err}"))?;
    let status = submit_resp.status();
    let bytes = read_bounded_body(&mut submit_resp).await?;
    if !status.is_success() {
        return Err(format!(
            "Horizon USDC top-up returned HTTP {}",
            status.as_u16()
        ));
    }
    let parsed: HorizonSubmitReply = serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed parsing Horizon submit JSON: {err}"))?;
    if parsed.successful != Some(true) {
        return Err("Horizon USDC top-up transaction did not report successful=true".to_string());
    }
    let hash = parsed
        .hash
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Horizon USDC top-up succeeded without transaction hash".to_string())?;
    Ok(hash.to_string())
}

/// Ensures the Testnet buyer wallet is funded with XLM + Testnet USDC.
/// Runs on the first call, and checks/tops up every 15 successful spends if USDC runs low.
pub async fn ensure_funded(
    buyer_key: &SigningKey,
    wallet_state: &Arc<Mutex<BuyerWalletState>>,
) -> Result<(), String> {
    let mut guard = wallet_state.lock().await;
    let needs_initial = !guard.funded;
    let needs_periodic = guard.funded
        && guard.successful_spends > 0
        && guard
            .successful_spends
            .is_multiple_of(TOPUP_CHECK_INTERVAL_SPENDS)
        && guard.last_topup_check_spend != guard.successful_spends;

    if !needs_initial && !needs_periodic {
        return Ok(());
    }

    let g_addr = signing_key_to_g_address(buyer_key);
    let http = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|err| format!("failed building Horizon HTTP client: {err}"))?;

    match fetch_horizon_account(&http, &g_addr).await {
        Ok(None) => {
            // Account does not exist on Testnet yet: provision via Friendbot + USDC swap.
            match fund_testnet_account_with_usdc(buyer_key, DEFAULT_TOPUP_USDC_STROOPS).await {
                Ok(tx_hash) => {
                    info!(
                        buyer_address = %g_addr,
                        setup_tx = %tx_hash,
                        "funded fresh Testnet demo buyer via Stellar Friendbot + Testnet USDC swap"
                    );
                    guard.funded = true;
                    guard.last_topup_check_spend = guard.successful_spends;
                    Ok(())
                }
                Err(err) => Err(format!(
                    "Failed to fund Testnet buyer {g_addr} ({err}). Fund this account using Stellar Friendbot (https://friendbot.stellar.org?addr={g_addr}) and the Stellar Testnet USDC faucet, or check outbound network connectivity."
                )),
            }
        }
        Ok(Some(acct)) => {
            let (has_trustline, usdc_stroops) = find_usdc_balance(&acct);
            if has_trustline && usdc_stroops >= MIN_USDC_BALANCE_STROOPS {
                info!(
                    buyer_address = %g_addr,
                    usdc_stroops,
                    "Testnet demo buyer already has sufficient USDC balance"
                );
                guard.funded = true;
                guard.last_topup_check_spend = guard.successful_spends;
                return Ok(());
            }

            // Account exists, but needs USDC trustline or top-up via Testnet DEX swap.
            match topup_existing_testnet_account_usdc(
                &http,
                buyer_key,
                &acct.sequence,
                !has_trustline,
                DEFAULT_TOPUP_USDC_STROOPS,
            )
            .await
            {
                Ok(tx_hash) => {
                    info!(
                        buyer_address = %g_addr,
                        topup_tx = %tx_hash,
                        "topped up existing Testnet demo buyer with 5.00 USDC"
                    );
                    guard.funded = true;
                    guard.last_topup_check_spend = guard.successful_spends;
                    Ok(())
                }
                Err(err) => {
                    // If the wallet still holds at least 0.01 USDC, allow continuing rather than blocking.
                    if has_trustline && usdc_stroops >= 100_000 {
                        warn!(
                            buyer_address = %g_addr,
                            usdc_stroops,
                            error = %err,
                            "USDC top-up failed, continuing with remaining Testnet USDC balance"
                        );
                        guard.funded = true;
                        guard.last_topup_check_spend = guard.successful_spends;
                        return Ok(());
                    }
                    Err(format!(
                        "Testnet buyer {g_addr} has insufficient Testnet USDC (balance={usdc_stroops} stroops) and automatic top-up failed ({err}). Please fund {g_addr} via Stellar Friendbot (https://friendbot.stellar.org) and the Testnet USDC faucet."
                    ))
                }
            }
        }
        Err(lookup_err) => {
            if needs_initial {
                // Fallback directly to Friendbot + USDC helper on initial lookup failure.
                match fund_testnet_account_with_usdc(buyer_key, DEFAULT_TOPUP_USDC_STROOPS).await {
                    Ok(tx_hash) => {
                        info!(
                            buyer_address = %g_addr,
                            setup_tx = %tx_hash,
                            "funded Testnet demo buyer via fallback Friendbot + USDC swap"
                        );
                        guard.funded = true;
                        guard.last_topup_check_spend = guard.successful_spends;
                        Ok(())
                    }
                    Err(fund_err) => Err(format!(
                        "Failed to verify or fund Testnet buyer {g_addr} (lookup: {lookup_err}; fund: {fund_err}). Please fund {g_addr} using Stellar Friendbot (https://friendbot.stellar.org) and the Testnet USDC faucet."
                    )),
                }
            } else {
                warn!(
                    buyer_address = %g_addr,
                    error = %lookup_err,
                    "periodic Horizon balance check failed; will retry on next run"
                );
                Ok(())
            }
        }
    }
}

pub async fn read_bounded_body(resp: &mut reqwest::Response) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| format!("failed reading HTTP response body: {err}"))?
    {
        if out.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
            return Err("HTTP response body exceeded 2 MiB limit".to_string());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub fn build_router(state: BuyerState) -> Router {
    // Internal-only demo signing service (no wildcard CORS).
    Router::new()
        .route("/healthz", get(healthz))
        .route("/run", post(run_demo))
        .route("/recover", post(recover_payment))
        .with_state(state)
}

async fn healthz(State(state): State<BuyerState>) -> impl IntoResponse {
    let funded = state.funded_flag.load(Ordering::Relaxed);
    (
        StatusCode::OK,
        Json(json!({
            "service": "encore-buyer",
            "status": "ok",
            "buyer_address": state.config.buyer_address(),
            "funded": funded
        })),
    )
}

async fn run_demo(State(state): State<BuyerState>, body_bytes: Bytes) -> Response<Body> {
    let req: RunRequest = if body_bytes.is_empty() {
        RunRequest::default()
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "invalid_request_body",
                        "message": "request body must be valid JSON"
                    })),
                )
                    .into_response();
            }
        }
    };

    let endpoint =
        match validate_allowed_endpoint(req.endpoint.as_deref().unwrap_or("/api/fee-stats").trim())
        {
            Ok(ep) => ep,
            Err(reason) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "invalid_endpoint",
                        "message": reason
                    })),
                )
                    .into_response();
            }
        };

    let mode = match validate_allowed_mode(req.mode.as_deref().unwrap_or("drop_reply").trim()) {
        Ok(m) => m,
        Err(reason) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_mode",
                    "message": reason
                })),
            )
                .into_response();
        }
    };

    if let Err(reason) = validate_demo_combination(endpoint, mode) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_mode_for_endpoint",
                "message": reason
            })),
        )
            .into_response();
    }
    let requested_payment_id = match req.payment_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => match validate_payment_id(raw) {
            Ok(id) => Some(id.to_string()),
            Err(reason) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "invalid_payment_id",
                        "message": reason
                    })),
                )
                    .into_response();
            }
        },
    };

    // Serialize /run calls so the single Testnet demo wallet never collides on sequence/state.
    let _run_guard = state.run_lock.lock().await;
    let started_at = Utc::now().to_rfc3339();

    // 422 reuse path: same Idempotency-Key + authorization, different body.
    // No funding, no second settlement, no recompute (seller checks the stored
    // request fingerprint before /verify).
    if mode == "body_mismatch"
        && let Some(want) = requested_payment_id.as_deref()
    {
        let stored = state.last_post.lock().await.clone();
        if let Some(stored) = stored.filter(|last| last.payment_id == want) {
            return run_body_mismatch_reuse(&state, stored, started_at).await;
        }
        // Caller explicitly asked to reuse a paid POST we no longer hold
        // (e.g. buyer restarted). Never silently charge a fresh payment.
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "payment_id_not_held",
                "payment_id": want,
                "do_not_repay": true,
                "message": "Demo buyer no longer holds that paid POST authorization; no new payment was made. Run POST /api/jobs again, then retry the 422 scenario."
            })),
        )
            .into_response();
    }
    let is_post = endpoint == POST_JOBS_ENDPOINT;
    let request_body = if is_post {
        Some(demo_post_body())
    } else {
        None
    };
    let request_body_bytes = request_body
        .as_ref()
        .map(|body| serde_json::to_vec(body).unwrap_or_default());

    // Step 1: Ensure Testnet demo wallet is funded with XLM + USDC.
    if let Err(err) = ensure_funded(&state.config.buyer_key, &state.wallet_state).await {
        warn!(error = %err, "demo buyer funding failed");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "buyer_funding_failed",
                "message": err
            })),
        )
            .into_response();
    }
    state.funded_flag.store(true, Ordering::Relaxed);

    // Step 2: Request unpaid resource to obtain live x402 PaymentRequirements (402).
    let target_url = format!("{}{}", state.config.seller_url, endpoint);
    let unpaid_builder = if is_post {
        state
            .http
            .post(&target_url)
            .header(CONTENT_TYPE, "application/json")
            .body(request_body_bytes.clone().unwrap_or_default())
    } else {
        state.http.get(&target_url)
    };
    let mut unpaid_resp = match unpaid_builder.send().await {
        Ok(resp) => resp,
        Err(err) => {
            warn!(error = %err, endpoint, "failed requesting 402 requirements from seller");
            return bad_gateway_json("seller_unreachable", "Failed to reach seller endpoint");
        }
    };
    let unpaid_status = unpaid_resp.status();
    let unpaid_bytes = match read_bounded_body(&mut unpaid_resp).await {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!(error = %err, "failed reading seller 402 body");
            return bad_gateway_json("seller_response_error", &err);
        }
    };
    if unpaid_status != reqwest::StatusCode::PAYMENT_REQUIRED {
        return bad_gateway_json(
            "unexpected_seller_status",
            &format!(
                "expected 402 Payment Required from seller, got HTTP {}",
                unpaid_status.as_u16()
            ),
        );
    }
    let payment_required: PaymentRequiredBody = match serde_json::from_slice(&unpaid_bytes) {
        Ok(parsed) => parsed,
        Err(err) => {
            warn!(error = %err, "failed parsing seller 402 JSON");
            return bad_gateway_json(
                "invalid_payment_required_payload",
                "Seller returned malformed 402 PaymentRequired JSON",
            );
        }
    };
    let Some(requirements) = payment_required.accepts.first().cloned() else {
        return bad_gateway_json(
            "empty_payment_requirements",
            "Seller 402 response did not include any accepts requirements",
        );
    };
    let resource = payment_required.resource;

    // Step 3: Fetch latest ledger and generate two distinct positive nonces.
    let latest_ledger = match state.rpc.get_latest_ledger().await {
        Ok(ledger) => ledger,
        Err(err) => {
            warn!(error = %err, "failed fetching latest Stellar Testnet ledger");
            return bad_gateway_json(
                "stellar_rpc_unavailable",
                "Failed to fetch latest ledger from Stellar Testnet RPC",
            );
        }
    };
    let expiration_ledger =
        compute_expiration_ledger(latest_ledger.sequence, requirements.max_timeout_seconds);
    let nonce_a = random_positive_nonce();
    let mut nonce_b = random_positive_nonce();
    while nonce_b == nonce_a {
        nonce_b = random_positive_nonce();
    }

    // Step 4: Build & sign Negative Control Order B first and send it.
    // Order A is signed only AFTER B completes, with a freshly fetched ledger:
    // the authorization window is ~12 ledgers (60s maxTimeout) and the seller
    // requires an expiry safety margin, so signing A up front and then spending
    // several seconds on B intermittently expired A before its preflight
    // (402 "authorization expires too soon", no receipt, UI polling in vain).
    let order_a_id = format!("demo-a-{}", Uuid::new_v4());
    let order_b_id = format!("demo-b-{}", Uuid::new_v4());

    let (payload_b, meta_b) = match build_signed_x402_order(
        &state.rpc,
        &state.config.buyer_key,
        &requirements,
        &resource,
        nonce_b,
        expiration_ledger,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            warn!(payment_id = %order_b_id, error = %err, "failed building signed Order B");
            return bad_gateway_json("order_b_signing_failed", &err);
        }
    };
    let b64_b = match serde_json::to_vec(&payload_b) {
        Ok(bytes) => BASE64_STANDARD.encode(bytes),
        Err(err) => {
            return internal_error_json(&format!("failed encoding Order B payload: {err}"));
        }
    };

    // Step 5: Send Order B first with x-encore-drop-settle-reply: skip-upstream
    // so Order B is verified, encrypted, and locked as unknown_do_not_repay WITHOUT ever settling.
    // body_mismatch mode has no twin: order_b in the response is the 422 attempt.
    let (mut status_b, mut body_b) = if mode == "body_mismatch" {
        (0u16, Value::Null)
    } else {
        match send_signed_order(
            &state.http,
            &target_url,
            &order_b_id,
            &b64_b,
            Some("skip-upstream"),
            request_body_bytes.as_deref(),
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                warn!(payment_id = %order_b_id, error = %err, "failed submitting Order B");
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "order_b_request_failed",
                        "payment_id": order_b_id,
                        "do_not_repay": true,
                        "message": err
                    })),
                )
                    .into_response();
            }
        }
    };

    // Step 6: Sign Order A against a fresh ledger, then send it (with
    // x-encore-drop-settle-reply: 1 when mode == "drop_reply"). If preflight
    // still rejects it as expiring too soon (402, no receipt, nothing settled),
    // re-sign once with a fresh authorization under the same payment_id.
    let drop_flag_a = if mode == "drop_reply" {
        Some("1")
    } else {
        None
    };
    let mut attempt = 0u8;
    let (status_a, body_a, meta_a, b64_a) = loop {
        attempt += 1;
        let fresh_ledger = match state.rpc.get_latest_ledger().await {
            Ok(ledger) => ledger.sequence,
            Err(err) => {
                warn!(error = %err, "failed fetching fresh Stellar Testnet ledger for Order A");
                return bad_gateway_json(
                    "stellar_rpc_unavailable",
                    "Failed to fetch latest ledger from Stellar Testnet RPC",
                );
            }
        };
        let fresh_expiration =
            compute_expiration_ledger(fresh_ledger, requirements.max_timeout_seconds);
        let nonce = if attempt == 1 {
            nonce_a
        } else {
            random_positive_nonce()
        };
        let (payload_a, meta_a) = match build_signed_x402_order(
            &state.rpc,
            &state.config.buyer_key,
            &requirements,
            &resource,
            nonce,
            fresh_expiration,
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                warn!(payment_id = %order_a_id, error = %err, "failed building signed Order A");
                return bad_gateway_json("order_a_signing_failed", &err);
            }
        };
        let b64_a = match serde_json::to_vec(&payload_a) {
            Ok(bytes) => BASE64_STANDARD.encode(bytes),
            Err(err) => {
                return internal_error_json(&format!("failed encoding Order A payload: {err}"));
            }
        };
        let (status_a, body_a) = match send_signed_order(
            &state.http,
            &target_url,
            &order_a_id,
            &b64_a,
            drop_flag_a,
            request_body_bytes.as_deref(),
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                warn!(
                    payment_id = %order_a_id,
                    error = %err,
                    "Order A transport error; returning payment_id so caller can poll/recover"
                );
                (
                    StatusCode::BAD_GATEWAY.as_u16(),
                    json!({
                        "status": "unknown_do_not_repay",
                        "payment_id": order_a_id,
                        "error": "order_a_transport_error",
                        "message": "Settlement status unknown — do not pay again. Connection to seller dropped during /settle; poll the receipt to recover."
                    }),
                )
            }
        };
        let expires_too_soon = status_a == 402
            && body_a
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|reason| reason.contains("expires too soon"));
        if expires_too_soon && attempt == 1 {
            warn!(
                payment_id = %order_a_id,
                "Order A authorization expired before preflight; re-signing once with fresh ledger"
            );
            continue;
        }
        break (status_a, body_a, meta_a, b64_a);
    };

    if status_a == 200 || status_a == 202 {
        let mut wallet = state.wallet_state.lock().await;
        wallet.successful_spends = wallet.successful_spends.saturating_add(1);
    }

    if is_post && (status_a == 200 || status_a == 202) {
        *state.last_post.lock().await = Some(LastPostDemo {
            payment_id: order_a_id.clone(),
            signature_b64: b64_a.clone(),
            request_body: request_body.clone().unwrap_or(Value::Null),
            seller_pay_to: requirements.pay_to.clone(),
            auth_nonce: meta_a.auth_nonce,
            auth_entry_fingerprint: meta_a.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: meta_a.auth_intent_fingerprint.clone(),
            signature_expiration_ledger: meta_a.signature_expiration_ledger,
            http_status: status_a,
            body: body_a.clone(),
        });
    }

    let mut body_mismatch: Option<Value> = None;
    if mode == "body_mismatch" {
        if status_a != 200 {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "post_job_not_paid",
                    "payment_id": order_a_id,
                    "http_status": status_a,
                    "do_not_repay": true,
                    "message": format!(
                        "paid POST /api/jobs must return 200 before the body-mismatch attempt, got HTTP {status_a}; authorization retained for retry after recovery"
                    )
                })),
            )
                .into_response();
        }
        let compute_before = fetch_receipt_compute_count(&state, &order_a_id).await;
        let mismatch_bytes = serde_json::to_vec(&demo_post_mismatch_body()).unwrap_or_default();
        let (mismatch_status, mismatch_body) = match send_signed_order(
            &state.http,
            &target_url,
            &order_a_id,
            &b64_a,
            None,
            Some(&mismatch_bytes),
        )
        .await
        {
            Ok(res) => res,
            Err(err) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "body_mismatch_request_failed",
                        "payment_id": order_a_id,
                        "do_not_repay": true,
                        "message": err
                    })),
                )
                    .into_response();
            }
        };
        let compute_after = fetch_receipt_compute_count(&state, &order_a_id).await;
        status_b = mismatch_status;
        body_b = mismatch_body.clone();
        body_mismatch = Some(json!({
            "http_status": mismatch_status,
            "error": mismatch_body.get("error").cloned().unwrap_or(Value::Null),
            "payment_id": order_a_id,
            "reused_paid_post": false,
            "original_body": request_body.clone().unwrap_or(Value::Null),
            "mismatched_body": demo_post_mismatch_body(),
            "compute_count_before": compute_before,
            "compute_count_after": compute_after,
            "zero_recompute": compute_before.is_some() && compute_before == compute_after,
            "response": mismatch_body,
        }));
    }

    info!(
        endpoint,
        mode,
        order_a_id = %order_a_id,
        order_a_status = status_a,
        order_b_id = %order_b_id,
        order_b_status = status_b,
        "completed demo buyer /run"
    );

    let response = RunResponse {
        started_at,
        endpoint: endpoint.to_string(),
        mode: mode.to_string(),
        buyer_address: state.config.buyer_address(),
        seller_pay_to: requirements.pay_to,
        amount_usdc: "0.01",
        order_a: OrderRunSummary {
            payment_id: order_a_id.clone(),
            auth_nonce: meta_a.auth_nonce,
            auth_entry_fingerprint: meta_a.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: meta_a.auth_intent_fingerprint.clone(),
            signature_expiration_ledger: meta_a.signature_expiration_ledger,
            http_status: status_a,
            body: body_a,
        },
        order_b: if mode == "body_mismatch" {
            OrderRunSummary {
                payment_id: order_a_id.clone(),
                auth_nonce: meta_a.auth_nonce,
                auth_entry_fingerprint: meta_a.auth_entry_fingerprint.clone(),
                auth_intent_fingerprint: meta_a.auth_intent_fingerprint.clone(),
                signature_expiration_ledger: meta_a.signature_expiration_ledger,
                http_status: status_b,
                body: body_b,
            }
        } else {
            OrderRunSummary {
                payment_id: order_b_id,
                auth_nonce: meta_b.auth_nonce,
                auth_entry_fingerprint: meta_b.auth_entry_fingerprint,
                auth_intent_fingerprint: meta_b.auth_intent_fingerprint,
                signature_expiration_ledger: meta_b.signature_expiration_ledger,
                http_status: status_b,
                body: body_b,
            }
        },
        execution_mode: if is_post {
            "settle_before_compute"
        } else {
            "compute_before_settle"
        },
        request_body,
        body_mismatch,
    };

    (StatusCode::OK, Json(response)).into_response()
}

async fn fetch_receipt_status(state: &BuyerState, payment_id: &str) -> Option<String> {
    let url = format!("{}/api/receipts/{}", state.config.seller_url, payment_id);
    let mut resp = state.http.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_bounded_body(&mut resp).await.ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

async fn fetch_receipt_compute_count(state: &BuyerState, payment_id: &str) -> Option<u64> {
    let url = format!("{}/api/receipts/{}", state.config.seller_url, payment_id);
    let mut resp = state.http.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = read_bounded_body(&mut resp).await.ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("compute_count").and_then(Value::as_u64)
}

async fn run_body_mismatch_reuse(
    state: &BuyerState,
    stored: LastPostDemo,
    started_at: String,
) -> Response<Body> {
    let target_url = format!("{}{}", state.config.seller_url, POST_JOBS_ENDPOINT);
    // A retained 202 authorization is only reusable once recovery marked it paid.
    match fetch_receipt_status(state, &stored.payment_id)
        .await
        .as_deref()
    {
        Some("paid") => {}
        other => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "post_job_not_paid_yet",
                    "payment_id": stored.payment_id,
                    "status": other,
                    "do_not_repay": true,
                    "message": "Retained POST receipt is not paid yet; recover it first, then retry the 422 scenario. No new payment was made."
                })),
            )
                .into_response();
        }
    }
    let compute_before = fetch_receipt_compute_count(state, &stored.payment_id).await;
    let mismatch_bytes = serde_json::to_vec(&demo_post_mismatch_body()).unwrap_or_default();
    let (mismatch_status, mismatch_body) = match send_signed_order(
        &state.http,
        &target_url,
        &stored.payment_id,
        &stored.signature_b64,
        None,
        Some(&mismatch_bytes),
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "body_mismatch_request_failed",
                    "payment_id": stored.payment_id,
                    "do_not_repay": true,
                    "message": err
                })),
            )
                .into_response();
        }
    };
    let compute_after = fetch_receipt_compute_count(state, &stored.payment_id).await;
    info!(
        payment_id = %stored.payment_id,
        mismatch_status,
        "completed demo buyer body-mismatch reuse (no second payment)"
    );
    let response = RunResponse {
        started_at,
        endpoint: POST_JOBS_ENDPOINT.to_string(),
        mode: "body_mismatch".to_string(),
        buyer_address: state.config.buyer_address(),
        seller_pay_to: stored.seller_pay_to.clone(),
        amount_usdc: "0.01",
        order_a: OrderRunSummary {
            payment_id: stored.payment_id.clone(),
            auth_nonce: stored.auth_nonce,
            auth_entry_fingerprint: stored.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: stored.auth_intent_fingerprint.clone(),
            signature_expiration_ledger: stored.signature_expiration_ledger,
            http_status: stored.http_status,
            body: stored.body.clone(),
        },
        order_b: OrderRunSummary {
            payment_id: stored.payment_id.clone(),
            auth_nonce: stored.auth_nonce,
            auth_entry_fingerprint: stored.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: stored.auth_intent_fingerprint.clone(),
            signature_expiration_ledger: stored.signature_expiration_ledger,
            http_status: mismatch_status,
            body: mismatch_body.clone(),
        },
        execution_mode: "settle_before_compute",
        request_body: Some(stored.request_body.clone()),
        body_mismatch: Some(json!({
            "http_status": mismatch_status,
            "error": mismatch_body.get("error").cloned().unwrap_or(Value::Null),
            "payment_id": stored.payment_id,
            "reused_paid_post": true,
            "original_body": stored.request_body,
            "mismatched_body": demo_post_mismatch_body(),
            "compute_count_before": compute_before,
            "compute_count_after": compute_after,
            "zero_recompute": compute_before.is_some() && compute_before == compute_after,
            "response": mismatch_body,
        })),
    };
    (StatusCode::OK, Json(response)).into_response()
}

async fn send_signed_order(
    http: &Client,
    target_url: &str,
    payment_id: &str,
    payment_signature_b64: &str,
    drop_header: Option<&str>,
    post_body: Option<&[u8]>,
) -> Result<(u16, Value), String> {
    let mut builder = match post_body {
        Some(body) => http
            .post(target_url)
            .header(CONTENT_TYPE, "application/json")
            .header(IDEMPOTENCY_KEY_HEADER, payment_id)
            .body(body.to_vec()),
        None => http.get(target_url),
    }
    .header(PAYMENT_ID_HEADER, payment_id)
    .header(PAYMENT_SIGNATURE_HEADER, payment_signature_b64);
    if let Some(flag) = drop_header {
        builder = builder.header(DROP_SETTLE_REPLY_HEADER, flag);
    }
    let mut resp = builder
        .send()
        .await
        .map_err(|err| format!("HTTP request to seller failed: {err}"))?;
    let status = resp.status().as_u16();
    let bytes = read_bounded_body(&mut resp).await?;
    let body = serde_json::from_slice::<Value>(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    Ok((status, body))
}

async fn recover_payment(
    State(state): State<BuyerState>,
    Json(req): Json<RecoverRequest>,
) -> Response<Body> {
    let payment_id = match validate_payment_id(&req.payment_id) {
        Ok(id) => id,
        Err(reason) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_payment_id",
                    "message": reason
                })),
            )
                .into_response();
        }
    };

    // 1. Request single-use ownership challenge from seller.
    let challenge_url = format!("{}/api/recovery/challenge", state.config.seller_url);
    let mut challenge_resp = match state
        .http
        .post(&challenge_url)
        .json(&json!({ "payment_id": payment_id }))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            warn!(payment_id, error = %err, "failed contacting seller /api/recovery/challenge");
            return bad_gateway_json(
                "seller_challenge_unreachable",
                "Failed to contact seller recovery challenge endpoint",
            );
        }
    };
    let challenge_status = challenge_resp.status();
    let challenge_bytes = match read_bounded_body(&mut challenge_resp).await {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!(payment_id, error = %err, "failed reading challenge body");
            return bad_gateway_json("seller_response_error", &err);
        }
    };
    if !challenge_status.is_success() {
        return forward_json_status_and_body(challenge_status, challenge_bytes);
    }

    let challenge_payload: RecoveryChallengeResponse =
        match serde_json::from_slice(&challenge_bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(payment_id, error = %err, "failed decoding recovery challenge JSON");
                return bad_gateway_json(
                    "invalid_challenge_response",
                    "Seller returned malformed recovery challenge JSON",
                );
            }
        };

    // 2. Sign OwnershipChallenge using the buyer's Ed25519 key (ownership proof — NOT a transfer).
    let ownership_challenge = OwnershipChallenge {
        challenge_nonce: challenge_payload.challenge_nonce.clone(),
        payment_id: challenge_payload.payment_id.clone(),
        payer_address: challenge_payload.payer_address.clone(),
        domain: challenge_payload.domain.clone(),
        expires_at_unix: challenge_payload.expires_at_unix,
    };
    let signature_b64 = sign_challenge(&ownership_challenge, &state.config.buyer_key);

    // 3. Submit ownership proof to POST /api/recovery/claim and forward seller status + JSON.
    let claim_url = format!("{}/api/recovery/claim", state.config.seller_url);
    let mut claim_resp = match state
        .http
        .post(&claim_url)
        .json(&json!({
            "payment_id": ownership_challenge.payment_id,
            "challenge_nonce": ownership_challenge.challenge_nonce,
            "signature_b64": signature_b64
        }))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            warn!(payment_id, error = %err, "failed contacting seller /api/recovery/claim");
            return bad_gateway_json(
                "seller_claim_unreachable",
                "Failed to contact seller recovery claim endpoint",
            );
        }
    };
    let claim_status = claim_resp.status();
    let claim_bytes = match read_bounded_body(&mut claim_resp).await {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!(payment_id, error = %err, "failed reading claim body");
            return bad_gateway_json("seller_response_error", &err);
        }
    };

    forward_json_status_and_body(claim_status, claim_bytes)
}

fn forward_json_status_and_body(status: reqwest::StatusCode, bytes: Vec<u8>) -> Response<Body> {
    let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = axum_status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

fn bad_gateway_json(error: &str, message: &str) -> Response<Body> {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": error,
            "message": message
        })),
    )
        .into_response()
}

fn internal_error_json(message: &str) -> Response<Body> {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "internal_server_error",
            "message": message
        })),
    )
        .into_response()
}

fn optional_env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use encore_receipt::verify_challenge_signature;
    use tokio::net::TcpListener;

    #[test]
    fn seller_url_validation_blocks_userinfo_and_ssrf() {
        assert_eq!(
            validate_seller_url("https://seller.encore402.dev/").unwrap(),
            "https://seller.encore402.dev"
        );
        assert_eq!(
            validate_seller_url("http://127.0.0.1:4020/").unwrap(),
            "http://127.0.0.1:4020"
        );
        assert_eq!(
            validate_seller_url("http://localhost:4020").unwrap(),
            "http://localhost:4020"
        );
        assert_eq!(
            validate_seller_url("http://seller:4020").unwrap(),
            "http://seller:4020"
        );

        // Userinfo SSRF bypasses, query/fragment smuggling, metadata IPs, non-http schemes
        assert!(validate_seller_url("http://localhost:4020@169.254.169.254").is_err());
        assert!(validate_seller_url("https://user:pass@seller.encore402.dev").is_err());
        assert!(validate_seller_url("https://seller.encore402.dev?next=evil").is_err());
        assert!(validate_seller_url("https://seller.encore402.dev#frag").is_err());
        assert!(validate_seller_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_seller_url("http://evil.example.com:4020").is_err());
        assert!(validate_seller_url("ftp://seller.encore402.dev").is_err());
        assert!(validate_seller_url("data:text/plain,hello").is_err());
    }

    #[test]
    fn stellar_rpc_url_validation_blocks_userinfo_and_ssrf() {
        assert_eq!(
            validate_stellar_rpc_url("https://soroban-testnet.stellar.org/").unwrap(),
            "https://soroban-testnet.stellar.org"
        );
        assert_eq!(
            validate_stellar_rpc_url("http://127.0.0.1:8000").unwrap(),
            "http://127.0.0.1:8000"
        );
        assert_eq!(
            validate_stellar_rpc_url("http://localhost:8000").unwrap(),
            "http://localhost:8000"
        );

        assert!(validate_stellar_rpc_url("http://seller:8000").is_err());
        assert!(validate_stellar_rpc_url("https://user:pass@soroban-testnet.stellar.org").is_err());
        assert!(validate_stellar_rpc_url("https://soroban-testnet.stellar.org?k=v").is_err());
        assert!(validate_stellar_rpc_url("https://soroban-testnet.stellar.org#x").is_err());
        assert!(validate_stellar_rpc_url("http://169.254.169.254").is_err());
        assert!(validate_stellar_rpc_url("mailto:test@example.com").is_err());
    }

    #[test]
    fn endpoint_and_mode_allowlists_reject_unknown_values() {
        assert_eq!(
            validate_allowed_endpoint("/api/fee-stats").unwrap(),
            "/api/fee-stats"
        );
        assert_eq!(
            validate_allowed_endpoint("/api/ledger-head").unwrap(),
            "/api/ledger-head"
        );
        assert_eq!(validate_allowed_endpoint("/api/jobs").unwrap(), "/api/jobs");
        assert!(validate_allowed_endpoint("/api/admin").is_err());
        assert!(validate_allowed_endpoint("/api/fee-stats?foo=bar").is_err());
        assert!(validate_allowed_endpoint("http://evil.com/api/fee-stats").is_err());
        assert!(validate_allowed_endpoint("").is_err());

        assert_eq!(validate_allowed_mode("drop_reply").unwrap(), "drop_reply");
        assert_eq!(validate_allowed_mode("normal").unwrap(), "normal");
        assert_eq!(
            validate_allowed_mode("body_mismatch").unwrap(),
            "body_mismatch"
        );
        assert!(validate_demo_combination("/api/jobs", "body_mismatch").is_ok());
        assert!(validate_demo_combination("/api/fee-stats", "body_mismatch").is_err());
        assert!(validate_demo_combination("/api/jobs", "drop_reply").is_ok());
        assert_ne!(demo_post_body(), demo_post_mismatch_body());
        assert!(validate_allowed_mode("skip-upstream").is_err());
        assert!(validate_allowed_mode("").is_err());
    }

    #[test]
    fn payment_id_validation_rejects_empty_long_whitespace_and_control() {
        assert_eq!(validate_payment_id("demo-a-123").unwrap(), "demo-a-123");
        assert_eq!(validate_payment_id(&"a".repeat(128)).unwrap().len(), 128);

        assert!(validate_payment_id("").is_err());
        assert!(validate_payment_id(&"a".repeat(129)).is_err());
        assert!(validate_payment_id("demo a").is_err());
        assert!(validate_payment_id(" demo-a").is_err());
        assert!(validate_payment_id("demo-a\n").is_err());
        assert!(validate_payment_id("demo-a\x00").is_err());
    }

    #[test]
    fn buyer_config_debug_redacts_secret_key() {
        let key = SigningKey::from_bytes(&[42u8; 32]);
        let secret_bytes_repr = format!("{:?}", key.to_bytes());
        let cfg = BuyerConfig {
            bind_addr: DEFAULT_BUYER_BIND_ADDR.to_string(),
            seller_url: DEFAULT_SELLER_URL.to_string(),
            stellar_rpc_url: DEFAULT_TESTNET_RPC_URL.to_string(),
            buyer_key: key,
        };
        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(&secret_bytes_repr));
    }

    #[test]
    fn usdc_balance_decimal_parsing_is_exact() {
        assert_eq!(
            parse_stellar_balance_to_stroops("0.5000000"),
            Some(5_000_000)
        );
        assert_eq!(parse_stellar_balance_to_stroops("0.01"), Some(100_000));
        assert_eq!(
            parse_stellar_balance_to_stroops("12.3456789"),
            Some(123_456_789)
        );
        assert_eq!(parse_stellar_balance_to_stroops("0"), Some(0));
        assert_eq!(parse_stellar_balance_to_stroops("-1.0"), None);
        assert_eq!(parse_stellar_balance_to_stroops("abc"), None);
    }

    #[tokio::test]
    async fn router_validates_inputs_and_signs_recovery_challenge() {
        let buyer_key = SigningKey::from_bytes(&[77u8; 32]);
        let buyer_addr = signing_key_to_g_address(&buyer_key);
        let expected_payer = buyer_addr.clone();
        let challenge_expires_at = Utc::now().timestamp() + 120;

        // Mock seller server verifying Ed25519 challenge-response recovery flow.
        let mock_seller = Router::new()
            .route(
                "/api/recovery/challenge",
                post({
                    let payer = expected_payer.clone();
                    move |Json(req): Json<Value>| {
                        let payer = payer.clone();
                        async move {
                            let pid = req["payment_id"].as_str().unwrap_or_default().to_string();
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "challenge_nonce": "nonce-test-001",
                                    "payment_id": pid,
                                    "payer_address": payer,
                                    "domain": "encore402.local",
                                    "expires_at_unix": challenge_expires_at,
                                    "canonical_message": "mock"
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/api/recovery/claim",
                post(move |Json(req): Json<Value>| {
                    let payer = expected_payer.clone();
                    async move {
                        let pid = req["payment_id"].as_str().unwrap_or_default().to_string();
                        if pid.starts_with("demo-b-") {
                            return (
                                StatusCode::CONFLICT,
                                Json(json!({
                                    "status": "unknown_do_not_repay",
                                    "message": "locked"
                                })),
                            );
                        }
                        let challenge = OwnershipChallenge {
                            challenge_nonce: req["challenge_nonce"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                            payment_id: pid.clone(),
                            payer_address: payer,
                            domain: "encore402.local".to_string(),
                            expires_at_unix: challenge_expires_at,
                        };
                        let sig = req["signature_b64"].as_str().unwrap_or_default();
                        verify_challenge_signature(&challenge, sig, Utc::now().timestamp())
                            .expect("POST /recover must produce valid Ed25519 ownership proof");
                        (
                            StatusCode::OK,
                            Json(json!({
                                "payment_id": pid,
                                "status": "paid",
                                "digest_verified": true,
                                "compute_count": 1,
                                "recovery_count": 1,
                                "payload": { "ok": true }
                            })),
                        )
                    }
                }),
            );

        let seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let seller_addr = seller_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(seller_listener, mock_seller).await;
        });

        let cfg = BuyerConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            seller_url: format!("http://{seller_addr}"),
            stellar_rpc_url: DEFAULT_TESTNET_RPC_URL.to_string(),
            buyer_key: buyer_key.clone(),
        };
        let state = BuyerState::from_config(cfg).unwrap();
        let app = build_router(state);

        let buyer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let buyer_listen_addr = buyer_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(buyer_listener, app).await;
        });

        let client = Client::new();
        let base = format!("http://{buyer_listen_addr}");

        // 1. /healthz
        let hz: Value = client
            .get(format!("{base}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hz["service"], "encore-buyer");
        assert_eq!(hz["status"], "ok");
        assert_eq!(hz["buyer_address"], buyer_addr);
        assert_eq!(hz["funded"], false);

        // 2. /run rejects disallowed endpoint and mode
        let bad_ep = client
            .post(format!("{base}/run"))
            .json(&json!({ "endpoint": "/api/secret", "mode": "drop_reply" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_ep.status(), reqwest::StatusCode::BAD_REQUEST);

        let bad_mode = client
            .post(format!("{base}/run"))
            .json(&json!({ "endpoint": "/api/fee-stats", "mode": "invalid" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_mode.status(), reqwest::StatusCode::BAD_REQUEST);

        // 3. /recover rejects invalid payment_id
        let bad_pid = client
            .post(format!("{base}/recover"))
            .json(&json!({ "payment_id": "has whitespace" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_pid.status(), reqwest::StatusCode::BAD_REQUEST);

        // 4. /recover forwards 200 OK for paid Order A
        let ok_rec = client
            .post(format!("{base}/recover"))
            .json(&json!({ "payment_id": "demo-a-test" }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_rec.status(), reqwest::StatusCode::OK);
        let ok_body: Value = ok_rec.json().await.unwrap();
        assert_eq!(ok_body["status"], "paid");
        assert_eq!(ok_body["digest_verified"], true);

        // 5. /recover forwards 409 Conflict for locked Order B
        let locked_rec = client
            .post(format!("{base}/recover"))
            .json(&json!({ "payment_id": "demo-b-test" }))
            .send()
            .await
            .unwrap();
        assert_eq!(locked_rec.status(), reqwest::StatusCode::CONFLICT);

        // Verify direct signature verification helper compatibility
        let sample_challenge = OwnershipChallenge {
            challenge_nonce: "nonce-test-001".to_string(),
            payment_id: "demo-a-test".to_string(),
            payer_address: buyer_addr,
            domain: "encore402.local".to_string(),
            expires_at_unix: Utc::now().timestamp() + 120,
        };
        let sig = sign_challenge(&sample_challenge, &buyer_key);
        verify_challenge_signature(&sample_challenge, &sig, Utc::now().timestamp()).unwrap();
    }
}
