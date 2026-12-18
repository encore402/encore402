use std::str::FromStr;

use chrono::{DateTime, Utc};
use encore_receipt::{ReceiptError, ReceiptStatus};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct NewPendingReceipt {
    pub payment_id: String,
    pub payer_address: String,
    pub recipient_address: String,
    pub network: String,
    pub asset_contract: String,
    pub amount_stroops: i64,
    pub request_fingerprint: String,
    pub auth_nonce: i64,
    pub signature_expiration_ledger: i64,
    pub auth_entry_fingerprint: String,
    pub auth_intent_fingerprint: String,
    pub start_ledger: i64,
    pub payload_ciphertext: Vec<u8>,
    pub payload_nonce: Vec<u8>,
    pub payload_sha256: String,
    pub retention_seconds: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct ReceiptRecord {
    pub payment_id: String,
    pub payer_address: String,
    pub recipient_address: String,
    pub network: String,
    pub asset_contract: String,
    pub amount_stroops: i64,
    pub request_fingerprint: String,
    pub auth_nonce: i64,
    pub signature_expiration_ledger: i64,
    pub auth_entry_fingerprint: String,
    pub auth_intent_fingerprint: String,
    pub start_ledger: i64,
    pub status: String,
    pub payload_ciphertext: Option<Vec<u8>>,
    pub payload_nonce: Option<Vec<u8>>,
    pub payload_sha256: String,
    pub settled_tx_hash: Option<String>,
    pub settled_ledger: Option<i64>,
    pub settled_op_index: Option<i32>,
    pub compute_count: i32,
    pub recovery_count: i32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub payload_expires_at: DateTime<Utc>,
    pub tenant_id: Option<String>,
}

impl ReceiptRecord {
    pub fn parsed_status(&self) -> Result<ReceiptStatus, ReceiptError> {
        ReceiptStatus::from_str(&self.status)
    }
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct ChallengeRecord {
    pub challenge_nonce: String,
    pub payment_id: String,
    pub payer_address: String,
    pub domain: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct TenantRecord {
    pub tenant_id: String,
    pub wallet_address: String,
    pub wallet_provider: String,
    pub display_name: String,
    pub seller_pay_to: String,
    pub payload_retention_seconds: i64,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct TenantAuthChallengeRecord {
    pub nonce: String,
    pub wallet_address: String,
    pub domain: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, Deserialize)]
pub struct TenantApiKeyRecord {
    pub key_id: String,
    pub tenant_id: String,
    pub label: String,
    pub key_prefix: String,
    pub key_hash: String,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TenantStats {
    pub total_receipts: i64,
    pub paid_receipts: i64,
    pub locked_receipts: i64,
    pub active_api_keys: i64,
}

#[derive(Debug, Clone)]
pub enum LockReceiptResult {
    Created(ReceiptRecord),
    Existing(ReceiptRecord),
}
