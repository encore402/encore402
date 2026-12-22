mod execution;

use encore_db::EncoreDb;
use encore_receipt::PayloadCipher;
use encore_stellar::{
    PendingAuthExpectation, ReconcileOutcome, StellarRpcClient, reconcile_without_hash,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use execution::{
    EXECUTION_LEASE_SECONDS, ExecutionOutcome, STALE_EXECUTION_BATCH_LIMIT,
    decrypt_stored_request_body, execute_paid_receipt,
};

const DEFAULT_RECONCILE_BATCH_LIMIT: i64 = 50;
const EXPIRATION_GRACE_LEDGERS: u32 = 2;

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("database error: {0}")]
    Db(#[from] encore_db::DbError),
    #[error("stellar rpc error: {0}")]
    Stellar(#[from] encore_stellar::StellarError),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileCycleStats {
    pub checked: usize,
    pub marked_paid: usize,
    pub paid_pending_execution: usize,
    pub executed: usize,
    pub execution_failed: usize,
    pub stale_claimed: usize,
    pub escalated: usize,
    pub still_pending: usize,
    pub purged_payloads: u64,
}

fn ledger_to_u32(field: &str, value: i64) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("{field} out of u32 range: {value}"))
}

fn is_authorization_expired(latest_ledger: u32, signature_expiration_ledger: u32) -> bool {
    latest_ledger > signature_expiration_ledger.saturating_add(EXPIRATION_GRACE_LEDGERS)
}

/// Runs one zero-trust reconciliation cycle against PostgreSQL and public Stellar RPC.
///
/// Security invariant: this worker reads ONLY PostgreSQL and public Stellar RPC
/// (`getEvents` + `getTransaction`) with zero facilitator access, zero private keys,
/// and zero transaction hash hints.
pub async fn reconcile_once(
    db: &EncoreDb,
    rpc: &StellarRpcClient,
    cipher: Option<&PayloadCipher>,
    max_pages: u32,
) -> Result<ReconcileCycleStats, WorkerError> {
    let purged_payloads = db.purge_expired_payloads().await?;
    let pending = db
        .list_pending_for_reconcile(DEFAULT_RECONCILE_BATCH_LIMIT)
        .await?;

    let mut stats = ReconcileCycleStats {
        purged_payloads,
        ..ReconcileCycleStats::default()
    };

    for rec in pending {
        stats.checked += 1;

        let start_ledger = match ledger_to_u32("start_ledger", rec.start_ledger) {
            Ok(ledger) => ledger,
            Err(reason) => {
                tracing::warn!(
                    payment_id = %rec.payment_id,
                    %reason,
                    "escalating receipt with invalid start_ledger"
                );
                if db.mark_escalated(&rec.payment_id, &reason).await? {
                    stats.escalated += 1;
                }
                continue;
            }
        };

        let signature_expiration_ledger = match ledger_to_u32(
            "signature_expiration_ledger",
            rec.signature_expiration_ledger,
        ) {
            Ok(ledger) => ledger,
            Err(reason) => {
                tracing::warn!(
                    payment_id = %rec.payment_id,
                    %reason,
                    "escalating receipt with invalid signature_expiration_ledger"
                );
                if db.mark_escalated(&rec.payment_id, &reason).await? {
                    stats.escalated += 1;
                }
                continue;
            }
        };

        let expectation = PendingAuthExpectation {
            order_label: rec.payment_id.clone(),
            contract_id: rec.asset_contract.clone(),
            payer: rec.payer_address.clone(),
            recipient: rec.recipient_address.clone(),
            amount: i128::from(rec.amount_stroops),
            nonce: rec.auth_nonce,
            signature_expiration_ledger,
            auth_entry_fingerprint: rec.auth_entry_fingerprint.clone(),
            auth_intent_fingerprint: rec.auth_intent_fingerprint.clone(),
            start_ledger,
        };

        match reconcile_without_hash(rpc, &expectation, max_pages).await {
            Ok(report) => match report.outcome {
                ReconcileOutcome::Matched {
                    tx_hash,
                    ledger,
                    is_fee_bump,
                    exact_auth_xdr_match,
                } => {
                    if rec.execution_mode == "settle_before_compute" {
                        match db
                            .mark_paid_pending_execution(
                                &rec.payment_id,
                                &rec.network,
                                &tx_hash,
                                i64::from(ledger),
                                0,
                            )
                            .await
                        {
                            Ok(true) => {
                                stats.paid_pending_execution += 1;
                                tracing::info!(
                                    payment_id = %rec.payment_id,
                                    %tx_hash,
                                    ledger,
                                    is_fee_bump,
                                    exact_auth_xdr_match,
                                    "reconciled settle-before-compute payment on-chain"
                                );
                                if let Some(cipher) = cipher {
                                    match execute_paid_receipt(db, cipher, &rec).await {
                                        Ok(ExecutionOutcome::Completed) => stats.executed += 1,
                                        Ok(ExecutionOutcome::Failed) => stats.execution_failed += 1,
                                        Ok(ExecutionOutcome::Skipped) => {}
                                        Err(err) => {
                                            tracing::warn!(
                                                payment_id = %rec.payment_id,
                                                error = %err,
                                                "paid job execution error; stale recovery will retry"
                                            );
                                        }
                                    }
                                } else {
                                    tracing::warn!(
                                        payment_id = %rec.payment_id,
                                        "encryption key unavailable; paid job execution deferred"
                                    );
                                }
                            }
                            Ok(false) => {
                                stats.still_pending += 1;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    payment_id = %rec.payment_id,
                                    error = %err,
                                    "mark_paid_pending_execution failed for receipt; continuing batch"
                                );
                                stats.still_pending += 1;
                            }
                        }
                    } else {
                        match db
                            .mark_paid_atomic(
                                &rec.payment_id,
                                &rec.network,
                                &tx_hash,
                                i64::from(ledger),
                                0,
                            )
                            .await
                        {
                            Ok(updated) => {
                                tracing::info!(
                                    payment_id = %rec.payment_id,
                                    %tx_hash,
                                    ledger,
                                    is_fee_bump,
                                    exact_auth_xdr_match,
                                    updated,
                                    "reconciled pending payment on-chain"
                                );
                                if updated {
                                    stats.marked_paid += 1;
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    payment_id = %rec.payment_id,
                                    error = %err,
                                    "mark_paid_atomic failed for receipt; continuing batch"
                                );
                                stats.still_pending += 1;
                            }
                        }
                    }
                }
                ReconcileOutcome::Ambiguous { tx_hashes } => {
                    let reason = format!("ambiguous matches: {}", tx_hashes.join(","));
                    tracing::warn!(
                        payment_id = %rec.payment_id,
                        %reason,
                        "escalating ambiguous on-chain match without unlocking"
                    );
                    match db.mark_escalated(&rec.payment_id, &reason).await {
                        Ok(true) => stats.escalated += 1,
                        Ok(false) => {}
                        Err(err) => {
                            tracing::warn!(
                                payment_id = %rec.payment_id,
                                error = %err,
                                "mark_escalated failed for ambiguous receipt; continuing batch"
                            );
                            stats.still_pending += 1;
                        }
                    }
                }
                ReconcileOutcome::NotFound => {
                    if is_authorization_expired(
                        report.latest_ledger,
                        expectation.signature_expiration_ledger,
                    ) {
                        let reason = "authorization expired on ledger without matching transfer";
                        tracing::warn!(
                            payment_id = %rec.payment_id,
                            latest_ledger = report.latest_ledger,
                            signature_expiration_ledger = expectation.signature_expiration_ledger,
                            "{reason}"
                        );
                        match db.mark_escalated(&rec.payment_id, reason).await {
                            Ok(true) => stats.escalated += 1,
                            Ok(false) => {}
                            Err(err) => {
                                tracing::warn!(
                                    payment_id = %rec.payment_id,
                                    error = %err,
                                    "mark_escalated failed for expired receipt; continuing batch"
                                );
                                stats.still_pending += 1;
                            }
                        }
                    } else {
                        let _ = db.touch_reconcile_attempt(&rec.payment_id).await;
                        stats.still_pending += 1;
                    }
                }
                ReconcileOutcome::Incomplete { reason } => {
                    // An incomplete scan must not pin a receipt pending
                    // forever: once the authorization is expired on-ledger
                    // it can never settle, so escalate like NotFound does.
                    // Previously a never-settling twin stayed Incomplete
                    // (page budget) every cycle and blocked the batch.
                    if is_authorization_expired(
                        report.latest_ledger,
                        expectation.signature_expiration_ledger,
                    ) {
                        tracing::warn!(
                            payment_id = %rec.payment_id,
                            %reason,
                            latest_ledger = report.latest_ledger,
                            signature_expiration_ledger =
                                expectation.signature_expiration_ledger,
                            "escalating expired receipt after incomplete scan"
                        );
                        match db
                            .mark_escalated(
                                &rec.payment_id,
                                "authorization expired on ledger; scan incomplete",
                            )
                            .await
                        {
                            Ok(true) => stats.escalated += 1,
                            Ok(false) => {}
                            Err(err) => {
                                tracing::warn!(
                                    payment_id = %rec.payment_id,
                                    error = %err,
                                    "mark_escalated failed for expired receipt; continuing batch"
                                );
                                stats.still_pending += 1;
                            }
                        }
                    } else {
                        tracing::warn!(
                            payment_id = %rec.payment_id,
                            %reason,
                            "reconciliation incomplete; will retry next cycle"
                        );
                        let _ = db.touch_reconcile_attempt(&rec.payment_id).await;
                        stats.still_pending += 1;
                    }
                }
            },
            Err(err) => {
                tracing::warn!(
                    payment_id = %rec.payment_id,
                    error = %err,
                    "reconciliation RPC check failed for receipt; will retry next cycle"
                );
                let _ = db.touch_reconcile_attempt(&rec.payment_id).await;
                stats.still_pending += 1;
            }
        }
    }

    if let Some(cipher) = cipher {
        let stale = db
            .list_stale_paid_pending_executions(
                STALE_EXECUTION_BATCH_LIMIT,
                EXECUTION_LEASE_SECONDS,
            )
            .await?;
        for rec in stale {
            match db
                .claim_stale_paid_execution(&rec.payment_id, EXECUTION_LEASE_SECONDS)
                .await
            {
                Ok(true) => {
                    stats.stale_claimed += 1;
                    match execute_paid_receipt(db, cipher, &rec).await {
                        Ok(ExecutionOutcome::Completed) => stats.executed += 1,
                        Ok(ExecutionOutcome::Failed) => stats.execution_failed += 1,
                        Ok(ExecutionOutcome::Skipped) => {}
                        Err(err) => {
                            tracing::warn!(
                                payment_id = %rec.payment_id,
                                error = %err,
                                "stale paid job execution error; will retry next cycle"
                            );
                        }
                    }
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        payment_id = %rec.payment_id,
                        error = %err,
                        "claim_stale_paid_execution failed; will retry next cycle"
                    );
                }
            }
        }
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::{ReconcileCycleStats, is_authorization_expired, ledger_to_u32};

    #[test]
    fn ledger_conversion_rejects_negative_and_overflow() {
        assert_eq!(ledger_to_u32("start_ledger", 0), Ok(0));
        assert_eq!(
            ledger_to_u32("start_ledger", i64::from(u32::MAX)),
            Ok(u32::MAX)
        );
        assert!(ledger_to_u32("start_ledger", -1).is_err());
        assert!(ledger_to_u32("start_ledger", i64::from(u32::MAX) + 1).is_err());
    }

    #[test]
    fn expiration_check_respects_grace_window_without_overflow() {
        assert!(!is_authorization_expired(100, 100));
        assert!(!is_authorization_expired(102, 100));
        assert!(is_authorization_expired(103, 100));
        assert!(!is_authorization_expired(u32::MAX, u32::MAX));
        assert!(!is_authorization_expired(u32::MAX, u32::MAX - 2));
    }

    #[test]
    fn stats_default_is_zeroed() {
        let stats = ReconcileCycleStats::default();
        assert_eq!(stats.checked, 0);
        assert_eq!(stats.marked_paid, 0);
        assert_eq!(stats.escalated, 0);
        assert_eq!(stats.still_pending, 0);
        assert_eq!(stats.purged_payloads, 0);
    }
}
