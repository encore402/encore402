use chrono::{Duration, Utc};
use encore_receipt::ReceiptStatus;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use crate::error::DbError;
use crate::models::{
    ChallengeRecord, LockReceiptResult, NewPaymentReservation, NewPendingReceipt,
    PaymentReservation, ReceiptRecord, ReserveReservationResult, TenantApiKeyRecord,
    TenantAuthChallengeRecord, TenantRecord, TenantStats,
};

const RECEIPT_COLUMNS: &str = "\
    payment_id, payer_address, recipient_address, network, asset_contract, \
    amount_stroops, request_fingerprint, auth_nonce, signature_expiration_ledger, \
    auth_entry_fingerprint, auth_intent_fingerprint, start_ledger, status, \
    execution_mode, compute_units, payload_ready, \
    payload_ciphertext, payload_nonce, payload_sha256, \
    request_body_ciphertext, request_body_nonce, request_body_sha256, \
    execution_claimed_at, execution_attempts, settled_tx_hash, \
    settled_ledger, settled_op_index, compute_count, recovery_count, \
    last_error, created_at, updated_at, payload_expires_at, tenant_id, status_history";

const RESERVATION_COLUMNS: &str = "\
    reservation_id, payment_id, auth_entry_fingerprint, payer_address, auth_nonce, \
    request_fingerprint, execution_mode, compute_units, status, expires_at, created_at, updated_at";

const CHALLENGE_COLUMNS: &str = "\
    challenge_nonce, payment_id, payer_address, domain, expires_at, consumed_at, created_at";

const TENANT_COLUMNS: &str = "\
    tenant_id, wallet_address, wallet_provider, display_name, seller_pay_to, \
    payload_retention_seconds, created_at, last_seen_at";

const QUALIFIED_TENANT_COLUMNS: &str = "\
    t.tenant_id, t.wallet_address, t.wallet_provider, t.display_name, t.seller_pay_to, \
    t.payload_retention_seconds, t.created_at, t.last_seen_at";

const TENANT_CHALLENGE_COLUMNS: &str = "\
    nonce, wallet_address, domain, expires_at, consumed_at, created_at";

const TENANT_API_KEY_COLUMNS: &str = "\
    key_id, tenant_id, label, key_prefix, key_hash, revoked_at, created_at";

pub const MAX_ACTIVE_TENANT_API_KEYS: i64 = 20;
pub const MAX_ACTIVE_DEMO_API_KEYS: i64 = 1;

pub fn is_demo_wallet_provider(provider: &str) -> bool {
    let p = provider.trim();
    p.eq_ignore_ascii_case("guest_testnet") || p.eq_ignore_ascii_case("demo")
}

pub fn max_active_api_keys_for_provider(provider: &str) -> i64 {
    if is_demo_wallet_provider(provider) {
        MAX_ACTIVE_DEMO_API_KEYS
    } else {
        MAX_ACTIVE_TENANT_API_KEYS
    }
}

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
                execution_mode, compute_units, compute_count, payload_ready,
                payload_ciphertext, payload_nonce, payload_sha256,
                request_body_ciphertext, request_body_nonce, request_body_sha256,
                payload_expires_at, status_history
            ) VALUES (
                $1, $2, $3, $4, $5,
                $6, $7, $8, $9,
                $10, $11, $12, $13,
                $14, $15, $16, $17,
                $18, $19, $20,
                $21, $22, $23, $24,
                jsonb_build_array(jsonb_build_object('status', $13::text, 'at', NOW()))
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
            .bind(&input.execution_mode)
            .bind(input.compute_units)
            .bind(input.compute_count)
            .bind(input.payload_ready)
            .bind(&input.payload_ciphertext)
            .bind(&input.payload_nonce)
            .bind(&input.payload_sha256)
            .bind(&input.request_body_ciphertext)
            .bind(&input.request_body_nonce)
            .bind(&input.request_body_sha256)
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

    pub async fn reserve_payment(
        &self,
        input: &NewPaymentReservation,
    ) -> Result<ReserveReservationResult, DbError> {
        for _ in 0..3 {
            let mut tx = self.pool.begin().await?;

            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(&input.payer_address)
                .execute(&mut *tx)
                .await?;

            sqlx::query(
                "UPDATE payment_reservations
                SET status = 'expired', updated_at = NOW()
                WHERE status = 'active' AND expires_at <= NOW()",
            )
            .execute(&mut *tx)
            .await?;

            let existing_sql = format!(
                "SELECT {RESERVATION_COLUMNS} FROM payment_reservations
                WHERE payment_id = $1 FOR UPDATE"
            );
            let existing = sqlx::query_as::<_, PaymentReservation>(&existing_sql)
                .bind(&input.payment_id)
                .fetch_optional(&mut *tx)
                .await?;

            if let Some(existing) = existing {
                if existing.request_fingerprint != input.request_fingerprint {
                    tx.commit().await?;
                    return Ok(ReserveReservationResult::DifferentRequest(existing));
                }

                match existing.status.as_str() {
                    "released" | "expired" => {
                        let active: i64 = sqlx::query_scalar(
                            "SELECT COUNT(*) FROM payment_reservations
                            WHERE payer_address = $1 AND status = 'active' AND expires_at > NOW()",
                        )
                        .bind(&input.payer_address)
                        .fetch_one(&mut *tx)
                        .await?;
                        if active >= input.max_active_per_payer {
                            tx.commit().await?;
                            return Ok(ReserveReservationResult::PayerLimitReached {
                                active,
                                max_active: input.max_active_per_payer,
                            });
                        }

                        let expires_at =
                            Utc::now() + Duration::seconds(input.ttl_seconds.clamp(1, 3_600));
                        let resurrect_sql = format!(
                            "UPDATE payment_reservations
                            SET auth_entry_fingerprint = $2,
                                payer_address = $3,
                                auth_nonce = $4,
                                execution_mode = $5,
                                compute_units = $6,
                                status = 'active',
                                expires_at = $7,
                                updated_at = NOW()
                            WHERE reservation_id = $1
                            RETURNING {RESERVATION_COLUMNS}"
                        );
                        let resurrected = sqlx::query_as::<_, PaymentReservation>(&resurrect_sql)
                            .bind(existing.reservation_id)
                            .bind(&input.auth_entry_fingerprint)
                            .bind(&input.payer_address)
                            .bind(input.auth_nonce)
                            .bind(&input.execution_mode)
                            .bind(input.compute_units)
                            .bind(expires_at)
                            .fetch_one(&mut *tx)
                            .await;
                        match resurrected {
                            Ok(rec) => {
                                tx.commit().await?;
                                return Ok(ReserveReservationResult::Reserved(rec));
                            }
                            Err(err) => {
                                let _ = tx.rollback().await;
                                if is_unique_violation(&err) {
                                    let detail =
                                        unique_constraint_name(&err, "payment_reservations");
                                    return Ok(ReserveReservationResult::DuplicateAuthorization(
                                        detail,
                                    ));
                                }
                                return Err(DbError::Sqlx(err));
                            }
                        }
                    }
                    _ => {
                        tx.commit().await?;
                        return Ok(ReserveReservationResult::SameRequestInFlight(existing));
                    }
                }
            }

            let auth_conflict_sql = format!(
                "SELECT {RESERVATION_COLUMNS} FROM payment_reservations
                WHERE auth_entry_fingerprint = $1
                   OR (payer_address = $2 AND auth_nonce = $3)
                LIMIT 1"
            );
            let auth_conflict = sqlx::query_as::<_, PaymentReservation>(&auth_conflict_sql)
                .bind(&input.auth_entry_fingerprint)
                .bind(&input.payer_address)
                .bind(input.auth_nonce)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(conflict) = auth_conflict {
                tx.commit().await?;
                return Ok(ReserveReservationResult::DuplicateAuthorization(format!(
                    "authorization already reserved by payment_id {}",
                    conflict.payment_id
                )));
            }

            let active: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM payment_reservations
                WHERE payer_address = $1 AND status = 'active' AND expires_at > NOW()",
            )
            .bind(&input.payer_address)
            .fetch_one(&mut *tx)
            .await?;
            if active >= input.max_active_per_payer {
                tx.commit().await?;
                return Ok(ReserveReservationResult::PayerLimitReached {
                    active,
                    max_active: input.max_active_per_payer,
                });
            }

            let expires_at = Utc::now() + Duration::seconds(input.ttl_seconds.clamp(1, 3_600));
            let insert_sql = format!(
                "INSERT INTO payment_reservations (
                    payment_id, auth_entry_fingerprint, payer_address, auth_nonce,
                    request_fingerprint, execution_mode, compute_units, status, expires_at
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'active', $8)
                RETURNING {RESERVATION_COLUMNS}"
            );
            let inserted = sqlx::query_as::<_, PaymentReservation>(&insert_sql)
                .bind(&input.payment_id)
                .bind(&input.auth_entry_fingerprint)
                .bind(&input.payer_address)
                .bind(input.auth_nonce)
                .bind(&input.request_fingerprint)
                .bind(&input.execution_mode)
                .bind(input.compute_units)
                .bind(expires_at)
                .fetch_one(&mut *tx)
                .await;

            match inserted {
                Ok(rec) => {
                    tx.commit().await?;
                    return Ok(ReserveReservationResult::Reserved(rec));
                }
                Err(err) => {
                    let _ = tx.rollback().await;
                    if is_unique_violation(&err) {
                        continue;
                    }
                    return Err(DbError::Sqlx(err));
                }
            }
        }

        Err(DbError::InvalidState(format!(
            "could not resolve reservation conflict for payment_id {}",
            input.payment_id
        )))
    }

    pub async fn mark_reservation_claimed(&self, payment_id: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE payment_reservations
            SET status = 'claimed', updated_at = NOW()
            WHERE payment_id = $1 AND status = 'active'",
        )
        .bind(payment_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn complete_reservation(&self, payment_id: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE payment_reservations
            SET status = 'completed', updated_at = NOW()
            WHERE payment_id = $1 AND status IN ('active', 'claimed')",
        )
        .bind(payment_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn release_reservation(&self, payment_id: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE payment_reservations
            SET status = 'released', updated_at = NOW()
            WHERE payment_id = $1 AND status = 'active'",
        )
        .bind(payment_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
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
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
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
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
                settled_tx_hash = $3,
                settled_ledger = $4,
                settled_op_index = $5,
                last_error = NULL,
                updated_at = NOW()
            WHERE payment_id = $1
              AND network = $6
              AND execution_mode = 'compute_before_settle'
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

    pub async fn mark_paid_pending_execution(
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
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
                settled_tx_hash = $3,
                settled_ledger = $4,
                settled_op_index = $5,
                execution_claimed_at = NOW(),
                execution_attempts = execution_attempts + 1,
                last_error = NULL,
                updated_at = NOW()
            WHERE payment_id = $1
              AND network = $6
              AND execution_mode = 'settle_before_compute'
              AND status IN ('pending_settle', 'unknown_do_not_repay')",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::PaidPendingExecution.as_str())
        .bind(tx_hash)
        .bind(ledger)
        .bind(op_index)
        .bind(network)
        .execute(&self.pool)
        .await;

        match res {
            Ok(done) => Ok(done.rows_affected() == 1),
            Err(err) => {
                if is_unique_violation(&err) {
                    let detail = unique_constraint_name(&err, "uq_receipts_network_tx_op");
                    return Err(DbError::DuplicateAuthorization(detail));
                }
                Err(DbError::Sqlx(err))
            }
        }
    }

    pub async fn complete_paid_execution(
        &self,
        payment_id: &str,
        payload_ciphertext: &[u8],
        payload_nonce: &[u8],
        payload_sha256: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
                payload_ciphertext = $3,
                payload_nonce = $4,
                payload_sha256 = $5,
                payload_ready = TRUE,
                compute_count = compute_count + 1,
                last_error = NULL,
                updated_at = NOW()
            WHERE payment_id = $1
              AND status = $6
              AND payload_ready = FALSE",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::Paid.as_str())
        .bind(payload_ciphertext)
        .bind(payload_nonce)
        .bind(payload_sha256)
        .bind(ReceiptStatus::PaidPendingExecution.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn fail_paid_execution(
        &self,
        payment_id: &str,
        reason: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
                payload_ready = FALSE,
                last_error = $3,
                updated_at = NOW()
            WHERE payment_id = $1
              AND status = $4",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::PaidUpstreamFailed.as_str())
        .bind(reason)
        .bind(ReceiptStatus::PaidPendingExecution.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn claim_paid_execution_retry(&self, payment_id: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
                execution_claimed_at = NOW(),
                execution_attempts = execution_attempts + 1,
                last_error = NULL,
                updated_at = NOW()
            WHERE payment_id = $1
              AND status = $3
              AND execution_mode = 'settle_before_compute'
              AND payload_ready = FALSE",
        )
        .bind(payment_id)
        .bind(ReceiptStatus::PaidPendingExecution.as_str())
        .bind(ReceiptStatus::PaidUpstreamFailed.as_str())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn list_stale_paid_pending_executions(
        &self,
        limit: i64,
        stale_after_seconds: i64,
    ) -> Result<Vec<ReceiptRecord>, DbError> {
        let sql = format!(
            "SELECT {RECEIPT_COLUMNS}
            FROM receipts
            WHERE status = $1
              AND execution_mode = 'settle_before_compute'
              AND payload_ready = FALSE
              AND (
                  execution_claimed_at IS NULL
                  OR execution_claimed_at <= NOW() - ($2 * INTERVAL '1 second')
              )
            ORDER BY updated_at ASC
            LIMIT $3"
        );
        let rows = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(ReceiptStatus::PaidPendingExecution.as_str())
            .bind(stale_after_seconds.clamp(1, 86_400))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn claim_stale_paid_execution(
        &self,
        payment_id: &str,
        stale_after_seconds: i64,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET execution_claimed_at = NOW(),
                execution_attempts = execution_attempts + 1,
                updated_at = NOW()
            WHERE payment_id = $1
              AND status = 'paid_pending_execution'
              AND payload_ready = FALSE
              AND (
                  execution_claimed_at IS NULL
                  OR execution_claimed_at <= NOW() - ($2 * INTERVAL '1 second')
              )",
        )
        .bind(payment_id)
        .bind(stale_after_seconds.clamp(1, 86_400))
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    pub async fn mark_escalated(&self, payment_id: &str, reason: &str) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET status = $2,
                status_history = CASE WHEN status = $2::text THEN status_history ELSE status_history || jsonb_build_array(jsonb_build_object('status', $2::text, 'at', NOW())) END,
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

    pub async fn upsert_tenant(
        &self,
        wallet_address: &str,
        wallet_provider: &str,
        default_seller_pay_to: &str,
        default_retention_seconds: i64,
    ) -> Result<TenantRecord, DbError> {
        let hex_8bytes = &Uuid::new_v4().simple().to_string()[..16];
        let tenant_id = format!("ten_{hex_8bytes}");
        let display_name = default_workspace_display_name(wallet_address);
        let retention = default_retention_seconds.clamp(60, 3_600);

        let sql = format!(
            "INSERT INTO tenants (
                tenant_id, wallet_address, wallet_provider, display_name,
                seller_pay_to, payload_retention_seconds
            ) VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (wallet_address) DO UPDATE
                SET last_seen_at = NOW(),
                    wallet_provider = EXCLUDED.wallet_provider
            RETURNING {TENANT_COLUMNS}"
        );

        let record = sqlx::query_as::<_, TenantRecord>(&sql)
            .bind(&tenant_id)
            .bind(wallet_address)
            .bind(wallet_provider)
            .bind(&display_name)
            .bind(default_seller_pay_to)
            .bind(retention)
            .fetch_one(&self.pool)
            .await?;

        Ok(record)
    }

    pub async fn get_tenant_by_id(&self, tenant_id: &str) -> Result<Option<TenantRecord>, DbError> {
        let sql = format!("SELECT {TENANT_COLUMNS} FROM tenants WHERE tenant_id = $1");
        let record = sqlx::query_as::<_, TenantRecord>(&sql)
            .bind(tenant_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(record)
    }

    pub async fn update_tenant_settings(
        &self,
        tenant_id: &str,
        display_name: Option<&str>,
        seller_pay_to: Option<&str>,
        payload_retention_seconds: Option<i64>,
    ) -> Result<Option<TenantRecord>, DbError> {
        let clamped_retention = payload_retention_seconds.map(|s| s.clamp(60, 3_600));
        let sql = format!(
            "UPDATE tenants
            SET display_name = COALESCE($2, display_name),
                seller_pay_to = COALESCE($3, seller_pay_to),
                payload_retention_seconds = COALESCE($4, payload_retention_seconds),
                last_seen_at = NOW()
            WHERE tenant_id = $1
            RETURNING {TENANT_COLUMNS}"
        );

        let updated = sqlx::query_as::<_, TenantRecord>(&sql)
            .bind(tenant_id)
            .bind(display_name)
            .bind(seller_pay_to)
            .bind(clamped_retention)
            .fetch_optional(&self.pool)
            .await?;
        Ok(updated)
    }

    pub async fn create_tenant_auth_challenge(
        &self,
        wallet_address: &str,
        domain: &str,
        ttl_seconds: i64,
    ) -> Result<TenantAuthChallengeRecord, DbError> {
        let nonce = Uuid::new_v4().to_string();
        let clamped_ttl = ttl_seconds.clamp(1, 300);
        let expires_at = Utc::now() + Duration::seconds(clamped_ttl);

        // Prune unconsumed/expired challenges for wallet_address first (prevents CWE-770 flooding).
        sqlx::query(
            "DELETE FROM tenant_auth_challenges
            WHERE wallet_address = $1 AND (consumed_at IS NULL OR expires_at <= NOW())",
        )
        .bind(wallet_address)
        .execute(&self.pool)
        .await?;

        let sql = format!(
            "INSERT INTO tenant_auth_challenges (
                nonce, wallet_address, domain, expires_at
            ) VALUES ($1, $2, $3, $4)
            RETURNING {TENANT_CHALLENGE_COLUMNS}"
        );

        let record = sqlx::query_as::<_, TenantAuthChallengeRecord>(&sql)
            .bind(&nonce)
            .bind(wallet_address)
            .bind(domain)
            .bind(expires_at)
            .fetch_one(&self.pool)
            .await?;

        Ok(record)
    }

    pub async fn consume_tenant_auth_challenge(
        &self,
        nonce: &str,
        wallet_address: &str,
        domain: &str,
    ) -> Result<TenantAuthChallengeRecord, DbError> {
        let sql = format!(
            "UPDATE tenant_auth_challenges
            SET consumed_at = NOW()
            WHERE nonce = $1
              AND wallet_address = $2
              AND domain = $3
              AND consumed_at IS NULL
              AND expires_at > NOW()
            RETURNING {TENANT_CHALLENGE_COLUMNS}"
        );

        let consumed = sqlx::query_as::<_, TenantAuthChallengeRecord>(&sql)
            .bind(nonce)
            .bind(wallet_address)
            .bind(domain)
            .fetch_optional(&self.pool)
            .await?;

        consumed.ok_or_else(|| DbError::ChallengeInvalid(nonce.to_owned()))
    }

    pub async fn attach_receipt_to_tenant(
        &self,
        payment_id: &str,
        tenant_id: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE receipts
            SET tenant_id = $2
            WHERE payment_id = $1
              AND tenant_id IS NULL",
        )
        .bind(payment_id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    pub async fn list_tenant_receipts(
        &self,
        tenant_id: &str,
        limit: i64,
    ) -> Result<Vec<ReceiptRecord>, DbError> {
        let clamped_limit = limit.clamp(1, 100);
        let sql = format!(
            "SELECT {RECEIPT_COLUMNS}
            FROM receipts
            WHERE tenant_id = $1
            ORDER BY created_at DESC
            LIMIT $2"
        );

        let rows = sqlx::query_as::<_, ReceiptRecord>(&sql)
            .bind(tenant_id)
            .bind(clamped_limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn create_tenant_api_key(
        &self,
        tenant_id: &str,
        label: &str,
        key_prefix: &str,
        key_hash: &str,
    ) -> Result<TenantApiKeyRecord, DbError> {
        let mut tx = self.pool.begin().await?;

        // Serialize per-tenant key creation and enforce provider-specific cap
        // (Demo User accounts: max 1 active key; real Stellar wallets: max 20 active keys).
        let wallet_provider: Option<String> = sqlx::query_scalar(
            "SELECT wallet_provider FROM tenants WHERE tenant_id = $1 FOR UPDATE",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(wallet_provider) = wallet_provider else {
            let _ = tx.rollback().await;
            return Err(DbError::NotFound(tenant_id.to_owned()));
        };

        let active_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tenant_api_keys
            WHERE tenant_id = $1 AND revoked_at IS NULL",
        )
        .bind(tenant_id)
        .fetch_one(&mut *tx)
        .await?;

        let max_keys = max_active_api_keys_for_provider(&wallet_provider);
        if active_count >= max_keys {
            let _ = tx.rollback().await;
            if is_demo_wallet_provider(&wallet_provider) {
                return Err(DbError::InvalidState(format!(
                    "Demo User accounts are rate-limited to {max_keys} active API key. Revoke your current key or connect a Stellar wallet (Freighter, Albedo, xBull, Lobstr) to unlock up to {MAX_ACTIVE_TENANT_API_KEYS} keys."
                )));
            }
            return Err(DbError::InvalidState(format!(
                "maximum active API keys limit ({max_keys}) reached"
            )));
        }

        let key_id = format!("key_{}", &Uuid::new_v4().simple().to_string()[..16]);
        let sql = format!(
            "INSERT INTO tenant_api_keys (
                key_id, tenant_id, label, key_prefix, key_hash
            ) VALUES ($1, $2, $3, $4, $5)
            RETURNING {TENANT_API_KEY_COLUMNS}"
        );

        let record = sqlx::query_as::<_, TenantApiKeyRecord>(&sql)
            .bind(&key_id)
            .bind(tenant_id)
            .bind(label)
            .bind(key_prefix)
            .bind(key_hash)
            .fetch_one(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(record)
    }

    pub async fn list_tenant_api_keys(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<TenantApiKeyRecord>, DbError> {
        let sql = format!(
            "SELECT {TENANT_API_KEY_COLUMNS}
            FROM tenant_api_keys
            WHERE tenant_id = $1
            ORDER BY created_at DESC"
        );

        let rows = sqlx::query_as::<_, TenantApiKeyRecord>(&sql)
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn revoke_tenant_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> Result<bool, DbError> {
        let done = sqlx::query(
            "UPDATE tenant_api_keys
            SET revoked_at = NOW()
            WHERE key_id = $1
              AND tenant_id = $2
              AND revoked_at IS NULL",
        )
        .bind(key_id)
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;

        Ok(done.rows_affected() == 1)
    }

    pub async fn find_tenant_by_api_key_hash(
        &self,
        key_hash: &str,
    ) -> Result<Option<TenantRecord>, DbError> {
        let sql = format!(
            "SELECT {QUALIFIED_TENANT_COLUMNS}
            FROM tenant_api_keys k
            INNER JOIN tenants t ON t.tenant_id = k.tenant_id
            WHERE k.key_hash = $1
              AND k.revoked_at IS NULL"
        );
        let record = sqlx::query_as::<_, TenantRecord>(&sql)
            .bind(key_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(record)
    }

    pub async fn get_tenant_stats(&self, tenant_id: &str) -> Result<TenantStats, DbError> {
        let (total_receipts, paid_receipts, locked_receipts): (i64, i64, i64) = sqlx::query_as(
            "SELECT
                COUNT(*),
                COUNT(*) FILTER (WHERE status = 'paid'),
                COUNT(*) FILTER (WHERE status IN ('pending_settle', 'unknown_do_not_repay'))
            FROM receipts
            WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_one(&self.pool)
        .await?;

        let active_api_keys: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tenant_api_keys
            WHERE tenant_id = $1 AND revoked_at IS NULL",
        )
        .bind(tenant_id)
        .fetch_one(&self.pool)
        .await?;

        Ok(TenantStats {
            total_receipts,
            paid_receipts,
            locked_receipts,
            active_api_keys,
        })
    }
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505"))
}

fn unique_constraint_name(err: &sqlx::Error, fallback: &str) -> String {
    match err {
        sqlx::Error::Database(db_err) => db_err.constraint().unwrap_or(fallback).to_owned(),
        _ => fallback.to_owned(),
    }
}

fn default_workspace_display_name(wallet_address: &str) -> String {
    let chars: Vec<char> = wallet_address.chars().collect();
    if chars.len() >= 8 {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("Workspace {prefix}…{suffix}")
    } else {
        format!("Workspace {wallet_address}")
    }
}
