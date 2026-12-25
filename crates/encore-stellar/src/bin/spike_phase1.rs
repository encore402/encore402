use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use encore_stellar::horizon::fund_testnet_account_with_usdc;
use encore_stellar::xdr_auth::{
    attach_auth_and_soroban_data, build_unsigned_transfer_tx, decode_auth_entry,
    decode_soroban_transaction_data, encode_transaction_envelope, extract_exact_transfer,
    sign_soroban_auth_entry, signing_key_to_g_address, verify_simulated_auth_entry_before_signing,
};
use encore_stellar::{
    DEFAULT_RAIL402_URL, DEFAULT_TESTNET_RPC_URL, PaymentPayload, PaymentRequirements,
    PaymentRequirementsExtra, PendingAuthExpectation, Rail402Client, ReconcileOutcome,
    ReconcileReport, ResourceInfo, STELLAR_TESTNET_NETWORK, STELLAR_TESTNET_PASSPHRASE,
    STELLAR_TESTNET_USDC_SAC, StellarError, StellarPayload, StellarRpcClient,
    reconcile_without_hash,
};

const PRICE_STROOPS: i128 = 100_000; // 0.01 USDC (7 decimals)

#[derive(Debug, Serialize, Deserialize)]
struct EvidenceManifest {
    schema_version: u32,
    network: String,
    rpc_url: String,
    facilitator_url: String,
    usdc_sac_contract: String,
    amount_stroops: String,
    amount_usdc: String,
    payer: String,
    recipient: String,
    start_ledger: u32,
    recovery_elapsed_ms: u128,
    fee_stats_snapshot_ledger: u32,
    fee_stats_payload_sha256: String,
    order_a_expectation: PendingAuthExpectation,
    order_a_reconcile: ReconcileReport,
    order_b_negative_control_expectation: PendingAuthExpectation,
    order_b_negative_control_reconcile: ReconcileReport,
}

struct OrderSpec<'a> {
    requirements: &'a PaymentRequirements,
    resource: &'a ResourceInfo,
    expiration_ledger: u32,
    nonce: i64,
    order_label: &'a str,
    start_ledger: u32,
}

async fn build_signed_x402_order(
    rpc: &StellarRpcClient,
    buyer_key: &SigningKey,
    spec: &OrderSpec<'_>,
) -> Result<(PaymentPayload, PendingAuthExpectation), StellarError> {
    let payer = signing_key_to_g_address(buyer_key);
    let amount: i128 = spec
        .requirements
        .amount
        .parse()
        .map_err(|_| StellarError::InvalidTransactionStructure("invalid amount".to_string()))?;

    let unsigned_tx = build_unsigned_transfer_tx(
        &spec.requirements.asset,
        &payer,
        &spec.requirements.pay_to,
        amount,
    )?;
    let unsigned_b64 = encode_transaction_envelope(&unsigned_tx)?;

    let sim = rpc
        .simulate_transaction(&unsigned_b64, Some("record"))
        .await?;
    let tx_data_b64 = sim
        .transaction_data
        .as_deref()
        .ok_or_else(|| StellarError::SimulationFailed("missing transactionData".to_string()))?;
    let min_fee: u32 = sim
        .min_resource_fee
        .as_deref()
        .ok_or_else(|| StellarError::SimulationFailed("missing minResourceFee".to_string()))?
        .parse()
        .map_err(|e| StellarError::MalformedRpcResponse(format!("bad minResourceFee: {e}")))?;

    let raw_auth_list = sim
        .results
        .first()
        .map(|r| r.auth.clone())
        .unwrap_or_default();
    if raw_auth_list.len() != 1 {
        return Err(StellarError::SimulationFailed(format!(
            "expected 1 simulated auth entry, got {}",
            raw_auth_list.len()
        )));
    }

    let sim_auth = decode_auth_entry(&raw_auth_list[0])?;
    // Strictly validate the RPC-returned authorization entry matches our intended transfer BEFORE signing (CWE-20).
    verify_simulated_auth_entry_before_signing(
        &sim_auth,
        &spec.requirements.asset,
        &payer,
        &spec.requirements.pay_to,
        amount,
    )?;
    let signed_auth = sign_soroban_auth_entry(
        &sim_auth,
        STELLAR_TESTNET_PASSPHRASE,
        buyer_key,
        spec.nonce,
        spec.expiration_ledger,
    )?;
    let soroban_data = decode_soroban_transaction_data(tx_data_b64)?;

    let draft_assembled = attach_auth_and_soroban_data(
        unsigned_tx.clone(),
        vec![signed_auth.clone()],
        soroban_data,
        min_fee,
    )?;
    let draft_b64 = encode_transaction_envelope(&draft_assembled)?;

    // Re-simulate in enforcing mode so footprint (LedgerKeyNonce for spec.nonce) and minResourceFee match the signed auth entry.
    let enforcing_sim = rpc
        .simulate_transaction(&draft_b64, Some("enforce"))
        .await?;
    let final_tx_data_b64 = enforcing_sim.transaction_data.as_deref().ok_or_else(|| {
        StellarError::SimulationFailed("enforcing simulation missing transactionData".into())
    })?;
    let final_min_fee: u32 = enforcing_sim
        .min_resource_fee
        .as_deref()
        .ok_or_else(|| {
            StellarError::SimulationFailed("enforcing simulation missing minResourceFee".into())
        })?
        .parse()
        .map_err(|e| StellarError::MalformedRpcResponse(format!("bad minResourceFee: {e}")))?;
    let final_soroban_data = decode_soroban_transaction_data(final_tx_data_b64)?;

    let assembled = attach_auth_and_soroban_data(
        unsigned_tx,
        vec![signed_auth],
        final_soroban_data,
        final_min_fee,
    )?;
    let assembled_b64 = encode_transaction_envelope(&assembled)?;

    let verified = extract_exact_transfer(&assembled)?;
    let expectation = PendingAuthExpectation {
        order_label: spec.order_label.to_string(),
        contract_id: verified.contract_id,
        payer: verified.from,
        recipient: verified.to,
        amount: verified.amount,
        nonce: verified.nonce,
        signature_expiration_ledger: verified.signature_expiration_ledger,
        auth_entry_fingerprint: verified.auth_entry_fingerprint,
        auth_intent_fingerprint: verified.auth_intent_fingerprint,
        start_ledger: spec.start_ledger,
    };

    let payload = PaymentPayload {
        x402_version: 2,
        resource: spec.resource.clone(),
        accepted: spec.requirements.clone(),
        payload: StellarPayload {
            transaction: assembled_b64,
        },
    };

    Ok((payload, expectation))
}

fn random_positive_nonce() -> i64 {
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    (i64::from_be_bytes(bytes) & i64::MAX).max(1)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rpc_url =
        std::env::var("STELLAR_RPC_URL").unwrap_or_else(|_| DEFAULT_TESTNET_RPC_URL.to_string());
    let rail402_url =
        std::env::var("RAIL402_URL").unwrap_or_else(|_| DEFAULT_RAIL402_URL.to_string());

    let rpc = StellarRpcClient::new(rpc_url.clone())?;
    let rail402 = Rail402Client::new(rail402_url.clone())?;

    println!("[1/7] Checking Rail402 Testnet facilitator & Stellar Testnet RPC...");
    let supported = rail402.supported().await?;
    let has_exact_testnet = supported.kinds.iter().any(|k| {
        k.x402_version == 2 && k.scheme == "exact" && k.network == STELLAR_TESTNET_NETWORK
    });
    if !has_exact_testnet {
        return Err("Rail402 does not advertise x402 v2 exact on stellar:testnet".into());
    }
    let latest = rpc.get_latest_ledger().await?;
    println!(
        "      RPC latest ledger: {} (protocol {})",
        latest.sequence, latest.protocol_version
    );

    println!("[2/7] Provisioning ephemeral Testnet buyer & seller accounts (Friendbot + USDC)...");
    let mut buyer_seed = [0u8; 32];
    let mut seller_seed = [0u8; 32];
    OsRng.fill_bytes(&mut buyer_seed);
    OsRng.fill_bytes(&mut seller_seed);
    let buyer_key = SigningKey::from_bytes(&buyer_seed);
    let seller_key = SigningKey::from_bytes(&seller_seed);
    let buyer_addr = signing_key_to_g_address(&buyer_key);
    let seller_addr = signing_key_to_g_address(&seller_key);

    // Optional fixed recipient (e.g. the live demo seller) so refreshed
    // manifest evidence stays paired with the committed POST evidence,
    // whose verifier anchors on the manifest recipient. The recipient
    // must already hold a USDC trustline; only its address is needed.
    let fixed_recipient = std::env::var("EVIDENCE_RECIPIENT")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let seller_addr = match &fixed_recipient {
        Some(addr) => {
            if addr.len() != 56 || !addr.starts_with("G") {
                return Err("EVIDENCE_RECIPIENT must be a 56-char G... address".into());
            }
            addr.clone()
        }
        None => seller_addr,
    };

    // Fund buyer (with 0.50 USDC via Testnet DEX swap) and, unless a fixed
    // recipient is used, the ephemeral seller (USDC trustline) in parallel.
    let buyer_fund_tx = fund_testnet_account_with_usdc(&buyer_key, 5_000_000).await?;
    println!("      Buyer  {buyer_addr} funded (setup tx: {buyer_fund_tx})");
    if fixed_recipient.is_some() {
        println!("      Seller {seller_addr} fixed recipient (existing trustline)");
    } else {
        let seller_fund_tx = fund_testnet_account_with_usdc(&seller_key, 0).await?;
        println!("      Seller {seller_addr} funded (setup tx: {seller_fund_tx})");
    }

    println!("[3/7] Fetching live Soroban getFeeStats product payload & locking start_ledger...");
    let fee_stats = rpc.get_fee_stats().await?;
    let payload_bytes = serde_json::to_vec(&fee_stats)?;
    let payload_sha256 = hex::encode(Sha256::digest(&payload_bytes));
    let start_ledger = rpc.get_latest_ledger().await?.sequence;
    let expiration_ledger = start_ledger + 12; // ~60s at 5s/ledger

    let requirements = PaymentRequirements {
        scheme: "exact".to_string(),
        network: STELLAR_TESTNET_NETWORK.to_string(),
        amount: PRICE_STROOPS.to_string(),
        asset: STELLAR_TESTNET_USDC_SAC.to_string(),
        pay_to: seller_addr.clone(),
        max_timeout_seconds: 60,
        extra: PaymentRequirementsExtra {
            are_fees_sponsored: true,
            extensions: None,
        },
    };
    let resource = ResourceInfo {
        url: "https://encore402.local/api/fee-stats".to_string(),
        description: "Live Soroban inclusion fee snapshot (p50/p95)".to_string(),
        mime_type: "application/json".to_string(),
    };

    println!(
        "[4/7] Signing Order A (paid) and Order B (negative control: identical price/parties, distinct nonce)..."
    );
    let nonce_a = random_positive_nonce();
    let mut nonce_b = random_positive_nonce();
    while nonce_b == nonce_a {
        nonce_b = random_positive_nonce();
    }

    let (payload_a, expect_a) = build_signed_x402_order(
        &rpc,
        &buyer_key,
        &OrderSpec {
            requirements: &requirements,
            resource: &resource,
            expiration_ledger,
            nonce: nonce_a,
            order_label: "Order A (Paid, /settle reply dropped)",
            start_ledger,
        },
    )
    .await?;
    let (payload_b, expect_b) = build_signed_x402_order(
        &rpc,
        &buyer_key,
        &OrderSpec {
            requirements: &requirements,
            resource: &resource,
            expiration_ledger,
            nonce: nonce_b,
            order_label: "Order B (Unpaid Negative Control)",
            start_ledger,
        },
    )
    .await?;

    println!("[5/7] Verifying BOTH Order A and Order B via Rail402 POST /verify...");
    let verify_a = rail402.verify(&payload_a, &requirements).await?;
    let verify_b = rail402.verify(&payload_b, &requirements).await?;
    if !verify_a.is_valid {
        return Err(format!("Order A /verify failed: {verify_a:?}").into());
    }
    if !verify_b.is_valid {
        return Err(format!("Order B /verify failed: {verify_b:?}").into());
    }
    println!(
        "      Order A valid=true (nonce={}, auth_fp={}...)",
        expect_a.nonce,
        &expect_a.auth_entry_fingerprint[..16]
    );
    println!(
        "      Order B valid=true (nonce={}, auth_fp={}...)",
        expect_b.nonce,
        &expect_b.auth_entry_fingerprint[..16]
    );

    println!(
        "[6/7] Settling Order A via Rail402 POST /settle and DROPPING the reply (zero txHash leaked!)..."
    );
    let settle_started = Instant::now();
    match rail402
        .settle_and_drop_reply(&payload_a, &requirements)
        .await
    {
        Ok(()) => println!("      /settle reply intentionally discarded. Server has NO txHash."),
        Err(StellarError::Http(e)) => {
            println!(
                "      /settle transport interrupted ({e}); proceeding to RPC reconciliation without txHash."
            );
        }
        Err(other) => return Err(other.into()),
    }
    println!("      Order B is NEVER sent to /settle.");

    println!(
        "[7/7] Reconciling Order A and Order B purely via public Stellar RPC (getEvents + getTransaction)..."
    );
    let mut report_a = None;
    for attempt in 1..=12 {
        let rep = reconcile_without_hash(&rpc, &expect_a, 10).await?;
        if matches!(rep.outcome, ReconcileOutcome::Matched { .. }) {
            report_a = Some(rep);
            break;
        }
        println!(
            "      Poll #{attempt}: not found yet ({} events, {} candidate txs), waiting 2s...",
            rep.events_seen, rep.unique_candidate_txs
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    let report_a = report_a.ok_or("Order A was NOT recovered via public RPC within timeout")?;
    let recovery_elapsed_ms = settle_started.elapsed().as_millis();

    let report_b = reconcile_without_hash(&rpc, &expect_b, 10).await?;
    if report_b.outcome != ReconcileOutcome::NotFound {
        return Err(format!(
            "SECURITY FAILURE: Negative Control Order B unexpectedly matched: {:?}",
            report_b.outcome
        )
        .into());
    }

    println!("\n=== PHASE 1 SPIKE RESULT ===");
    println!("Order A outcome : {:?}", report_a.outcome);
    println!(
        "Order B outcome : {:?} (LOCKED as expected)",
        report_b.outcome
    );
    if let Some(b_check) = report_b.candidate_checks.iter().find(|c| {
        matches!(&report_a.outcome, ReconcileOutcome::Matched { tx_hash, .. } if tx_hash == &c.tx_hash)
    }) {
        println!("Order B rejection reason on tx A: {}", b_check.reason);
    }
    println!("Recovery elapsed: {recovery_elapsed_ms} ms");

    let manifest = EvidenceManifest {
        schema_version: 1,
        network: STELLAR_TESTNET_NETWORK.to_string(),
        rpc_url,
        facilitator_url: rail402_url,
        usdc_sac_contract: STELLAR_TESTNET_USDC_SAC.to_string(),
        amount_stroops: PRICE_STROOPS.to_string(),
        amount_usdc: "0.01".to_string(),
        payer: buyer_addr,
        recipient: seller_addr,
        start_ledger,
        recovery_elapsed_ms,
        fee_stats_snapshot_ledger: fee_stats.latest_ledger,
        fee_stats_payload_sha256: payload_sha256,
        order_a_expectation: expect_a,
        order_a_reconcile: report_a,
        order_b_negative_control_expectation: expect_b,
        order_b_negative_control_reconcile: report_b,
    };

    let evidence_dir = Path::new("evidence");
    fs::create_dir_all(evidence_dir)?;
    let out_path = evidence_dir.join("manifest.json");
    fs::write(&out_path, serde_json::to_string_pretty(&manifest)?)?;
    println!("Saved sanitized proof manifest to {}", out_path.display());

    Ok(())
}
