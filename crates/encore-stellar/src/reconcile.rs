use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::error::StellarError;
use crate::rpc::StellarRpcClient;
use crate::xdr_auth::{VerifiedTransferAuth, decode_transaction_envelope, extract_exact_transfer};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingAuthExpectation {
    pub order_label: String,
    pub contract_id: String,
    pub payer: String,
    pub recipient: String,
    pub amount: i128,
    pub nonce: i64,
    pub signature_expiration_ledger: u32,
    pub auth_entry_fingerprint: String,
    pub auth_intent_fingerprint: String,
    pub start_ledger: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateCheck {
    pub tx_hash: String,
    pub ledger: Option<u32>,
    pub matched: bool,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_nonce: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_auth_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReconcileOutcome {
    Matched {
        tx_hash: String,
        ledger: u32,
        is_fee_bump: bool,
        exact_auth_xdr_match: bool,
    },
    NotFound,
    Incomplete {
        reason: String,
    },
    Ambiguous {
        tx_hashes: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub order_label: String,
    pub start_ledger: u32,
    pub latest_ledger: u32,
    pub pages_fetched: u32,
    pub events_seen: usize,
    pub unique_candidate_txs: usize,
    pub outcome: ReconcileOutcome,
    pub candidate_checks: Vec<CandidateCheck>,
}

/// Evaluates whether a verified on-chain transfer matches a pending Encore402 order expectation.
/// Pure function so both unit tests and live reconciliation share identical matching logic.
pub fn evaluate_candidate_match(
    expected: &PendingAuthExpectation,
    observed: &VerifiedTransferAuth,
) -> Result<(), String> {
    if observed.contract_id != expected.contract_id {
        return Err(format!(
            "contract mismatch: expected {}, got {}",
            expected.contract_id, observed.contract_id
        ));
    }
    if observed.from != expected.payer {
        return Err(format!(
            "payer mismatch: expected {}, got {}",
            expected.payer, observed.from
        ));
    }
    if observed.to != expected.recipient {
        return Err(format!(
            "recipient mismatch: expected {}, got {}",
            expected.recipient, observed.to
        ));
    }
    if observed.amount != expected.amount {
        return Err(format!(
            "amount mismatch: expected {}, got {}",
            expected.amount, observed.amount
        ));
    }
    if observed.nonce != expected.nonce {
        return Err(format!(
            "Soroban auth nonce mismatch: expected {}, got {}",
            expected.nonce, observed.nonce
        ));
    }
    if observed.signature_expiration_ledger != expected.signature_expiration_ledger {
        return Err(format!(
            "signature_expiration_ledger mismatch: expected {}, got {}",
            expected.signature_expiration_ledger, observed.signature_expiration_ledger
        ));
    }
    if observed.auth_entry_fingerprint != expected.auth_entry_fingerprint {
        return Err(format!(
            "Soroban auth entry XDR fingerprint mismatch: expected {}, got {}",
            expected.auth_entry_fingerprint, observed.auth_entry_fingerprint
        ));
    }
    Ok(())
}

/// Discovers and verifies a paid transaction purely from public Stellar RPC (`getEvents` + `getTransaction`),
/// without knowing any `txHash` in advance.
pub async fn reconcile_without_hash(
    rpc: &StellarRpcClient,
    expected: &PendingAuthExpectation,
    max_pages: u32,
) -> Result<ReconcileReport, StellarError> {
    let mut seen_event_ids = HashSet::new();
    let mut candidate_tx_hashes = Vec::new();
    let mut seen_tx_hashes = HashSet::new();

    let mut cursor: Option<String> = None;
    let mut pages_fetched = 0u32;
    let mut latest_ledger = expected.start_ledger;
    let mut hit_page_budget = false;

    while pages_fetched < max_pages {
        // Topic-filtered to this exact payer -> recipient transfer pair.
        // The unfiltered contract scan buried the worker in every USDC
        // event on Testnet and made recovery polling take 30s+.
        let page = rpc
            .get_transfer_events(
                expected.start_ledger,
                &expected.contract_id,
                &expected.payer,
                &expected.recipient,
                cursor.as_deref(),
                100,
            )
            .await?;

        pages_fetched += 1;
        latest_ledger = page.latest_ledger;
        let page_last_ledger = page.events.last().map(|ev| ev.ledger);

        for ev in &page.events {
            if !seen_event_ids.insert(ev.id.clone()) {
                continue;
            }
            // Settlement cannot land after the authorization expiry
            // (plus a small grace for ledger-close races); do not spend
            // a getTransaction lookup on later transfers from this pair.
            if ev.ledger > expected.signature_expiration_ledger.saturating_add(2) {
                continue;
            }
            if let Some(tx_hash) = &ev.tx_hash
                && seen_tx_hashes.insert(tx_hash.clone())
            {
                candidate_tx_hashes.push(tx_hash.clone());
            }
        }

        let next_cursor = page.cursor.clone();
        // Advance pagination even across empty pages as long as the RPC returns a new cursor.
        let Some(next) = next_cursor else {
            break;
        };
        if cursor.as_deref() == Some(next.as_str()) {
            break;
        }
        cursor = Some(next);

        // A settlement can only land at or before the authorization
        // expiry ledger. Once the scan has paged past it, later pages
        // cannot contain the match, so stop instead of burning the
        // whole page budget on every cycle for a never-settling twin.
        if page_last_ledger.is_some_and(|ledger| ledger > expected.signature_expiration_ledger) {
            break;
        }

        if pages_fetched == max_pages {
            hit_page_budget = true;
        }
    }

    let mut checks = Vec::new();
    let mut matches: Vec<(String, u32, bool)> = Vec::new();
    let mut lookup_failures = 0usize;

    for tx_hash in &candidate_tx_hashes {
        let tx = match rpc.get_transaction(tx_hash).await {
            Ok(tx) => tx,
            Err(e) => {
                lookup_failures += 1;
                checks.push(CandidateCheck {
                    tx_hash: tx_hash.clone(),
                    ledger: None,
                    matched: false,
                    reason: format!("getTransaction RPC lookup error: {e}"),
                    observed_nonce: None,
                    observed_auth_fingerprint: None,
                });
                continue;
            }
        };
        if tx.status != "SUCCESS" {
            checks.push(CandidateCheck {
                tx_hash: tx_hash.clone(),
                ledger: tx.ledger,
                matched: false,
                reason: format!("tx status is '{}' (not SUCCESS)", tx.status),
                observed_nonce: None,
                observed_auth_fingerprint: None,
            });
            continue;
        }

        let Some(ledger) = tx.ledger else {
            checks.push(CandidateCheck {
                tx_hash: tx_hash.clone(),
                ledger: None,
                matched: false,
                reason: "missing ledger sequence in getTransaction response".to_string(),
                observed_nonce: None,
                observed_auth_fingerprint: None,
            });
            continue;
        };

        let Some(env_b64) = tx.envelope_xdr.as_deref() else {
            checks.push(CandidateCheck {
                tx_hash: tx_hash.clone(),
                ledger: Some(ledger),
                matched: false,
                reason: "missing envelopeXdr in getTransaction response".to_string(),
                observed_nonce: None,
                observed_auth_fingerprint: None,
            });
            continue;
        };

        let envelope = match decode_transaction_envelope(env_b64) {
            Ok(e) => e,
            Err(e) => {
                checks.push(CandidateCheck {
                    tx_hash: tx_hash.clone(),
                    ledger: Some(ledger),
                    matched: false,
                    reason: format!("failed to decode envelopeXdr: {e}"),
                    observed_nonce: None,
                    observed_auth_fingerprint: None,
                });
                continue;
            }
        };

        let observed = match extract_exact_transfer(&envelope) {
            Ok(v) => v,
            Err(e) => {
                checks.push(CandidateCheck {
                    tx_hash: tx_hash.clone(),
                    ledger: Some(ledger),
                    matched: false,
                    reason: format!("not an eligible single-transfer x402 Soroban tx: {e}"),
                    observed_nonce: None,
                    observed_auth_fingerprint: None,
                });
                continue;
            }
        };

        match evaluate_candidate_match(expected, &observed) {
            Ok(()) => {
                matches.push((tx_hash.clone(), ledger, observed.is_fee_bump));
                checks.push(CandidateCheck {
                    tx_hash: tx_hash.clone(),
                    ledger: Some(ledger),
                    matched: true,
                    reason: "exact match on contract, payer, recipient, amount, nonce, expiry, and Soroban auth XDR fingerprint".to_string(),
                    observed_nonce: Some(observed.nonce),
                    observed_auth_fingerprint: Some(observed.auth_entry_fingerprint),
                });
            }
            Err(reason) => {
                checks.push(CandidateCheck {
                    tx_hash: tx_hash.clone(),
                    ledger: Some(ledger),
                    matched: false,
                    reason,
                    observed_nonce: Some(observed.nonce),
                    observed_auth_fingerprint: Some(observed.auth_entry_fingerprint),
                });
            }
        }
    }

    let outcome = match matches.len() {
        0 if hit_page_budget || lookup_failures > 0 => ReconcileOutcome::Incomplete {
            reason: format!(
                "scan incomplete (hit_page_budget={hit_page_budget}, lookup_failures={lookup_failures})"
            ),
        },
        0 => ReconcileOutcome::NotFound,
        1 => {
            let (tx_hash, ledger, is_fee_bump) = matches.remove(0);
            ReconcileOutcome::Matched {
                tx_hash,
                ledger,
                is_fee_bump,
                exact_auth_xdr_match: true,
            }
        }
        _ => ReconcileOutcome::Ambiguous {
            tx_hashes: matches.into_iter().map(|(h, _, _)| h).collect(),
        },
    };

    Ok(ReconcileReport {
        order_label: expected.order_label.clone(),
        start_ledger: expected.start_ledger,
        latest_ledger,
        pages_fetched,
        events_seen: seen_event_ids.len(),
        unique_candidate_txs: candidate_tx_hashes.len(),
        outcome,
        candidate_checks: checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{STELLAR_TESTNET_PASSPHRASE, STELLAR_TESTNET_USDC_SAC};
    use crate::xdr_auth::{build_signed_transfer_envelope_for_test, signing_key_to_g_address};
    use ed25519_dalek::SigningKey;

    #[test]
    fn order_a_matches_while_negative_control_b_is_rejected_on_nonce() {
        let payer = SigningKey::from_bytes(&[21; 32]);
        let recipient = SigningKey::from_bytes(&[22; 32]);
        let to_g = signing_key_to_g_address(&recipient);

        let env_a = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000,
            700_001,
            2_000_000,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("env A");
        let env_b = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000,
            700_002,
            2_000_000,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("env B");

        let parsed_a = extract_exact_transfer(&env_a).expect("parse A");
        let parsed_b = extract_exact_transfer(&env_b).expect("parse B");

        let expect_a = PendingAuthExpectation {
            order_label: "Order A (Paid)".to_string(),
            contract_id: parsed_a.contract_id.clone(),
            payer: parsed_a.from.clone(),
            recipient: parsed_a.to.clone(),
            amount: parsed_a.amount,
            nonce: parsed_a.nonce,
            signature_expiration_ledger: parsed_a.signature_expiration_ledger,
            auth_entry_fingerprint: parsed_a.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: parsed_a.auth_intent_fingerprint.clone(),
            start_ledger: 1_999_990,
        };
        let expect_b = PendingAuthExpectation {
            order_label: "Order B (Unpaid Negative Control)".to_string(),
            contract_id: parsed_b.contract_id.clone(),
            payer: parsed_b.from.clone(),
            recipient: parsed_b.to.clone(),
            amount: parsed_b.amount,
            nonce: parsed_b.nonce,
            signature_expiration_ledger: parsed_b.signature_expiration_ledger,
            auth_entry_fingerprint: parsed_b.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: parsed_b.auth_intent_fingerprint.clone(),
            start_ledger: 1_999_990,
        };

        // Against on-chain tx A: Order A MUST match, Order B MUST be rejected on nonce!
        assert!(evaluate_candidate_match(&expect_a, &parsed_a).is_ok());
        let err_b = evaluate_candidate_match(&expect_b, &parsed_a)
            .expect_err("Order B must NOT unlock from Order A's payment");
        assert!(err_b.contains("nonce mismatch"), "got: {err_b}");
    }
}
