use encore_db::{EncoreDb, ReceiptRecord};
use encore_receipt::{PayloadCipher, compute_job_result_bytes, compute_sha256_hex};

use crate::WorkerError;

pub const EXECUTION_LEASE_SECONDS: i64 = 15;
pub const STALE_EXECUTION_BATCH_LIMIT: i64 = 20;
pub const MAX_EXECUTION_ERROR_CHARS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionOutcome {
    Completed,
    Failed,
    Skipped,
}

fn truncate_reason(reason: &str) -> String {
    reason.chars().take(MAX_EXECUTION_ERROR_CHARS).collect()
}

pub fn decrypt_stored_request_body(
    cipher: &PayloadCipher,
    rec: &ReceiptRecord,
) -> Result<Vec<u8>, String> {
    let ciphertext = rec
        .request_body_ciphertext
        .as_deref()
        .ok_or_else(|| "missing encrypted request body".to_string())?;
    let nonce = rec
        .request_body_nonce
        .as_deref()
        .ok_or_else(|| "missing request body nonce".to_string())?;
    let aad = format!("request_body:{}", rec.payment_id);
    let body = cipher
        .decrypt(ciphertext, nonce, &aad)
        .map_err(|err| err.to_string())?;
    if let Some(expected) = rec.request_body_sha256.as_deref()
        && compute_sha256_hex(&body) != expected
    {
        return Err("request body digest mismatch".to_string());
    }
    Ok(body)
}

/// Executes a settled `settle_before_compute` receipt exactly once.
///
/// The caller must already own the single-flight claim (`paid_pending_execution`
/// transition or `claim_stale_paid_execution`). This function never touches the
/// facilitator and never triggers a second settlement: it only computes the
/// deterministic job result from the stored request body, encrypts it and stores
/// the payload on the receipt.
pub async fn execute_paid_receipt(
    db: &EncoreDb,
    cipher: &PayloadCipher,
    rec: &ReceiptRecord,
) -> Result<ExecutionOutcome, WorkerError> {
    if rec.execution_mode != "settle_before_compute" || rec.payload_ready {
        return Ok(ExecutionOutcome::Skipped);
    }

    let prepared = decrypt_stored_request_body(cipher, rec)
        .and_then(|body| compute_job_result_bytes(&rec.payment_id, &rec.request_fingerprint, &body))
        .and_then(|result_bytes| {
            cipher
                .encrypt(&result_bytes, &rec.payment_id)
                .map(|enc| (enc.ciphertext, enc.nonce, enc.sha256_hex))
                .map_err(|err| err.to_string())
        });

    let (ciphertext, nonce, sha256_hex) = match prepared {
        Ok(value) => value,
        Err(reason) => {
            let reason = truncate_reason(&reason);
            tracing::warn!(
                payment_id = %rec.payment_id,
                %reason,
                "paid job execution failed; marking paid_upstream_failed without repayment"
            );
            db.fail_paid_execution(&rec.payment_id, &reason).await?;
            let _ = db.complete_reservation(&rec.payment_id).await;
            return Ok(ExecutionOutcome::Failed);
        }
    };

    let updated = db
        .complete_paid_execution(&rec.payment_id, &ciphertext, &nonce, &sha256_hex)
        .await?;
    if updated {
        let _ = db.complete_reservation(&rec.payment_id).await;
        tracing::info!(payment_id = %rec.payment_id, "paid job execution completed");
        Ok(ExecutionOutcome::Completed)
    } else {
        Ok(ExecutionOutcome::Skipped)
    }
}
