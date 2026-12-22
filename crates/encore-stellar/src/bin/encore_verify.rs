use std::fs;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use encore_stellar::reconcile::evaluate_candidate_match;
use encore_stellar::xdr_auth::{decode_transaction_envelope, extract_exact_transfer};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, PendingAuthExpectation, ReconcileOutcome, ReconcileReport,
    STELLAR_TESTNET_NETWORK, STELLAR_TESTNET_USDC_SAC, StellarRpcClient,
};

const POST_EVIDENCE_SCHEMA_VERSION: u32 = 1;
const POST_ENDPOINT: &str = "/api/jobs";
const POST_PAID_CASE: &str = "post_paid_200_deterministic_replay_identical";
const POST_MISMATCH_CASE: &str = "post_body_mismatch_422_zero_recompute";
const POST_RECOVERY_CASE: &str = "post_order_a_b_recover_then_locked";

#[derive(Debug, Deserialize)]
struct EvidenceManifest {
    schema_version: u32,
    network: String,
    usdc_sac_contract: String,
    amount_stroops: String,
    payer: String,
    recipient: String,
    order_a_expectation: PendingAuthExpectation,
    order_a_reconcile: ReconcileReport,
    order_b_negative_control_expectation: PendingAuthExpectation,
}

#[derive(Debug, Serialize)]
struct VerificationReport {
    schema_version: u32,
    network: String,
    rpc_url: String,
    contract_id: String,
    tx_hash: String,
    ledger: u32,
    payer: String,
    recipient: String,
    amount_stroops: String,
    is_fee_bump: bool,
    order_a_verified: bool,
    order_b_rejected: bool,
    order_b_rejection_reason: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct PostEvidenceFile {
    schema_version: u32,
    network: String,
    rpc_url: String,
    endpoint: String,
    started_at: String,
    finished_at: String,
    buyer_address: String,
    total_cases: usize,
    passed_cases: usize,
    all_passed: bool,
    cases: Vec<PostEvidenceCase>,
}

#[derive(Debug, Deserialize)]
struct PostEvidenceCase {
    case: String,
    payment_id: String,
    passed: bool,
    http_statuses: Vec<u16>,
    details: Value,
    error: Option<String>,
}

fn print_usage() {
    println!("Usage: encore_verify [--manifest <path>] [--post-evidence <path>] [--report <path>]");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut manifest_path: Option<String> = None;
    let mut post_evidence_path: Option<String> = None;
    let mut report_path: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            "--manifest" => {
                i += 1;
                manifest_path = Some(args.get(i).ok_or("--manifest requires a path")?.clone());
            }
            "--post-evidence" => {
                i += 1;
                post_evidence_path = Some(
                    args.get(i)
                        .ok_or("--post-evidence requires a path")?
                        .clone(),
                );
            }
            "--report" => {
                i += 1;
                report_path = Some(args.get(i).ok_or("--report requires a path")?.clone());
            }
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
        i += 1;
    }
    if manifest_path.is_none() && post_evidence_path.is_none() {
        manifest_path = Some("evidence/manifest.json".to_string());
    }

    let rpc_url =
        std::env::var("STELLAR_RPC_URL").unwrap_or_else(|_| DEFAULT_TESTNET_RPC_URL.to_string());
    let rpc = StellarRpcClient::new(rpc_url.clone())?;

    let manifest = match &manifest_path {
        Some(path) => Some(load_manifest(path)?),
        None => None,
    };
    if let Some(manifest) = &manifest {
        verify_manifest(&rpc, &rpc_url, manifest, report_path.as_deref()).await?;
    }
    if let Some(path) = &post_evidence_path {
        verify_post_evidence(&rpc, path, manifest.as_ref()).await?;
    }

    Ok(())
}

fn load_manifest(path: &str) -> Result<EvidenceManifest, Box<dyn std::error::Error>> {
    let raw = fs::read_to_string(path)?;
    let manifest: EvidenceManifest = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;

    // Strictly validate manifest header invariants against Stellar Testnet USDC SAC.
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported manifest schema_version {} (expected 1)",
            manifest.schema_version
        )
        .into());
    }
    if manifest.network != STELLAR_TESTNET_NETWORK {
        return Err(format!(
            "manifest network '{}' does not match expected '{STELLAR_TESTNET_NETWORK}'",
            manifest.network
        )
        .into());
    }
    if manifest.usdc_sac_contract != STELLAR_TESTNET_USDC_SAC {
        return Err(format!(
            "manifest contract '{}' does not match official Testnet USDC SAC '{STELLAR_TESTNET_USDC_SAC}'",
            manifest.usdc_sac_contract
        )
        .into());
    }
    let manifest_amount: i128 = manifest.amount_stroops.parse()?;
    if manifest.order_a_expectation.contract_id != STELLAR_TESTNET_USDC_SAC
        || manifest.order_a_expectation.payer != manifest.payer
        || manifest.order_a_expectation.recipient != manifest.recipient
        || manifest.order_a_expectation.amount != manifest_amount
    {
        return Err(
            "manifest top-level fields do not match order_a_expectation (tampered manifest)".into(),
        );
    }

    // Verify Negative Control B truly shares identical contract, payer, recipient, and amount with A.
    let exp_a = &manifest.order_a_expectation;
    let exp_b = &manifest.order_b_negative_control_expectation;
    if exp_b.contract_id != exp_a.contract_id
        || exp_b.payer != exp_a.payer
        || exp_b.recipient != exp_a.recipient
        || exp_b.amount != exp_a.amount
    {
        return Err(
            "invalid negative control B: must have identical contract, payer, recipient, and amount as Order A"
                .into(),
        );
    }
    if exp_b.nonce == exp_a.nonce || exp_b.auth_entry_fingerprint == exp_a.auth_entry_fingerprint {
        return Err(
            "invalid negative control B: must have a distinct Soroban auth nonce and fingerprint"
                .into(),
        );
    }
    Ok(manifest)
}

async fn verify_manifest(
    rpc: &StellarRpcClient,
    rpc_url: &str,
    manifest: &EvidenceManifest,
    report_path: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let exp_a = &manifest.order_a_expectation;
    let exp_b = &manifest.order_b_negative_control_expectation;

    let tx_hash = match &manifest.order_a_reconcile.outcome {
        ReconcileOutcome::Matched { tx_hash, .. } => tx_hash.clone(),
        other => {
            return Err(format!("manifest Order A is not Matched: {other:?}").into());
        }
    };

    let tx = rpc.get_transaction(&tx_hash).await?;
    if tx.status != "SUCCESS" {
        return Err(format!(
            "on-chain tx {tx_hash} status is '{}' (expected SUCCESS)",
            tx.status
        )
        .into());
    }
    let ledger = tx
        .ledger
        .ok_or("getTransaction response missing on-chain ledger sequence")?;
    let env_b64 = tx
        .envelope_xdr
        .as_deref()
        .ok_or("getTransaction response missing envelopeXdr")?;
    let envelope = decode_transaction_envelope(env_b64)?;
    let observed = extract_exact_transfer(&envelope)?;

    evaluate_candidate_match(exp_a, &observed)
        .map_err(|reason| format!("Order A verification failed against live RPC: {reason}"))?;

    let order_b_rejection_reason = match evaluate_candidate_match(exp_b, &observed) {
        Ok(()) => {
            return Err(
                "SECURITY FAILURE: Negative Control Order B matched Order A on-chain tx!".into(),
            );
        }
        Err(reason) => {
            if !(reason.contains("nonce mismatch") || reason.contains("fingerprint mismatch")) {
                return Err(format!(
                    "Negative Control B rejected for unexpected reason (expected nonce/fingerprint mismatch): {reason}"
                )
                .into());
            }
            reason
        }
    };

    let report = VerificationReport {
        schema_version: manifest.schema_version,
        network: manifest.network.clone(),
        rpc_url: rpc_url.to_string(),
        contract_id: observed.contract_id.clone(),
        tx_hash: tx_hash.clone(),
        ledger,
        payer: observed.from.clone(),
        recipient: observed.to.clone(),
        amount_stroops: observed.amount.to_string(),
        is_fee_bump: observed.is_fee_bump,
        order_a_verified: true,
        order_b_rejected: true,
        order_b_rejection_reason: order_b_rejection_reason.clone(),
        status: "PASSED".to_string(),
    };

    // Display verified on-chain transfer details (bound to observed envelope, not untrusted manifest strings).
    println!("Encore402 Independent Stellar RPC Evidence Verifier");
    println!("  Status   : PASSED");
    println!("  Network  : {}", manifest.network);
    println!("  Contract : {}", observed.contract_id);
    println!("  Tx Hash  : {tx_hash}");
    println!("  Ledger   : {ledger} (fee_bump={})", observed.is_fee_bump);
    println!("  Payer    : {}", observed.from);
    println!("  Recipient: {} ({} stroops)", observed.to, observed.amount);
    println!("  Order A  : VERIFIED (exact Soroban auth entry XDR fingerprint & nonce match)");
    println!("  Order B  : REJECTED ({order_b_rejection_reason})");

    if let Some(out) = report_path {
        fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }

    Ok(())
}

fn find_case<'a>(
    evidence: &'a PostEvidenceFile,
    name: &str,
) -> Result<&'a PostEvidenceCase, Box<dyn std::error::Error>> {
    evidence
        .cases
        .iter()
        .find(|c| c.case == name)
        .ok_or_else(|| format!("POST evidence missing case '{name}'").into())
}

fn field_str<'a>(
    value: &'a Value,
    field: &str,
    ctx: &str,
) -> Result<&'a str, Box<dyn std::error::Error>> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{ctx}: missing string field '{field}'").into())
}

fn field_u64(value: &Value, field: &str, ctx: &str) -> Result<u64, Box<dyn std::error::Error>> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{ctx}: missing unsigned integer field '{field}'").into())
}

fn field_i64(value: &Value, field: &str, ctx: &str) -> Result<i64, Box<dyn std::error::Error>> {
    value
        .get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{ctx}: missing integer field '{field}'").into())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn status_history(receipt: &Value, ctx: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let entries = receipt
        .get("status_history")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{ctx}: receipt missing status_history array"))?;
    let mut statuses = Vec::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        let status = entry
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx}: status_history[{idx}] missing status"))?;
        let at = entry
            .get("at")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx}: status_history[{idx}] missing at timestamp"))?;
        if at.is_empty() {
            return Err(format!("{ctx}: status_history[{idx}] has an empty at timestamp").into());
        }
        statuses.push(status.to_string());
    }
    Ok(statuses)
}

fn settlement_expectation(
    case: &PostEvidenceCase,
) -> Result<PendingAuthExpectation, Box<dyn std::error::Error>> {
    let value = case
        .details
        .get("settlement_expectation")
        .ok_or_else(|| format!("case '{}' missing settlement_expectation", case.case))?;
    let expectation: PendingAuthExpectation = serde_json::from_value(value.clone())
        .map_err(|err| format!("case '{}' invalid settlement_expectation: {err}", case.case))?;
    if !is_sha256_hex(&expectation.auth_entry_fingerprint) {
        return Err(format!(
            "case '{}' settlement_expectation has invalid auth_entry_fingerprint",
            case.case
        )
        .into());
    }
    if !is_sha256_hex(&expectation.auth_intent_fingerprint) {
        return Err(format!(
            "case '{}' settlement_expectation has invalid auth_intent_fingerprint",
            case.case
        )
        .into());
    }
    Ok(expectation)
}

fn validate_receipt_against_expectation(
    label: &str,
    receipt: &Value,
    expectation: &PendingAuthExpectation,
    manifest: Option<&EvidenceManifest>,
) -> Result<(), Box<dyn std::error::Error>> {
    if expectation.contract_id != STELLAR_TESTNET_USDC_SAC {
        return Err(format!(
            "{label}: settlement contract '{}' does not match official Testnet USDC SAC '{STELLAR_TESTNET_USDC_SAC}'",
            expectation.contract_id
        )
        .into());
    }
    if let Some(manifest) = manifest {
        if expectation.contract_id != manifest.usdc_sac_contract {
            return Err(format!(
                "{label}: settlement contract '{}' does not match manifest contract '{}'",
                expectation.contract_id, manifest.usdc_sac_contract
            )
            .into());
        }
        if expectation.recipient != manifest.recipient {
            return Err(format!(
                "{label}: settlement recipient '{}' does not match manifest recipient '{}'",
                expectation.recipient, manifest.recipient
            )
            .into());
        }
        let manifest_amount: i128 = manifest.amount_stroops.parse()?;
        if expectation.amount != manifest_amount {
            return Err(format!(
                "{label}: settlement amount {} does not match manifest amount {}",
                expectation.amount, manifest.amount_stroops
            )
            .into());
        }
    }

    let ctx = format!("{label} receipt");
    if field_str(receipt, "status", &ctx)? != "paid" {
        return Err(format!("{ctx}: status is not 'paid'").into());
    }
    if field_str(receipt, "payer", &ctx)? != expectation.payer {
        return Err(format!("{ctx}: payer does not match settlement expectation").into());
    }
    if field_str(receipt, "recipient", &ctx)? != expectation.recipient {
        return Err(format!("{ctx}: recipient does not match settlement expectation").into());
    }
    if field_str(receipt, "asset_contract", &ctx)? != expectation.contract_id {
        return Err(format!("{ctx}: asset_contract does not match settlement expectation").into());
    }
    if i128::from(field_i64(receipt, "amount_stroops", &ctx)?) != expectation.amount {
        return Err(format!("{ctx}: amount_stroops does not match settlement expectation").into());
    }
    if field_i64(receipt, "auth_nonce", &ctx)? != expectation.nonce {
        return Err(format!("{ctx}: auth_nonce does not match settlement expectation").into());
    }
    if field_u64(receipt, "signature_expiration_ledger", &ctx)?
        != u64::from(expectation.signature_expiration_ledger)
    {
        return Err(format!(
            "{ctx}: signature_expiration_ledger does not match settlement expectation"
        )
        .into());
    }
    if field_u64(receipt, "start_ledger", &ctx)? != u64::from(expectation.start_ledger) {
        return Err(format!("{ctx}: start_ledger does not match settlement expectation").into());
    }
    Ok(())
}

async fn verify_post_settlement_on_chain(
    rpc: &StellarRpcClient,
    label: &str,
    tx_hash: &str,
    expectation: &PendingAuthExpectation,
    expected_ledger: u64,
) -> Result<u32, Box<dyn std::error::Error>> {
    if !is_sha256_hex(tx_hash) {
        return Err(format!("{label}: invalid settled_tx_hash '{tx_hash}'").into());
    }
    let tx = rpc.get_transaction(tx_hash).await?;
    if tx.status != "SUCCESS" {
        return Err(format!(
            "{label}: on-chain tx {tx_hash} status is '{}' (expected SUCCESS)",
            tx.status
        )
        .into());
    }
    let ledger = tx
        .ledger
        .ok_or_else(|| format!("{label}: getTransaction response missing on-chain ledger"))?;
    let env_b64 = tx
        .envelope_xdr
        .as_deref()
        .ok_or_else(|| format!("{label}: getTransaction response missing envelopeXdr"))?;
    let envelope = decode_transaction_envelope(env_b64)?;
    let observed = extract_exact_transfer(&envelope)?;
    if !observed.is_fee_bump {
        return Err(
            format!("{label}: settled tx {tx_hash} is not a fee-bump x402 exact transfer").into(),
        );
    }
    evaluate_candidate_match(expectation, &observed).map_err(|reason| {
        format!("{label}: on-chain x402 exact transfer does not match evidence: {reason}")
    })?;
    if observed.auth_intent_fingerprint != expectation.auth_intent_fingerprint {
        return Err(
            format!("{label}: on-chain auth_intent_fingerprint does not match evidence").into(),
        );
    }
    if u64::from(ledger) != expected_ledger {
        return Err(format!(
            "{label}: on-chain ledger {ledger} does not match evidence settled_ledger {expected_ledger}"
        )
        .into());
    }
    Ok(ledger)
}

async fn verify_post_evidence(
    rpc: &StellarRpcClient,
    path: &str,
    manifest: Option<&EvidenceManifest>,
) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read_to_string(path)?;
    let evidence: PostEvidenceFile = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;

    if evidence.schema_version != POST_EVIDENCE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported POST evidence schema_version {} (expected {POST_EVIDENCE_SCHEMA_VERSION})",
            evidence.schema_version
        )
        .into());
    }
    if evidence.network != STELLAR_TESTNET_NETWORK {
        return Err(format!(
            "POST evidence network '{}' does not match expected '{STELLAR_TESTNET_NETWORK}'",
            evidence.network
        )
        .into());
    }
    if evidence.endpoint != POST_ENDPOINT {
        return Err(format!(
            "POST evidence endpoint '{}' does not match expected '{POST_ENDPOINT}'",
            evidence.endpoint
        )
        .into());
    }
    if evidence.rpc_url != DEFAULT_TESTNET_RPC_URL {
        return Err(format!(
            "POST evidence rpc_url '{}' does not match the public Stellar Testnet RPC '{DEFAULT_TESTNET_RPC_URL}'",
            evidence.rpc_url
        )
        .into());
    }
    if evidence.started_at.is_empty() || evidence.finished_at.is_empty() {
        return Err("POST evidence missing started_at/finished_at timestamps".into());
    }
    if evidence.buyer_address.is_empty() {
        return Err("POST evidence missing buyer_address".into());
    }
    if !evidence.all_passed
        || evidence.passed_cases != evidence.total_cases
        || evidence.total_cases != evidence.cases.len()
    {
        return Err(format!(
            "POST evidence is not a complete passing run ({}/{} cases, all_passed={})",
            evidence.passed_cases, evidence.total_cases, evidence.all_passed
        )
        .into());
    }
    for case in &evidence.cases {
        if !case.passed {
            return Err(format!(
                "POST evidence case '{}' did not pass: {:?}",
                case.case, case.error
            )
            .into());
        }
    }

    // Order A: normal paid POST /api/jobs (deterministic 200 + byte-identical replay).
    let paid = find_case(&evidence, POST_PAID_CASE)?;
    let paid_receipt = paid
        .details
        .get("receipt")
        .ok_or("POST paid case missing receipt details")?;
    let paid_ctx = "POST paid case";
    if paid.payment_id.is_empty() {
        return Err(format!("{paid_ctx}: missing payment_id").into());
    }
    if field_str(paid_receipt, "payment_id", paid_ctx)? != paid.payment_id {
        return Err(format!("{paid_ctx}: receipt payment_id mismatch").into());
    }
    if field_u64(paid_receipt, "compute_count", paid_ctx)? != 1 {
        return Err(format!("{paid_ctx}: receipt compute_count != 1").into());
    }
    if field_u64(paid_receipt, "recovery_count", paid_ctx)? != 0 {
        return Err(format!("{paid_ctx}: receipt recovery_count != 0").into());
    }
    let paid_history = status_history(paid_receipt, paid_ctx)?;
    if paid_history.as_slice() != ["pending_settle", "paid_pending_execution", "paid"] {
        return Err(format!(
            "{paid_ctx}: status_history must be pending_settle -> paid_pending_execution -> paid, got {paid_history:?}"
        )
        .into());
    }
    let paid_tx = field_str(paid_receipt, "settled_tx_hash", paid_ctx)?.to_string();
    if field_mismatch(&paid.details, "settled_tx_hash", &paid_tx) {
        return Err(
            format!("{paid_ctx}: details.settled_tx_hash != receipt settled_tx_hash").into(),
        );
    }
    let paid_ledger = field_u64(paid_receipt, "settled_ledger", paid_ctx)?;
    let paid_payload_sha = field_str(paid_receipt, "payload_sha256", paid_ctx)?.to_string();
    if !is_sha256_hex(&paid_payload_sha) {
        return Err(format!("{paid_ctx}: receipt payload_sha256 is not a valid sha256").into());
    }
    let paid_payload_header = field_str(&paid.details, "payload_sha256", paid_ctx)?;
    if paid_payload_header != paid_payload_sha {
        return Err(format!("{paid_ctx}: details.payload_sha256 != receipt payload_sha256").into());
    }
    let paid_expectation = settlement_expectation(paid)?;
    if field_str(&paid.details, "auth_entry_fingerprint", paid_ctx)?
        != paid_expectation.auth_entry_fingerprint
    {
        return Err(format!(
            "{paid_ctx}: details.auth_entry_fingerprint != settlement_expectation"
        )
        .into());
    }
    if field_i64(&paid.details, "auth_nonce", paid_ctx)? != paid_expectation.nonce {
        return Err(format!("{paid_ctx}: details.auth_nonce != settlement_expectation").into());
    }
    validate_receipt_against_expectation(paid_ctx, paid_receipt, &paid_expectation, manifest)?;
    let paid_chain_ledger =
        verify_post_settlement_on_chain(rpc, paid_ctx, &paid_tx, &paid_expectation, paid_ledger)
            .await?;

    // 422 idempotency_key_reuse body mismatch: zero recompute, same settled tx & payload as the original.
    let mismatch = find_case(&evidence, POST_MISMATCH_CASE)?;
    let mismatch_ctx = "POST 422 mismatch case";
    if mismatch.http_statuses != [422] {
        return Err(format!(
            "{mismatch_ctx}: expected a single HTTP 422 response, got {:?}",
            mismatch.http_statuses
        )
        .into());
    }
    if mismatch.payment_id != paid.payment_id {
        return Err(
            format!("{mismatch_ctx}: payment_id does not match the original paid case").into(),
        );
    }
    if field_u64(&mismatch.details, "status", mismatch_ctx)? != 422 {
        return Err(format!("{mismatch_ctx}: details.status != 422").into());
    }
    if field_str(&mismatch.details, "error_field", mismatch_ctx)? != "idempotency_key_reuse" {
        return Err(format!("{mismatch_ctx}: error_field != idempotency_key_reuse").into());
    }
    let mismatch_receipt = mismatch
        .details
        .get("receipt")
        .ok_or("POST 422 mismatch case missing receipt details")?;
    if field_str(mismatch_receipt, "status", mismatch_ctx)? != "paid" {
        return Err(format!("{mismatch_ctx}: receipt status must remain 'paid'").into());
    }
    if field_u64(mismatch_receipt, "compute_count", mismatch_ctx)? != 1 {
        return Err(
            format!("{mismatch_ctx}: receipt compute_count != 1 (recompute happened)").into(),
        );
    }
    if field_u64(mismatch_receipt, "recovery_count", mismatch_ctx)? != 0 {
        return Err(format!("{mismatch_ctx}: receipt recovery_count != 0").into());
    }
    if field_str(mismatch_receipt, "settled_tx_hash", mismatch_ctx)? != paid_tx {
        return Err(
            format!("{mismatch_ctx}: receipt settled_tx_hash changed from original").into(),
        );
    }
    if field_u64(mismatch_receipt, "settled_ledger", mismatch_ctx)? != paid_ledger {
        return Err(format!("{mismatch_ctx}: receipt settled_ledger changed from original").into());
    }
    if field_str(mismatch_receipt, "payload_sha256", mismatch_ctx)? != paid_payload_sha {
        return Err(format!("{mismatch_ctx}: receipt payload_sha256 changed from original").into());
    }
    if field_i64(mismatch_receipt, "auth_nonce", mismatch_ctx)? != paid_expectation.nonce {
        return Err(format!("{mismatch_ctx}: receipt auth_nonce changed from original").into());
    }
    let original_fp = field_str(
        &mismatch.details,
        "stored_request_fingerprint",
        mismatch_ctx,
    )?;
    let rejected_fp = field_str(&mismatch.details, "new_request_fingerprint", mismatch_ctx)?;
    if !is_sha256_hex(rejected_fp) || rejected_fp == original_fp {
        return Err(format!(
            "{mismatch_ctx}: new_request_fingerprint must be a distinct valid sha256"
        )
        .into());
    }

    // Dropped-settle recovery: 202 unknown_do_not_repay -> paid_pending_execution -> paid.
    let recovery = find_case(&evidence, POST_RECOVERY_CASE)?;
    let recovery_ctx = "POST recovery case";
    if recovery.payment_id.is_empty() || recovery.payment_id == paid.payment_id {
        return Err(format!("{recovery_ctx}: payment_id must be a distinct non-empty id").into());
    }
    if recovery.http_statuses.first() != Some(&202) {
        return Err(format!(
            "{recovery_ctx}: dropped-settle POST must start with HTTP 202, got {:?}",
            recovery.http_statuses
        )
        .into());
    }
    if field_str(&recovery.details, "drop_status_field", recovery_ctx)? != "unknown_do_not_repay" {
        return Err(
            format!("{recovery_ctx}: 202 drop_status_field != unknown_do_not_repay").into(),
        );
    }
    if field_u64(&recovery.details, "claim1_status", recovery_ctx)? != 200 {
        return Err(format!("{recovery_ctx}: claim #1 status != 200").into());
    }
    if field_u64(&recovery.details, "claim2_status", recovery_ctx)? != 200 {
        return Err(format!("{recovery_ctx}: claim #2 status != 200").into());
    }
    if recovery
        .details
        .get("claim1_digest_verified")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!("{recovery_ctx}: claim #1 digest_verified != true").into());
    }
    let recovery_receipt = recovery
        .details
        .get("final_receipt")
        .ok_or("POST recovery case missing final_receipt details")?;
    let recovery_history = status_history(recovery_receipt, recovery_ctx)?;
    let expected_history = [
        "pending_settle",
        "unknown_do_not_repay",
        "paid_pending_execution",
        "paid",
    ];
    if recovery_history.as_slice() != expected_history {
        return Err(format!(
            "{recovery_ctx}: status_history must be pending_settle -> unknown_do_not_repay -> paid_pending_execution -> paid, got {recovery_history:?}"
        )
        .into());
    }
    if field_u64(recovery_receipt, "compute_count", recovery_ctx)? != 1 {
        return Err(format!("{recovery_ctx}: receipt compute_count != 1").into());
    }
    if field_u64(recovery_receipt, "recovery_count", recovery_ctx)? < 1 {
        return Err(format!(
            "{recovery_ctx}: receipt recovery_count < 1 (no recovery claims recorded)"
        )
        .into());
    }
    let recovery_tx = field_str(recovery_receipt, "settled_tx_hash", recovery_ctx)?.to_string();
    if recovery_tx == paid_tx {
        return Err(format!("{recovery_ctx}: settled tx must differ from the paid case tx").into());
    }
    if field_str(&recovery.details, "settled_tx_hash", recovery_ctx)? != recovery_tx {
        return Err(
            format!("{recovery_ctx}: details.settled_tx_hash != receipt settled_tx_hash").into(),
        );
    }
    let recovery_ledger = field_u64(recovery_receipt, "settled_ledger", recovery_ctx)?;
    if field_u64(&recovery.details, "settled_ledger", recovery_ctx)? != recovery_ledger {
        return Err(
            format!("{recovery_ctx}: details.settled_ledger != receipt settled_ledger").into(),
        );
    }
    let recovery_payload_sha = field_str(recovery_receipt, "payload_sha256", recovery_ctx)?;
    if !is_sha256_hex(recovery_payload_sha) {
        return Err(format!("{recovery_ctx}: receipt payload_sha256 is not a valid sha256").into());
    }
    if field_str(&recovery.details, "expected_payload_sha256", recovery_ctx)?
        != recovery_payload_sha
    {
        return Err(
            format!("{recovery_ctx}: receipt payload_sha256 != expected_payload_sha256").into(),
        );
    }
    let recovery_expectation = settlement_expectation(recovery)?;
    if field_str(&recovery.details, "auth_entry_fingerprint", recovery_ctx)?
        != recovery_expectation.auth_entry_fingerprint
    {
        return Err(format!(
            "{recovery_ctx}: details.auth_entry_fingerprint != settlement_expectation"
        )
        .into());
    }
    if field_i64(&recovery.details, "auth_nonce", recovery_ctx)? != recovery_expectation.nonce {
        return Err(format!("{recovery_ctx}: details.auth_nonce != settlement_expectation").into());
    }
    validate_receipt_against_expectation(
        recovery_ctx,
        recovery_receipt,
        &recovery_expectation,
        manifest,
    )?;
    let recovery_chain_ledger = verify_post_settlement_on_chain(
        rpc,
        recovery_ctx,
        &recovery_tx,
        &recovery_expectation,
        recovery_ledger,
    )
    .await?;

    println!("Encore402 Independent POST /api/jobs Evidence Verifier");
    println!("  Status        : PASSED");
    println!("  Network       : {}", evidence.network);
    println!(
        "  Evidence      : {path} ({}/{} cases)",
        evidence.passed_cases, evidence.total_cases
    );
    println!("  Buyer         : {}", evidence.buyer_address);
    println!("  Paid case tx  : {paid_tx}");
    println!(
        "    on-chain    : SUCCESS ledger {paid_chain_ledger} (fee_bump=true, x402 exact transfer; auth fingerprint & nonce match)"
    );
    println!("    transitions : {}", paid_history.join(" -> "));
    println!(
        "  422 reuse     : REJECTED idempotency_key_reuse (compute_count=1, settled tx & payload sha unchanged)"
    );
    println!("  Recovery tx   : {recovery_tx}");
    println!(
        "    on-chain    : SUCCESS ledger {recovery_chain_ledger} (fee_bump=true, x402 exact transfer; auth fingerprint & nonce match)"
    );
    println!("    transitions : {}", recovery_history.join(" -> "));
    println!("    recovery    : compute_count=1, claim #1 digest verified, settled once");

    Ok(())
}

fn field_mismatch(details: &Value, field: &str, expected: &str) -> bool {
    details.get(field).and_then(Value::as_str) != Some(expected)
}
