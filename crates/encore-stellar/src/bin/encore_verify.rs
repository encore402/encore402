use std::fs;

use serde::{Deserialize, Serialize};

use encore_stellar::reconcile::evaluate_candidate_match;
use encore_stellar::xdr_auth::{decode_transaction_envelope, extract_exact_transfer};
use encore_stellar::{
    DEFAULT_TESTNET_RPC_URL, PendingAuthExpectation, ReconcileOutcome, ReconcileReport,
    StellarRpcClient,
};

#[derive(Debug, Deserialize)]
struct EvidenceManifest {
    schema_version: u32,
    network: String,
    usdc_sac_contract: String,
    amount_usdc: String,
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
    tx_hash: String,
    ledger: u32,
    is_fee_bump: bool,
    order_a_verified: bool,
    order_b_rejected: bool,
    order_b_rejection_reason: String,
    status: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut manifest_path = "evidence/manifest.json".to_string();
    let mut report_path: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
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
    let manifest: EvidenceManifest = serde_json::from_str(&raw)?;
    let rpc_url =
        std::env::var("STELLAR_RPC_URL").unwrap_or_else(|_| DEFAULT_TESTNET_RPC_URL.to_string());
    let rpc = StellarRpcClient::new(rpc_url.clone())?;

    let (tx_hash, expected_ledger) = match &manifest.order_a_reconcile.outcome {
        ReconcileOutcome::Matched {
            tx_hash, ledger, ..
        } => (tx_hash.clone(), *ledger),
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
    let env_b64 = tx
        .envelope_xdr
        .as_deref()
        .ok_or("getTransaction response missing envelopeXdr")?;
    let envelope = decode_transaction_envelope(env_b64)?;
    let observed = extract_exact_transfer(&envelope)?;

    evaluate_candidate_match(&manifest.order_a_expectation, &observed)
        .map_err(|reason| format!("Order A verification failed against live RPC: {reason}"))?;

    let order_b_rejection_reason =
        match evaluate_candidate_match(&manifest.order_b_negative_control_expectation, &observed) {
            Ok(()) => {
                return Err(
                    "SECURITY FAILURE: Negative Control Order B matched Order A on-chain tx!"
                        .into(),
                );
            }
            Err(reason) => reason,
        };

    let ledger = tx.ledger.unwrap_or(expected_ledger);
    let report = VerificationReport {
        schema_version: manifest.schema_version,
        network: manifest.network.clone(),
        rpc_url,
        tx_hash: tx_hash.clone(),
        ledger,
        is_fee_bump: observed.is_fee_bump,
        order_a_verified: true,
        order_b_rejected: true,
        order_b_rejection_reason: order_b_rejection_reason.clone(),
        status: "PASSED".to_string(),
    };

    println!("Encore402 Independent Stellar RPC Evidence Verifier");
    println!("  Status   : PASSED");
    println!("  Network  : {}", manifest.network);
    println!("  Contract : {}", manifest.usdc_sac_contract);
    println!("  Tx Hash  : {tx_hash}");
    println!("  Ledger   : {ledger} (fee_bump={})", observed.is_fee_bump);
    println!("  Payer    : {}", manifest.payer);
    println!(
        "  Recipient: {} ({} USDC)",
        manifest.recipient, manifest.amount_usdc
    );
    println!("  Order A  : VERIFIED (exact Soroban auth entry XDR fingerprint & nonce match)");
    println!("  Order B  : REJECTED ({order_b_rejection_reason})");

    if let Some(out) = report_path {
        fs::write(&out, serde_json::to_string_pretty(&report)?)?;
    }

    Ok(())
}
