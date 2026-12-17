use chrono::{Duration, Utc};
use encore_receipt::ReceiptStatus;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use crate::error::DbError;
use crate::models::{ChallengeRecord, LockReceiptResult, NewPendingReceipt, ReceiptRecord};

const RECEIPT_COLUMNS: &str = "\
    payment_id, payer_address, recipient_address, network, asset_contract, \
    amount_stroops, request_fingerprint, auth_nonce, signature_expiration_ledger, \
    auth_entry_fingerprint, auth_intent_fingerprint, start_ledger, status, \
    payload_ciphertext, payload_nonce, payload_sha256, settled_tx_hash, \
    settled_ledger, settled_op_index, compute_count, recovery_count, \
    last_error, created_at, updated_at, payload_expires_at";

const CHALLENGE_COLUMNS: &str = "\
    challenge_nonce, payment_id, payer_address, domain, expires_at, consumed_at, created_at";

#[derive(Debug, Clone)]
pub struct EncoreDb {
    pool: PgPool,
}

impl EncoreDb {
    pub async fn connect(database_url: &str) -> Result<Self, DbError> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub async fn migrate(&self) -> Result<(), DbError> {
        sqlx::migrate!("../../db/migrations")
            .run(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn lock_pending_receipt(
        &self,
        input: &NewPendingReceipt,
    ) -> Result<LockReceiptResult, DbError> {
        let mut tx = self.pool.begin().await?;

        let select_sql =
            format!("SELECT {RECEIPT_COLUMNS} FROM receipts WHERE payment_id = $1 FOR UPDATE");
        let existing = sqlx::query_as::<_, ReceiptRecord>(&select_sql)
            .bind(&input.payment_id)
            .fetch_optional(&mut *tx)
            .await?;

        if let Some(record) = existing {
            tx.commit().await?;
            if record.request_fingerprint == input.request_fingerprint {
                return Ok(LockReceiptResult::Existing(record));
            }
            return Err(DbError::RequestConflict {
                payment_id: input.payment_id.clone(),
            });
        }

        let clamped_retention = input.retention_seconds.clamp(-86_400, 31_536_000);
        let payload_expires_at = Utc::now() + Duration::seconds(clamped_retention);
        let insert_sql = format!(
            "INSERT INTO receipts (
                payment_id, payer_address, recipient_address, network, asset_contract,
                amount_stroops, request_fingerprint, auth_nonce, signature_expiration_ledger,
                auth_entry_fingerprint, auth_intent_fingerprint, start_ledger, status,
                payload_ciphertext, payload_nonce, payload_sha256, payload_expires_at
            ) VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9,
                $10, $11, $12, $13,
                $14, $15, $16, $17
            )
            RETURNING {RECEIPT_COLUMNS}"
        );

        let insert_res = sqlx::query_as::<_, ReceiptRecord>(&insert_sql)
            .bind(&input.payment_id)
            .bind(&input.payer_address)
            .bind(&input.recipient_address)
            .bind(&input.network)
            .bind(&input.asset_contract)
            .bind(input.amount_stroops)
            .bind(&input.request_fingerprint)
            .bind(input.auth_nonce)
            .bind(input.signature_expiration_ledger)
            .bind(&input.auth_entry_fingerprint)
            .bind(&input.auth_intent_fingerprint)
            .bind(input.start_ledger)
            .bind(ReceiptStatus::PendingSettle.as_str())
            .bind(&input.payload_ciphertext)
            .bind(&input.payload_nonce)
            .bind(&input.payload_sha256)
            .bind(payload_expires_at)
            .fetch_one(&mut *tx)
            .await;

        match insert_res {
            Ok(created) => {
                tx.commit().await?;
                Ok(LockReceiptResult::Created(created))
            }
            Err(err) => {
                let _ = tx.rollback().await;
                if let sqlx::Error::Database(db_err) = &err
                    && db_err.code().as_deref() == Some("23505")
                {
                    let constraint = db_err.constraint().unwrap_or("");
                    if constraint == "receipts_pkey"
                        && let Some(record) = self.get_receipt(&input.payment_id).await?
                    {
                        if record.request_fingerprint == input.request_fingerprint {
                            return Ok(LockReceiptResult::Existing(record));
                        }
                        return Err(DbError::RequestConflict {
                            payment_id: input.payment_id.clone(),
                        });
                    }

                    let detail = if constraint.is_empty() {
                        db_err.message().to_owned()
                    } else {
                        constraint.to_owned()
                    };
                    return Err(DbError::DuplicateAuthorization(detail));
                }
                Err(DbError::Sqlx(err))
            }
        }
    }

    pub async fn get_receipt(&self, payment_id: &str) -> Result<Option<ReceiptRecord>, DbError> {
        let sql = format!("SELECT {RECEIPT_COLUMNS} FROM receipts WHERE payment_id = $1");
        let record = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(payment_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(record)
    }

    pub async fn mark_unknown_do_not_repay(
        &self,
        payment_id: &str,
        note: Option<&str>,
    ) -> Result<ReceiptRecord, DbError> {
        let sql = format!(
            "UPDATE receipts
            SET status = $2,
                last_error = COALESCE($3, last_error),
                updated_at = NOW()
            WHERE payment_id = $1
              AND status IN ('pending_settle', 'unknown_do_not_repay')
            RETURNING {RECEIPT_COLUMNS}"
        );

        let updated = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(payment_id)
            .bind(ReceiptStatus::UnknownDoNotRepay.as_str())
            .bind(note)
            .fetch_optional(&self.pool)
            .await?;

        if let Some(record) = updated {
            return Ok(record);
        }

        match self.get_receipt(payment_id).await? {
            None => Err(DbError::NotFound(payment_id.to_owned())),
            Some(existing) => Err(DbError::InvalidState(format!(
                "cannot mark payment {payment_id} unknown_do_not_repay from status {}",
                existing.status
            ))),
        }
    }

    pub async fn mark_paid_atomic(
        &self,
        payment_id: &str,
        network: &str,
        tx_hash: &str,
        ledger: i64,
        op_index: i32,
    ) -> Result<bool, DbError> {
        let res = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                settled_tx_hash = $3,
                settled_ledger = $4,
                settled_op_index = $5,
                last_error = NULL,
                updated_at = NOW()
            WHERE payment_id = $1
              AND network = $6
              AND status IN ('pending_settle', 'unknown_do_not_repay')",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::Paid.as_str())
        .bind(tx_hash)
        .bind(ledger)
        .bind(op_index)
        .bind(network)
        .execute(&self.pool)
        .await;

        match res {
            Ok(done) => Ok(done.rows_affected() == 1),
            Err(err) => {
                if let sqlx::Error::Database(db_err) = &err
                    && db_err.code().as_deref() == Some("23505")
                {
                    let detail = db_err
                        .constraint()
                        .unwrap_or("uq_receipts_network_tx_op")
                        .to_owned();
                    return Err(DbError::DuplicateAuthorization(detail));
                }
                Err(DbError::Sqlx(err))
            }
        }
    }

    pub async fn mark_escalated(&self, payment_id: &str, reason: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                last_error = $3,
                updated_at = NOW()
            WHERE payment_id = $1
              AND status IN ('pending_settle', 'unknown_do_not_repay')",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::Escalated.as_str())
        .bind(reason)
        .execute(&self.pool)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    pub async fn list_pending_for_reconcile(
        &self,
        limit: i64,
    ) -> Result<Vec<ReceiptRecord>, DbError> {
        let sql = format!(
            "SELECT {RECEIPT_COLUMNS}
            FROM receipts
            WHERE status IN ('pending_settle', 'unknown_do_not_repay')
            ORDER BY updated_at ASC, created_at ASC
            LIMIT $1"
        );

        let rows = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn touch_reconcile_attempt(&self, payment_id: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE receipts
            SET updated_at = NOW()
            WHERE payment_id = $1
              AND status IN ('pending_settle', 'unknown_do_not_repay')",
        )
        .bind(payment_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_recovery_challenge(
        &self,
        payment_id: &str,
        payer_address: &str,
        domain: &str,
        ttl_seconds: i64,
    ) -> Result<ChallengeRecord, DbError> {
        let challenge_nonce = Uuid::new_v4().to_string();
        let clamped_ttl = ttl_seconds.clamp(1, 3_600);
        let expires_at = Utc::now() + Duration::seconds(clamped_ttl);

        // Bound active rows per receipt (prevents CWE-770 recovery_challenges table flooding).
        sqlx::query(
            "DELETE FROM recovery_challenges
            WHERE payment_id = $1 AND (consumed_at IS NULL OR expires_at <= NOW())",
        )
        .bind(payment_id)
        .execute(&self.pool)
        .await?;

        let sql = format!(
            "INSERT INTO recovery_challenges (
                challenge_nonce, payment_id, payer_address, domain, expires_at
            ) VALUES ($1, $2, $3, $4, $5)
            RETURNING {CHALLENGE_COLUMNS}"
        );

        let res = sqlx::query_as::<_, ChallengeRecord>(&sql)
            .bind(&challenge_nonce)
            .bind(payment_id)
            .bind(payer_address)
            .bind(domain)
            .bind(expires_at)
            .fetch_one(&self.pool)
            .await;

        match res {
            Ok(record) => Ok(record),
            Err(err) => {
                if let sqlx::Error::Database(db_err) = &err
                    && db_err.code().as_deref() == Some("23503")
                {
                    return Err(DbError::NotFound(payment_id.to_owned()));
                }
                Err(DbError::Sqlx(err))
            }
        }
    }

    pub async fn consume_recovery_challenge(
        &self,
        challenge_nonce: &str,
        payment_id: &str,
        payer_address: &str,
        domain: &str,
    ) -> Result<ChallengeRecord, DbError> {
        let sql = format!(
            "UPDATE recovery_challenges
            SET consumed_at = NOW()
            WHERE challenge_nonce = $1
              AND payment_id = $2
              AND payer_address = $3
              AND domain = $4
              AND consumed_at IS NULL
              AND expires_at > NOW()
            RETURNING {CHALLENGE_COLUMNS}"
        );

        let consumed = sqlx::query_as::<_, ChallengeRecord>(&sql)
            .bind(challenge_nonce)
            .bind(payment_id)
            .bind(payer_address)
            .bind(domain)
            .fetch_optional(&self.pool)
            .await?;

        consumed.ok_or_else(|| DbError::ChallengeInvalid(challenge_nonce.to_owned()))
    }

    pub async fn increment_recovery_count(
        &self,
        payment_id: &str,
    ) -> Result<ReceiptRecord, DbError> {
        let sql = format!(
            "UPDATE receipts
            SET recovery_count = recovery_count + 1,
                updated_at = NOW()
            WHERE payment_id = $1
            RETURNING {RECEIPT_COLUMNS}"
        );

        let updated = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(payment_id)
            .fetch_optional(&self.pool)
            .await?;

        updated.ok_or_else(|| DbError::NotFound(payment_id.to_owned()))
    }

    pub async fn purge_expired_payloads(&self) -> Result<u64, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET payload_ciphertext = NULL,
                payload_nonce = NULL,
                updated_at = NOW()
            WHERE payload_expires_at <= NOW()
              AND payload_ciphertext IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;

        Ok(done.rows_affected())
    }
}
