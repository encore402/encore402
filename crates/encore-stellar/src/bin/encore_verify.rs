use std::fs;

use serde::{Deserialize, Serialize};

use encore_stellar::reconcile::evaluate_candidate_match;
use encore_stellar::xdr_auth::{decode_transaction_envelope, extract_exact_transfer};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, PendingAuthExpectation, ReconcileOutcome, ReconcileReport,
    STELLAR_TESTNET_NETWORK, STELLAR_TESTNET_USDC_SAC, StellarRpcClient,
};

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

fn print_usage() {
    println!("Usage: encore_verify [--manifest <path>] [--report <path>]");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut manifest_path = "evidence/manifest.json".to_string();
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
                manifest_path = args.get(i).ok_or("--manifest requires a path")?.clone();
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

    let raw = fs::read_to_string(&manifest_path)?;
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

    let rpc_url =
        std::env::var("STELLAR_RPC_URL").unwrap_or_else(|_| DEFAULT_TESTNET_RPC_URL.to_string());
    let rpc = StellarRpcClient::new(rpc_url.clone())?;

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
        rpc_url,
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
        fs::write(&out, serde_json::to_string_pretty(&report)?)?;
    }

    Ok(())
}
