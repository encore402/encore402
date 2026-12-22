use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use encore_stellar::reconcile::evaluate_candidate_match;
use encore_stellar::xdr_auth::{
    VerifiedTransferAuth, decode_transaction_envelope, extract_exact_transfer,
};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, PendingAuthExpectation, ReconcileOutcome, ReconcileReport,
    STELLAR_TESTNET_NETWORK, STELLAR_TESTNET_USDC_SAC, StellarRpcClient,
};

const POST_EVIDENCE_SCHEMA_VERSION: u32 = 1;
const POST_ENDPOINT: &str = "/api/jobs";
const POST_PROBE_CASE: &str = "post_probe_405_and_402_extension";
const POST_PAID_CASE: &str = "post_paid_200_deterministic_replay_identical";
const POST_MISMATCH_CASE: &str = "post_body_mismatch_422_zero_recompute";
const POST_RECOVERY_CASE: &str = "post_order_a_b_recover_then_locked";
const POST_CONCURRENT_CASE: &str = "post_concurrent_duplicate_single_settlement";
const POST_EXPECTED_CASES: [&str; 5] = [
    POST_PROBE_CASE,
    POST_PAID_CASE,
    POST_MISMATCH_CASE,
    POST_RECOVERY_CASE,
    POST_CONCURRENT_CASE,
];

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

#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    help: bool,
    manifest_path: Option<String>,
    post_evidence_path: Option<String>,
    report_path: Option<String>,
}

fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut parsed = CliArgs::default();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                parsed.help = true;
                return Ok(parsed);
            }
            "--manifest" => {
                i += 1;
                parsed.manifest_path = Some(
                    args.get(i)
                        .ok_or_else(|| "--manifest requires a path".to_string())?
                        .clone(),
                );
            }
            "--post-evidence" => {
                i += 1;
                parsed.post_evidence_path = Some(
                    args.get(i)
                        .ok_or_else(|| "--post-evidence requires a path".to_string())?
                        .clone(),
                );
            }
            "--report" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--report requires a path".to_string())?
                    .clone();
                validate_report_path(&value)?;
                parsed.report_path = Some(value);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    if parsed.manifest_path.is_none() && parsed.post_evidence_path.is_none() {
        parsed.manifest_path = Some("evidence/manifest.json".to_string());
    }
    if parsed.report_path.is_some() && parsed.manifest_path.is_none() {
        return Err(
            "--report requires --manifest: POST-evidence-only runs do not write a report"
                .to_string(),
        );
    }
    Ok(parsed)
}

fn validate_report_path(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("--report path is empty".to_string());
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(format!(
            "--report path '{path}' must be relative to the current working directory"
        ));
    }
    let mut relative = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => relative.push(part),
            _ => {
                return Err(format!(
                    "--report path '{path}' must not contain '..' or root components"
                ));
            }
        }
    }
    if relative.as_os_str().is_empty() {
        return Err("--report path is empty".to_string());
    }
    if relative.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return Err(format!("--report path '{path}' must end in .json"));
    }
    Ok(relative)
}

fn validate_rpc_endpoint(actual: &str, expected: &str) -> Result<(), String> {
    if actual.trim_end_matches('/') != expected.trim_end_matches('/') {
        return Err(format!(
            "configured RPC endpoint '{actual}' does not match the public Stellar Testnet RPC '{expected}'"
        ));
    }
    Ok(())
}

fn check_report_path_safe(base: &Path, relative: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let target = base.join(relative);
    let mut current = base.to_path_buf();
    let mut missing_ancestor = false;
    for component in relative.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if missing_ancestor {
                    return Err(format!(
                        "--report path '{}' has existing component '{}' below a missing parent",
                        relative.display(),
                        current.display()
                    )
                    .into());
                }
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "--report path '{}' must not traverse or target a symlink ('{}')",
                        relative.display(),
                        current.display()
                    )
                    .into());
                }
                if current == target && !meta.is_file() {
                    return Err(format!(
                        "--report path '{}' already exists and is not a regular file",
                        relative.display()
                    )
                    .into());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing_ancestor = true;
            }
            Err(err) => {
                return Err(format!(
                    "--report path '{}' cannot be inspected: {err}",
                    relative.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let parsed = parse_args(&args)?;
    if parsed.help {
        print_usage();
        return Ok(());
    }
    let manifest_path = parsed.manifest_path;
    let post_evidence_path = parsed.post_evidence_path;
    let report_path = parsed.report_path;

    let rpc_url =
        std::env::var("STELLAR_RPC_URL").unwrap_or_else(|_| DEFAULT_TESTNET_RPC_URL.to_string());
    validate_rpc_endpoint(&rpc_url, DEFAULT_TESTNET_RPC_URL)?;
    let rpc = StellarRpcClient::new(rpc_url.clone())?;

    let manifest = match &manifest_path {
        Some(path) => Some(load_manifest(path)?),
        None => None,
    };
    if let Some(manifest) = &manifest {
        verify_manifest(&rpc, &rpc_url, manifest, report_path.as_deref()).await?;
    }
    if let Some(path) = &post_evidence_path {
        verify_post_evidence(&rpc, &rpc_url, path, manifest.as_ref()).await?;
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
    validate_rpc_endpoint(rpc_url, DEFAULT_TESTNET_RPC_URL)?;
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
        let relative = validate_report_path(out)?;
        let cwd = std::env::current_dir()?;
        check_report_path_safe(&cwd, &relative)?;
        fs::write(&relative, serde_json::to_string_pretty(&report)?)?;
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

struct OnChainSettlement {
    ledger: u32,
    observed: VerifiedTransferAuth,
}

async fn fetch_onchain_settlement(
    rpc: &StellarRpcClient,
    label: &str,
    tx_hash: &str,
) -> Result<OnChainSettlement, Box<dyn std::error::Error>> {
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
    Ok(OnChainSettlement { ledger, observed })
}

async fn verify_post_settlement_on_chain(
    rpc: &StellarRpcClient,
    label: &str,
    tx_hash: &str,
    expectation: &PendingAuthExpectation,
    expected_ledger: u64,
) -> Result<u32, Box<dyn std::error::Error>> {
    let settlement = fetch_onchain_settlement(rpc, label, tx_hash).await?;
    evaluate_candidate_match(expectation, &settlement.observed).map_err(|reason| {
        format!("{label}: on-chain x402 exact transfer does not match evidence: {reason}")
    })?;
    if settlement.observed.auth_intent_fingerprint != expectation.auth_intent_fingerprint {
        return Err(
            format!("{label}: on-chain auth_intent_fingerprint does not match evidence").into(),
        );
    }
    if u64::from(settlement.ledger) != expected_ledger {
        return Err(format!(
            "{label}: on-chain ledger {} does not match evidence settled_ledger {expected_ledger}",
            settlement.ledger
        )
        .into());
    }
    Ok(settlement.ledger)
}

fn validate_concurrent_fallback_anchor(
    receipt: &Value,
    ctx: &str,
    paid_expectation: &PendingAuthExpectation,
    recovery_expectation: &PendingAuthExpectation,
    buyer_address: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let payer = field_str(receipt, "payer", ctx)?;
    let recipient = field_str(receipt, "recipient", ctx)?;
    let contract = field_str(receipt, "asset_contract", ctx)?;
    let amount = i128::from(field_i64(receipt, "amount_stroops", ctx)?);
    let nonce = field_i64(receipt, "auth_nonce", ctx)?;
    let expiry = field_u64(receipt, "signature_expiration_ledger", ctx)?;
    if contract != STELLAR_TESTNET_USDC_SAC {
        return Err(format!(
            "{ctx}: receipt asset_contract '{contract}' does not match official Testnet USDC SAC '{STELLAR_TESTNET_USDC_SAC}'"
        )
        .into());
    }
    if payer.is_empty()
        || payer != buyer_address
        || payer != paid_expectation.payer
        || payer != recovery_expectation.payer
    {
        return Err(format!(
            "{ctx}: receipt payer '{payer}' does not match the verified buyer address and paid/recovery expectations"
        )
        .into());
    }
    if contract != paid_expectation.contract_id || contract != recovery_expectation.contract_id {
        return Err(format!(
            "{ctx}: receipt asset_contract '{contract}' does not match the paid/recovery settlement contract"
        )
        .into());
    }
    if recipient != paid_expectation.recipient || recipient != recovery_expectation.recipient {
        return Err(format!(
            "{ctx}: receipt recipient '{recipient}' does not match the paid/recovery expectations"
        )
        .into());
    }
    if amount != paid_expectation.amount || amount != recovery_expectation.amount {
        return Err(format!(
            "{ctx}: receipt amount {amount} does not match the paid/recovery expectations"
        )
        .into());
    }
    if nonce == paid_expectation.nonce || nonce == recovery_expectation.nonce {
        return Err(format!(
            "{ctx}: concurrent duplicate auth nonce {nonce} must differ from the paid and recovery order nonces"
        )
        .into());
    }
    if expiry > u64::from(u32::MAX) {
        return Err(format!("{ctx}: receipt signature_expiration_ledger out of range").into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn verify_concurrent_settlement_on_chain(
    rpc: &StellarRpcClient,
    case: &PostEvidenceCase,
    receipt: &Value,
    tx_hash: &str,
    manifest: Option<&EvidenceManifest>,
    paid_expectation: &PendingAuthExpectation,
    recovery_expectation: &PendingAuthExpectation,
    buyer_address: &str,
) -> Result<u32, Box<dyn std::error::Error>> {
    let ctx = "POST concurrent duplicate case";
    if case
        .details
        .get("settlement_expectation")
        .is_some_and(|value| !value.is_null())
    {
        let expectation = settlement_expectation(case)?;
        if field_str(&case.details, "auth_entry_fingerprint", ctx)?
            != expectation.auth_entry_fingerprint
        {
            return Err(
                format!("{ctx}: details.auth_entry_fingerprint != settlement_expectation").into(),
            );
        }
        if field_i64(&case.details, "auth_nonce", ctx)? != expectation.nonce {
            return Err(format!("{ctx}: details.auth_nonce != settlement_expectation").into());
        }
        validate_receipt_against_expectation(ctx, receipt, &expectation, manifest)?;
        let ledger = field_u64(receipt, "settled_ledger", ctx)?;
        if let Some(details_ledger) = case
            .details
            .get("settled_ledger")
            .filter(|value| !value.is_null())
            && details_ledger.as_u64() != Some(ledger)
        {
            return Err(format!("{ctx}: details.settled_ledger != receipt settled_ledger").into());
        }
        return verify_post_settlement_on_chain(rpc, ctx, tx_hash, &expectation, ledger).await;
    }

    // Auth fingerprints were not recorded for this case: verify the exact transfer
    // decoded from the settled tx, anchoring payer/recipient/contract/amount to
    // the independently validated buyer address and paid/recovery expectations
    // instead of trusting the receipt's own fields.
    validate_concurrent_fallback_anchor(
        receipt,
        ctx,
        paid_expectation,
        recovery_expectation,
        buyer_address,
    )?;
    let payer = field_str(receipt, "payer", ctx)?;
    let recipient = field_str(receipt, "recipient", ctx)?;
    let contract = field_str(receipt, "asset_contract", ctx)?;
    let amount = i128::from(field_i64(receipt, "amount_stroops", ctx)?);
    let nonce = field_i64(receipt, "auth_nonce", ctx)?;
    let expiry = field_u64(receipt, "signature_expiration_ledger", ctx)?;
    let ledger = field_u64(receipt, "settled_ledger", ctx)?;
    if let Some(manifest) = manifest {
        if contract != manifest.usdc_sac_contract {
            return Err(format!(
                "{ctx}: receipt asset_contract '{contract}' does not match manifest contract '{}'",
                manifest.usdc_sac_contract
            )
            .into());
        }
        if recipient != manifest.recipient {
            return Err(format!(
                "{ctx}: receipt recipient '{recipient}' does not match manifest recipient '{}'",
                manifest.recipient
            )
            .into());
        }
        let manifest_amount: i128 = manifest.amount_stroops.parse()?;
        if amount != manifest_amount {
            return Err(format!(
                "{ctx}: receipt amount {amount} does not match manifest amount {}",
                manifest.amount_stroops
            )
            .into());
        }
    }
    if let Some(details_ledger) = case
        .details
        .get("settled_ledger")
        .filter(|value| !value.is_null())
        && details_ledger.as_u64() != Some(ledger)
    {
        return Err(format!("{ctx}: details.settled_ledger != receipt settled_ledger").into());
    }
    if let Some(details_nonce) = case
        .details
        .get("auth_nonce")
        .filter(|value| !value.is_null())
        && details_nonce.as_i64() != Some(nonce)
    {
        return Err(format!("{ctx}: details.auth_nonce != receipt auth_nonce").into());
    }
    let settlement = fetch_onchain_settlement(rpc, ctx, tx_hash).await?;
    let observed = &settlement.observed;
    if observed.contract_id != contract {
        return Err(
            format!("{ctx}: on-chain contract does not match receipt asset_contract").into(),
        );
    }
    if observed.from != payer {
        return Err(format!("{ctx}: on-chain payer does not match receipt payer").into());
    }
    if observed.to != recipient {
        return Err(format!("{ctx}: on-chain recipient does not match receipt recipient").into());
    }
    if observed.amount != amount {
        return Err(format!("{ctx}: on-chain amount does not match receipt amount_stroops").into());
    }
    if observed.nonce != nonce {
        return Err(format!("{ctx}: on-chain auth nonce does not match receipt auth_nonce").into());
    }
    if u64::from(observed.signature_expiration_ledger) != expiry {
        return Err(
            format!("{ctx}: on-chain signature_expiration_ledger does not match receipt").into(),
        );
    }
    if u64::from(settlement.ledger) != ledger {
        return Err(format!(
            "{ctx}: on-chain ledger {} does not match receipt settled_ledger {ledger}",
            settlement.ledger
        )
        .into());
    }
    if let Some(recorded) = case
        .details
        .get("auth_entry_fingerprint")
        .and_then(Value::as_str)
        && recorded != observed.auth_entry_fingerprint
    {
        return Err(format!(
            "{ctx}: on-chain auth_entry_fingerprint does not match recorded evidence"
        )
        .into());
    }
    if let Some(recorded) = case
        .details
        .get("auth_intent_fingerprint")
        .and_then(Value::as_str)
        && recorded != observed.auth_intent_fingerprint
    {
        return Err(format!(
            "{ctx}: on-chain auth_intent_fingerprint does not match recorded evidence"
        )
        .into());
    }
    Ok(settlement.ledger)
}

async fn verify_post_evidence(
    rpc: &StellarRpcClient,
    rpc_url: &str,
    path: &str,
    manifest: Option<&EvidenceManifest>,
) -> Result<(), Box<dyn std::error::Error>> {
    validate_rpc_endpoint(rpc_url, DEFAULT_TESTNET_RPC_URL)?;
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
    if evidence.rpc_url != DEFAULT_TESTNET_RPC_URL || evidence.rpc_url != rpc_url {
        return Err(format!(
            "POST evidence rpc_url '{}' does not match the public Stellar Testnet RPC '{DEFAULT_TESTNET_RPC_URL}' used for verification ('{rpc_url}')",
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
    validate_case_set(&evidence)?;
    validate_probe_case(find_case(&evidence, POST_PROBE_CASE)?)?;

    // Order A: normal paid POST /api/jobs (deterministic 200 + byte-identical replay).
    let paid = find_case(&evidence, POST_PAID_CASE)?;
    let paid_receipt = paid
        .details
        .get("receipt")
        .ok_or("POST paid case missing receipt details")?;
    let paid_ctx = "POST paid case";
    validate_paid_http_outcomes(paid)?;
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
    validate_buyer_address(
        &evidence.buyer_address,
        &paid_expectation,
        paid_receipt,
        paid_ctx,
    )?;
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
    validate_order_b_case(recovery, recovery_ctx, &evidence.buyer_address)?;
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
    let recovery_receipt = recovery
        .details
        .get("final_receipt")
        .filter(|value| !value.is_null())
        .ok_or("POST recovery case missing final_receipt details")?;
    validate_recovery_payload_digest(&recovery.details, recovery_receipt, recovery_ctx)?;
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
    let recovery_expectation = settlement_expectation(recovery)?;
    validate_buyer_address(
        &evidence.buyer_address,
        &recovery_expectation,
        recovery_receipt,
        recovery_ctx,
    )?;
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

    let concurrent = find_case(&evidence, POST_CONCURRENT_CASE)?;
    validate_concurrent_duplicate_case(
        concurrent,
        &paid.payment_id,
        &recovery.payment_id,
        &paid_tx,
        &recovery_tx,
        &evidence.buyer_address,
    )?;
    let concurrent_receipt = concurrent
        .details
        .get("final_receipt")
        .filter(|value| !value.is_null())
        .ok_or("POST concurrent duplicate case missing final_receipt details")?;
    let concurrent_tx = field_str(
        concurrent_receipt,
        "settled_tx_hash",
        "POST concurrent duplicate case",
    )?
    .to_string();
    let concurrent_chain_ledger = verify_concurrent_settlement_on_chain(
        rpc,
        concurrent,
        concurrent_receipt,
        &concurrent_tx,
        manifest,
        &paid_expectation,
        &recovery_expectation,
        &evidence.buyer_address,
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
    println!("  Duplicate tx  : {concurrent_tx}");
    println!(
        "    on-chain    : SUCCESS ledger {concurrent_chain_ledger} (fee_bump=true, x402 exact transfer; single settlement, receipt validated)"
    );
    println!(
        "    transitions : pending_settle -> paid_pending_execution -> paid (compute_count=1)"
    );

    Ok(())
}

fn field_mismatch(details: &Value, field: &str, expected: &str) -> bool {
    details.get(field).and_then(Value::as_str) != Some(expected)
}

fn validate_case_set(evidence: &PostEvidenceFile) -> Result<(), Box<dyn std::error::Error>> {
    if evidence.cases.len() != POST_EXPECTED_CASES.len() {
        return Err(format!(
            "POST evidence must contain exactly {} cases {POST_EXPECTED_CASES:?}, found {}",
            POST_EXPECTED_CASES.len(),
            evidence.cases.len()
        )
        .into());
    }
    for expected in POST_EXPECTED_CASES {
        let count = evidence.cases.iter().filter(|c| c.case == expected).count();
        if count != 1 {
            return Err(format!(
                "POST evidence must contain case '{expected}' exactly once, found {count}"
            )
            .into());
        }
    }
    Ok(())
}

fn validate_probe_case(case: &PostEvidenceCase) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = "POST probe case";
    if case.http_statuses != [405, 402] {
        return Err(format!(
            "{ctx}: expected HTTP statuses [405, 402] (GET probe then 402 POST), got {:?}",
            case.http_statuses
        )
        .into());
    }
    if field_u64(&case.details, "get_status", ctx)? != 405 {
        return Err(format!("{ctx}: get_status != 405").into());
    }
    if field_u64(&case.details, "post_probe_status", ctx)? != 402 {
        return Err(format!("{ctx}: post_probe_status != 402").into());
    }
    let extension = case
        .details
        .get("idempotency_extension")
        .filter(|value| !value.is_null())
        .ok_or("POST probe case missing idempotency_extension details")?;
    if field_str(extension, "profile", ctx)? != "stellar-x402-idempotency-v1" {
        return Err(format!("{ctx}: idempotency_extension.profile mismatch").into());
    }
    if field_str(extension, "executionMode", ctx)? != "settle_before_compute" {
        return Err(format!("{ctx}: idempotency_extension.executionMode mismatch").into());
    }
    if extension
        .get("settlementsSingleFlight")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!("{ctx}: settlementsSingleFlight != true").into());
    }
    if extension
        .get("recoveryWithoutHash")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!("{ctx}: recoveryWithoutHash != true").into());
    }
    Ok(())
}

fn validate_paid_http_outcomes(case: &PostEvidenceCase) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = "POST paid case";
    if case.http_statuses != [200, 200] {
        return Err(format!(
            "{ctx}: expected HTTP statuses [200, 200] for the paid POST and its replay, got {:?}",
            case.http_statuses
        )
        .into());
    }
    if field_u64(&case.details, "first_status", ctx)? != 200 {
        return Err(format!("{ctx}: first_status != 200").into());
    }
    if field_u64(&case.details, "replay_status", ctx)? != 200 {
        return Err(format!("{ctx}: replay_status != 200").into());
    }
    if field_str(&case.details, "replay_header", ctx)? != "true" {
        return Err(format!("{ctx}: replay_header != \"true\"").into());
    }
    Ok(())
}

fn validate_buyer_address(
    buyer_address: &str,
    expectation: &PendingAuthExpectation,
    receipt: &Value,
    ctx: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if buyer_address.is_empty() {
        return Err(format!("{ctx}: evidence buyer_address is empty").into());
    }
    if expectation.payer != buyer_address {
        return Err(format!(
            "{ctx}: settlement_expectation payer '{}' != evidence buyer_address '{buyer_address}'",
            expectation.payer
        )
        .into());
    }
    if field_str(receipt, "payer", ctx)? != buyer_address {
        return Err(format!("{ctx}: receipt payer != evidence buyer_address").into());
    }
    Ok(())
}

fn validate_order_b_case(
    case: &PostEvidenceCase,
    ctx: &str,
    buyer_address: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if field_u64(&case.details, "replay_status", ctx)? != 200 {
        return Err(format!("{ctx}: Order A replay_status != 200").into());
    }
    if field_str(&case.details, "replay_header", ctx)? != "true" {
        return Err(format!("{ctx}: Order A replay_header != \"true\"").into());
    }
    if field_u64(&case.details, "order_b_post_status", ctx)? != 202 {
        return Err(format!("{ctx}: order_b_post_status != 202").into());
    }
    if field_u64(&case.details, "order_b_claim_status", ctx)? != 409 {
        return Err(format!("{ctx}: order_b_claim_status != 409").into());
    }
    if case.http_statuses.last() != Some(&409) {
        return Err(format!(
            "{ctx}: final Order B claim must be HTTP 409, got {:?}",
            case.http_statuses
        )
        .into());
    }
    let order_b_ctx = format!("{ctx} Order B");
    let order_b_receipt = case
        .details
        .get("order_b_receipt")
        .filter(|value| !value.is_null())
        .ok_or("POST recovery case missing order_b_receipt details")?;
    if buyer_address.is_empty()
        || field_str(order_b_receipt, "payer", &order_b_ctx)? != buyer_address
    {
        return Err(format!("{order_b_ctx}: receipt payer != evidence buyer_address").into());
    }
    let order_b_status = field_str(order_b_receipt, "status", &order_b_ctx)?;
    if order_b_status.is_empty() || order_b_status == "paid" {
        return Err(format!(
            "{order_b_ctx}: receipt must remain unpaid, got status '{order_b_status}'"
        )
        .into());
    }
    if !matches!(
        order_b_receipt.get("settled_tx_hash"),
        None | Some(Value::Null)
    ) {
        return Err(format!("{order_b_ctx}: receipt must have no settled_tx_hash").into());
    }
    if field_u64(order_b_receipt, "compute_count", &order_b_ctx)? != 0 {
        return Err(format!("{order_b_ctx}: receipt compute_count != 0").into());
    }
    let order_b_payment_id = case
        .details
        .get("order_b_payment_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or("POST recovery case missing order_b_payment_id")?;
    if order_b_payment_id == case.payment_id {
        return Err(
            format!("{ctx}: order_b_payment_id must differ from the recovery payment_id").into(),
        );
    }
    if field_str(order_b_receipt, "payment_id", &order_b_ctx)? != order_b_payment_id {
        return Err(format!("{order_b_ctx}: receipt payment_id mismatch").into());
    }
    let order_b_history = status_history(order_b_receipt, &order_b_ctx)?;
    if order_b_history.as_slice() != ["pending_settle", "unknown_do_not_repay"] {
        return Err(format!(
            "{order_b_ctx}: status_history must be pending_settle -> unknown_do_not_repay, got {order_b_history:?}"
        )
        .into());
    }
    Ok(())
}

fn validate_recovery_payload_digest(
    details: &Value,
    receipt: &Value,
    ctx: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if details
        .get("claim1_digest_verified")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!("{ctx}: claim #1 digest_verified != true").into());
    }
    if field_u64(details, "claim1_status", ctx)? != 200 {
        return Err(format!("{ctx}: claim1_status != 200").into());
    }
    if field_u64(details, "claim2_status", ctx)? != 200 {
        return Err(format!("{ctx}: claim2_status != 200").into());
    }
    if field_u64(details, "claim1_recovery_count", ctx)? != 1 {
        return Err(format!("{ctx}: claim1_recovery_count != 1").into());
    }
    if field_u64(details, "claim2_recovery_count", ctx)? != 2 {
        return Err(format!("{ctx}: claim2_recovery_count != 2").into());
    }
    let expected = field_str(details, "expected_payload_sha256", ctx)?;
    if !is_sha256_hex(expected) {
        return Err(format!("{ctx}: expected_payload_sha256 is not a valid sha256").into());
    }
    let details_sha = field_str(details, "payload_sha256", ctx)?;
    if !is_sha256_hex(details_sha) {
        return Err(format!("{ctx}: details.payload_sha256 is not a valid sha256").into());
    }
    if details_sha != expected {
        return Err(format!("{ctx}: details.payload_sha256 != expected_payload_sha256").into());
    }
    let receipt_sha = field_str(receipt, "payload_sha256", ctx)?;
    if !is_sha256_hex(receipt_sha) {
        return Err(format!("{ctx}: final_receipt payload_sha256 is not a valid sha256").into());
    }
    if receipt_sha != expected {
        return Err(
            format!("{ctx}: final_receipt payload_sha256 != expected_payload_sha256").into(),
        );
    }
    Ok(())
}

fn validate_concurrent_duplicate_case(
    case: &PostEvidenceCase,
    paid_payment_id: &str,
    recovery_payment_id: &str,
    paid_tx: &str,
    recovery_tx: &str,
    buyer_address: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = "POST concurrent duplicate case";
    if case.payment_id.is_empty()
        || case.payment_id == paid_payment_id
        || case.payment_id == recovery_payment_id
    {
        return Err(format!("{ctx}: payment_id must be a distinct non-empty id").into());
    }
    if case.http_statuses.len() != 2 {
        return Err(format!(
            "{ctx}: expected exactly 2 responses, got {:?}",
            case.http_statuses
        )
        .into());
    }
    let mut sorted = case.http_statuses.clone();
    sorted.sort_unstable();
    if sorted != [200, 202] && sorted != [200, 409] {
        return Err(format!(
            "{ctx}: expected one 200 and one 202/409 duplicate response (any order), got {:?}",
            case.http_statuses
        )
        .into());
    }
    let r0 = field_u64(&case.details, "r0_status", ctx)?;
    let r1 = field_u64(&case.details, "r1_status", ctx)?;
    if r0 != u64::from(case.http_statuses[0]) || r1 != u64::from(case.http_statuses[1]) {
        return Err(format!(
            "{ctx}: r0_status/r1_status ({r0}/{r1}) do not match http_statuses {:?}",
            case.http_statuses
        )
        .into());
    }
    let duplicate_idx = if case.http_statuses[0] == 200 { 1 } else { 0 };
    if case.http_statuses[duplicate_idx] == 409
        && field_str(&case.details, &format!("r{duplicate_idx}_error"), ctx)?
            != "reservation_in_flight"
    {
        return Err(format!(
            "{ctx}: 409 duplicate response must carry error reservation_in_flight"
        )
        .into());
    }
    let receipt = case
        .details
        .get("final_receipt")
        .filter(|value| !value.is_null())
        .ok_or("POST concurrent duplicate case missing final_receipt details")?;
    if buyer_address.is_empty() || field_str(receipt, "payer", ctx)? != buyer_address {
        return Err(format!("{ctx}: final_receipt.payer != evidence buyer_address").into());
    }
    if field_str(receipt, "status", ctx)? != "paid" {
        return Err(format!("{ctx}: final_receipt.status != paid").into());
    }
    if field_u64(receipt, "compute_count", ctx)? != 1 {
        return Err(format!("{ctx}: final_receipt.compute_count != 1").into());
    }
    if field_str(receipt, "payment_id", ctx)? != case.payment_id {
        return Err(format!("{ctx}: final_receipt.payment_id mismatch").into());
    }
    let history = status_history(receipt, ctx)?;
    if history.as_slice() != ["pending_settle", "paid_pending_execution", "paid"] {
        return Err(format!(
            "{ctx}: status_history must be pending_settle -> paid_pending_execution -> paid, got {history:?}"
        )
        .into());
    }
    let tx = field_str(receipt, "settled_tx_hash", ctx)?;
    if !is_sha256_hex(tx) {
        return Err(format!("{ctx}: final_receipt.settled_tx_hash is not a valid sha256").into());
    }
    if tx == paid_tx || tx == recovery_tx {
        return Err(
            format!("{ctx}: settled tx must differ from the paid and recovery case txs").into(),
        );
    }
    if field_mismatch(&case.details, "settled_tx_hash", tx) {
        return Err(
            format!("{ctx}: details.settled_tx_hash != final_receipt settled_tx_hash").into(),
        );
    }
    let payload_sha = field_str(receipt, "payload_sha256", ctx)?;
    if !is_sha256_hex(payload_sha) {
        return Err(format!("{ctx}: final_receipt.payload_sha256 is not a valid sha256").into());
    }
    if field_str(&case.details, "body_sha256", ctx)? != payload_sha {
        return Err(format!("{ctx}: body_sha256 != final_receipt.payload_sha256").into());
    }
    field_u64(receipt, "settled_ledger", ctx)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMITTED_POST_EVIDENCE: &str = include_str!("../../../../evidence/post_jobs.json");

    fn committed_value() -> Value {
        serde_json::from_str(COMMITTED_POST_EVIDENCE.trim_start_matches('\u{feff}'))
            .expect("parse committed POST evidence")
    }

    fn evidence_with(mutate: impl FnOnce(&mut Value)) -> PostEvidenceFile {
        let mut value = committed_value();
        mutate(&mut value);
        serde_json::from_value(value).expect("parse mutated POST evidence")
    }

    fn case_mut<'a>(value: &'a mut Value, name: &str) -> &'a mut Value {
        value["cases"]
            .as_array_mut()
            .expect("cases array")
            .iter_mut()
            .find(|case| case["case"] == name)
            .expect("case present")
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn cli_rejects_report_with_post_evidence_only() {
        let err = parse_args(&args(&[
            "encore_verify",
            "--post-evidence",
            "evidence/post_jobs.json",
            "--report",
            "evidence-ci-out/report.json",
        ]))
        .expect_err("--report without --manifest must be rejected");
        assert!(err.contains("--report requires --manifest"), "{err}");

        let defaulted = parse_args(&args(&[
            "encore_verify",
            "--report",
            "evidence-ci-out/report.json",
        ]))
        .expect("--report alone falls back to the default manifest");
        assert_eq!(
            defaulted.manifest_path.as_deref(),
            Some("evidence/manifest.json")
        );
        assert_eq!(
            defaulted.report_path.as_deref(),
            Some("evidence-ci-out/report.json")
        );

        let combined = parse_args(&args(&[
            "encore_verify",
            "--manifest",
            "evidence/manifest.json",
            "--post-evidence",
            "evidence/post_jobs.json",
            "--report",
            "evidence-ci-out/report.json",
        ]))
        .expect("manifest + post evidence + report is valid");
        assert_eq!(
            combined.manifest_path.as_deref(),
            Some("evidence/manifest.json")
        );
        assert_eq!(
            combined.post_evidence_path.as_deref(),
            Some("evidence/post_jobs.json")
        );
    }

    #[test]
    fn report_path_must_be_relative_json_and_never_follow_symlinks() {
        for bad in [
            "/tmp/report.json",
            "../report.json",
            "a/../../b.json",
            "notes.md",
            "evidence-ci-out/report.txt",
            "",
        ] {
            assert!(
                validate_report_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert_eq!(
            validate_report_path("./evidence-ci-out/report.json").expect("relative json path"),
            PathBuf::from("evidence-ci-out/report.json")
        );

        let base = std::env::temp_dir().join(format!(
            "encore-verify-report-path-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("out")).expect("create temp base");
        fs::write(base.join("out/report.json"), "{}").expect("write existing report");
        fs::write(base.join("target.json"), "{}").expect("write symlink target");
        check_report_path_safe(&base, Path::new("out/report.json"))
            .expect("regular existing report file is allowed");
        check_report_path_safe(&base, Path::new("out/new.json"))
            .expect("new file under a real directory is allowed");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("target.json"), base.join("out/link.json"))
                .expect("create file symlink");
            std::os::unix::fs::symlink(base.join("out"), base.join("linked-dir"))
                .expect("create dir symlink");
            assert!(check_report_path_safe(&base, Path::new("out/link.json")).is_err());
            assert!(check_report_path_safe(&base, Path::new("linked-dir/report.json")).is_err());
        }
        assert!(
            check_report_path_safe(&base, Path::new("out")).is_err(),
            "existing directory target must be rejected"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn buyer_address_is_bound_to_expectation_and_receipt_payer() {
        let evidence = evidence_with(|_| {});
        let paid = find_case(&evidence, POST_PAID_CASE).expect("paid case");
        let expectation = settlement_expectation(paid).expect("paid expectation");
        let receipt = &paid.details["receipt"];
        validate_buyer_address(
            &evidence.buyer_address,
            &expectation,
            receipt,
            "POST paid case",
        )
        .expect("committed buyer address matches expectation and receipt payer");

        assert!(validate_buyer_address("", &expectation, receipt, "POST paid case").is_err());
        assert!(
            validate_buyer_address(
                "GDIFFERENTBUYERADDRESS",
                &expectation,
                receipt,
                "POST paid case"
            )
            .is_err()
        );
        let mut wrong_receipt = receipt.clone();
        wrong_receipt["payer"] = Value::from("GDIFFERENTBUYERADDRESS");
        assert!(
            validate_buyer_address(
                &evidence.buyer_address,
                &expectation,
                &wrong_receipt,
                "POST paid case"
            )
            .is_err()
        );
        let with_other_buyer = evidence_with(|value| {
            value["buyer_address"] = Value::from("GDIFFERENTBUYERADDRESS");
        });
        let paid = find_case(&with_other_buyer, POST_PAID_CASE).expect("paid case");
        let expectation = settlement_expectation(paid).expect("paid expectation");
        assert!(
            validate_buyer_address(
                &with_other_buyer.buyer_address,
                &expectation,
                &paid.details["receipt"],
                "POST paid case"
            )
            .is_err()
        );
    }

    #[test]
    fn committed_evidence_has_all_five_cases_once_and_passes_outcome_checks() {
        let evidence = evidence_with(|_| {});
        validate_case_set(&evidence).expect("five expected cases");
        let value = committed_value();
        for (name, check) in [
            (POST_PROBE_CASE, 0),
            (POST_PAID_CASE, 1),
            (POST_RECOVERY_CASE, 2),
            (POST_CONCURRENT_CASE, 3),
        ] {
            let case = find_case(&evidence, name).expect("case");
            match check {
                0 => validate_probe_case(case).expect("probe"),
                1 => validate_paid_http_outcomes(case).expect("paid"),
                2 => validate_order_b_case(case, "POST recovery case", &evidence.buyer_address)
                    .expect("recovery"),
                _ => {
                    let paid = find_case(&evidence, POST_PAID_CASE).expect("paid case");
                    let recovery = find_case(&evidence, POST_RECOVERY_CASE).expect("recovery case");
                    let paid_tx = paid.details["settled_tx_hash"].as_str().expect("paid tx");
                    let recovery_tx = recovery.details["settled_tx_hash"]
                        .as_str()
                        .expect("recovery tx");
                    validate_concurrent_duplicate_case(
                        case,
                        &paid.payment_id,
                        &recovery.payment_id,
                        paid_tx,
                        recovery_tx,
                        &evidence.buyer_address,
                    )
                    .expect("concurrent duplicate");
                }
            }
        }
        assert_eq!(value["cases"].as_array().map(Vec::len), Some(5));
    }

    #[test]
    fn case_set_rejects_missing_probe_or_concurrent_and_duplicate_names() {
        let missing = evidence_with(|value| {
            value["cases"]
                .as_array_mut()
                .expect("cases")
                .retain(|case| {
                    case["case"] != POST_PROBE_CASE && case["case"] != POST_CONCURRENT_CASE
                });
            value["total_cases"] = Value::from(3);
            value["passed_cases"] = Value::from(3);
        });
        let err = validate_case_set(&missing).expect_err("fewer than five cases must fail");
        assert!(err.to_string().contains("exactly 5 cases"), "{err}");

        let duplicate = evidence_with(|value| {
            let paid_case = value["cases"]
                .as_array()
                .expect("cases")
                .iter()
                .find(|case| case["case"] == POST_PAID_CASE)
                .cloned()
                .expect("paid case");
            *case_mut(value, POST_PROBE_CASE) = paid_case;
        });
        let err = validate_case_set(&duplicate).expect_err("missing probe must fail");
        assert!(
            err.to_string().contains("post_probe_405_and_402_extension"),
            "{err}"
        );
    }

    #[test]
    fn paid_outcomes_reject_bad_status_or_replay_fields() {
        for mutate in [
            |case: &mut Value| case["http_statuses"] = serde_json::json!([200, 500]),
            |case: &mut Value| case["details"]["first_status"] = Value::from(500),
            |case: &mut Value| case["details"]["replay_status"] = Value::from(500),
            |case: &mut Value| case["details"]["replay_header"] = Value::from("false"),
        ] {
            let evidence = evidence_with(|value| mutate(case_mut(value, POST_PAID_CASE)));
            let paid = find_case(&evidence, POST_PAID_CASE).expect("paid case");
            assert!(validate_paid_http_outcomes(paid).is_err());
        }
    }

    #[test]
    fn order_b_rejects_bad_statuses_paid_receipt_or_settled_tx() {
        for mutate in [
            |case: &mut Value| case["details"]["order_b_post_status"] = Value::from(200),
            |case: &mut Value| case["details"]["order_b_claim_status"] = Value::from(200),
            |case: &mut Value| case["details"]["replay_status"] = Value::from(500),
            |case: &mut Value| case["details"]["replay_header"] = Value::from("false"),
            |case: &mut Value| case["details"]["order_b_receipt"]["status"] = Value::from("paid"),
            |case: &mut Value| {
                case["details"]["order_b_receipt"]["settled_tx_hash"] = Value::from("ab".repeat(32))
            },
            |case: &mut Value| {
                case["http_statuses"] = serde_json::json!([202, 200, 200, 200, 202, 200])
            },
            |case: &mut Value| {
                case["details"]
                    .as_object_mut()
                    .expect("details")
                    .remove("order_b_payment_id");
            },
            |case: &mut Value| case["details"]["order_b_payment_id"] = Value::from(""),
            |case: &mut Value| {
                let recovery_id = case["payment_id"].clone();
                case["details"]["order_b_payment_id"] = recovery_id;
            },
            |case: &mut Value| {
                case["details"]["order_b_receipt"]["payment_id"] = Value::from("reg-post-b-other")
            },
            |case: &mut Value| {
                case["details"]["order_b_receipt"]["payer"] = Value::from("GDIFFERENTBUYERADDRESS")
            },
        ] {
            let evidence = evidence_with(|value| mutate(case_mut(value, POST_RECOVERY_CASE)));
            let recovery = find_case(&evidence, POST_RECOVERY_CASE).expect("recovery case");
            assert!(
                validate_order_b_case(recovery, "POST recovery case", &evidence.buyer_address)
                    .is_err()
            );
        }
    }

    #[test]
    fn recovery_payload_digest_requires_claim_status_counts_and_matching_digests() {
        let committed = evidence_with(|_| {});
        let recovery = find_case(&committed, POST_RECOVERY_CASE).expect("recovery case");
        let receipt = &recovery.details["final_receipt"];
        validate_recovery_payload_digest(&recovery.details, receipt, "POST recovery case")
            .expect("committed recovery digest cross-check passes");

        for mutate in [
            |case: &mut Value| case["details"]["claim1_digest_verified"] = Value::from(false),
            |case: &mut Value| case["details"]["claim1_status"] = Value::from(202),
            |case: &mut Value| case["details"]["claim2_status"] = Value::from(409),
            |case: &mut Value| case["details"]["claim1_recovery_count"] = Value::from(2),
            |case: &mut Value| case["details"]["claim2_recovery_count"] = Value::from(1),
            |case: &mut Value| {
                case["details"]["expected_payload_sha256"] = Value::from("ab".repeat(32))
            },
            |case: &mut Value| {
                case["details"]["expected_payload_sha256"] = Value::from("not-a-sha256")
            },
            |case: &mut Value| case["details"]["payload_sha256"] = Value::from("cd".repeat(32)),
            |case: &mut Value| {
                case["details"]
                    .as_object_mut()
                    .expect("details")
                    .remove("payload_sha256");
            },
            |case: &mut Value| case["details"]["payload_sha256"] = Value::from("not-a-sha256"),
            |case: &mut Value| {
                case["details"]["final_receipt"]["payload_sha256"] = Value::from("ab".repeat(32))
            },
            |case: &mut Value| {
                case["details"]["final_receipt"]
                    .as_object_mut()
                    .expect("receipt")
                    .remove("payload_sha256");
            },
        ] {
            let evidence = evidence_with(|value| mutate(case_mut(value, POST_RECOVERY_CASE)));
            let recovery = find_case(&evidence, POST_RECOVERY_CASE).expect("recovery case");
            assert!(
                validate_recovery_payload_digest(
                    &recovery.details,
                    &recovery.details["final_receipt"],
                    "POST recovery case",
                )
                .is_err()
            );
        }
    }

    #[test]
    fn concurrent_duplicate_accepts_either_order_and_rejects_contradictions() {
        let paid = evidence_with(|_| {});
        let paid_case = find_case(&paid, POST_PAID_CASE).expect("paid case");
        let recovery_case = find_case(&paid, POST_RECOVERY_CASE).expect("recovery case");
        let paid_tx = paid_case.details["settled_tx_hash"].as_str().expect("tx");
        let recovery_tx = recovery_case.details["settled_tx_hash"]
            .as_str()
            .expect("tx");

        let reversed = evidence_with(|value| {
            let case = case_mut(value, POST_CONCURRENT_CASE);
            case["http_statuses"] = serde_json::json!([202, 200]);
            case["details"]["r0_status"] = Value::from(202);
            case["details"]["r1_status"] = Value::from(200);
        });
        let reversed_case = find_case(&reversed, POST_CONCURRENT_CASE).expect("case");
        validate_concurrent_duplicate_case(
            reversed_case,
            &paid_case.payment_id,
            &recovery_case.payment_id,
            paid_tx,
            recovery_tx,
            &paid.buyer_address,
        )
        .expect("202 then 200 is accepted");

        let conflict = evidence_with(|value| {
            let case = case_mut(value, POST_CONCURRENT_CASE);
            case["http_statuses"] = serde_json::json!([409, 200]);
            case["details"]["r0_status"] = Value::from(409);
            case["details"]["r1_status"] = Value::from(200);
            case["details"]["r0_error"] = Value::from("reservation_in_flight");
            case["details"]["r1_error"] = Value::Null;
        });
        let conflict_case = find_case(&conflict, POST_CONCURRENT_CASE).expect("case");
        validate_concurrent_duplicate_case(
            conflict_case,
            &paid_case.payment_id,
            &recovery_case.payment_id,
            paid_tx,
            recovery_tx,
            &paid.buyer_address,
        )
        .expect("409 reservation_in_flight then 200 is accepted");

        for mutate in [
            |case: &mut Value| case["http_statuses"] = serde_json::json!([200, 200]),
            |case: &mut Value| case["http_statuses"] = serde_json::json!([200, 500]),
            |case: &mut Value| case["details"]["r0_status"] = Value::from(500),
            |case: &mut Value| {
                case["details"]["final_receipt"]["status"] = Value::from("paid_pending_execution")
            },
            |case: &mut Value| case["details"]["final_receipt"]["compute_count"] = Value::from(2),
            |case: &mut Value| {
                case["details"]
                    .as_object_mut()
                    .expect("details")
                    .remove("settled_tx_hash");
            },
            |case: &mut Value| {
                case["details"]["final_receipt"]
                    .as_object_mut()
                    .expect("receipt")
                    .remove("settled_tx_hash");
            },
            |case: &mut Value| {
                case["details"]["final_receipt"]
                    .as_object_mut()
                    .expect("receipt")
                    .remove("settled_ledger");
            },
            |case: &mut Value| case["details"]["body_sha256"] = Value::from("ab".repeat(32)),
            |case: &mut Value| {
                case["details"]["body_sha256"] = Value::from("not-a-sha256");
                case["details"]["final_receipt"]["payload_sha256"] = Value::from("not-a-sha256");
            },
            |case: &mut Value| {
                case["details"]["final_receipt"]["settled_tx_hash"] = Value::from("ab".repeat(32))
            },
            |case: &mut Value| {
                case["details"]["final_receipt"]["payer"] = Value::from("GDIFFERENTBUYERADDRESS")
            },
        ] {
            let evidence = evidence_with(|value| mutate(case_mut(value, POST_CONCURRENT_CASE)));
            let case = find_case(&evidence, POST_CONCURRENT_CASE).expect("case");
            assert!(
                validate_concurrent_duplicate_case(
                    case,
                    &paid_case.payment_id,
                    &recovery_case.payment_id,
                    paid_tx,
                    recovery_tx,
                    &paid.buyer_address,
                )
                .is_err()
            );
        }

        let swapped = evidence_with(|value| {
            let paid_tx = value["cases"]
                .as_array()
                .expect("cases")
                .iter()
                .find(|case| case["case"] == POST_PAID_CASE)
                .expect("paid case")["details"]["settled_tx_hash"]
                .clone();
            let case = case_mut(value, POST_CONCURRENT_CASE);
            case["details"]["settled_tx_hash"] = paid_tx.clone();
            case["details"]["final_receipt"]["settled_tx_hash"] = paid_tx;
        });
        let swapped_case = find_case(&swapped, POST_CONCURRENT_CASE).expect("case");
        let err = validate_concurrent_duplicate_case(
            swapped_case,
            &paid_case.payment_id,
            &recovery_case.payment_id,
            paid_tx,
            recovery_tx,
            &paid.buyer_address,
        )
        .expect_err("concurrent tx swapped with the paid tx must fail");
        assert!(
            err.to_string()
                .contains("must differ from the paid and recovery"),
            "{err}"
        );
    }

    #[test]
    fn rpc_endpoint_must_be_public_stellar_testnet_rpc() {
        assert!(validate_rpc_endpoint(DEFAULT_TESTNET_RPC_URL, DEFAULT_TESTNET_RPC_URL).is_ok());
        assert!(
            validate_rpc_endpoint(
                &format!("{DEFAULT_TESTNET_RPC_URL}/"),
                DEFAULT_TESTNET_RPC_URL
            )
            .is_ok()
        );
        for bad in [
            "",
            "http://127.0.0.1:8000",
            "https://evil.example/rpc",
            "https://soroban-testnet.stellar.org.evil.example",
        ] {
            assert!(
                validate_rpc_endpoint(bad, DEFAULT_TESTNET_RPC_URL).is_err(),
                "non-canonical RPC endpoint '{bad}' must be rejected"
            );
        }
    }

    #[test]
    fn concurrent_fallback_is_anchored_to_paid_and_recovery_expectations() {
        let evidence = evidence_with(|_| {});
        let paid = find_case(&evidence, POST_PAID_CASE).expect("paid case");
        let recovery = find_case(&evidence, POST_RECOVERY_CASE).expect("recovery case");
        let concurrent = find_case(&evidence, POST_CONCURRENT_CASE).expect("concurrent case");
        let paid_expectation = settlement_expectation(paid).expect("paid expectation");
        let recovery_expectation = settlement_expectation(recovery).expect("recovery expectation");
        let receipt = concurrent
            .details
            .get("final_receipt")
            .expect("concurrent final receipt");
        let ctx = "POST concurrent duplicate case";
        validate_concurrent_fallback_anchor(
            receipt,
            ctx,
            &paid_expectation,
            &recovery_expectation,
            &evidence.buyer_address,
        )
        .expect("committed concurrent receipt is anchored to paid/recovery expectations");

        for (field, replacement) in [
            (
                "payer",
                Value::from("GDIFFERENTPAYERAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ),
            (
                "recipient",
                Value::from("GDIFFERENTRECIPIENTAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ),
            (
                "asset_contract",
                Value::from("CDIFFERENTCONTRACTAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            ),
            ("amount_stroops", Value::from(100001)),
            ("auth_nonce", Value::from(paid_expectation.nonce)),
        ] {
            let mut tampered = receipt.clone();
            tampered[field] = replacement;
            let err = validate_concurrent_fallback_anchor(
                &tampered,
                ctx,
                &paid_expectation,
                &recovery_expectation,
                &evidence.buyer_address,
            )
            .expect_err("tampered concurrent receipt must be rejected");
            assert!(!err.to_string().is_empty());
        }
        let err = validate_concurrent_fallback_anchor(
            receipt,
            ctx,
            &paid_expectation,
            &recovery_expectation,
            "GDIFFERENTBUYERAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        )
        .expect_err("mismatched buyer address must be rejected");
        assert!(err.to_string().contains("buyer address"), "{err}");
    }
}
