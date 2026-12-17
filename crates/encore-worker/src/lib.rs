use encore_db::EncoreDb;
use encore_stellar::{
    PendingAuthExpectation, ReconcileOutcome, StellarRpcClient, reconcile_without_hash,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
                } => match db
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
                },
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
                    tracing::warn!(
                        payment_id = %rec.payment_id,
                        %reason,
                        "reconciliation incomplete; will retry next cycle"
                    );
                    let _ = db.touch_reconcile_attempt(&rec.payment_id).await;
                    stats.still_pending += 1;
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
