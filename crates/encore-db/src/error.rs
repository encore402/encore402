use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("payment_id {payment_id} already exists with a different request fingerprint")]
    RequestConflict { payment_id: String },
    #[error("duplicate authorization: {0}")]
    DuplicateAuthorization(String),
    #[error("record not found: {0}")]
    NotFound(String),
    #[error("recovery challenge invalid, expired, or already consumed: {0}")]
    ChallengeInvalid(String),
    #[error("invalid receipt state transition: {0}")]
    InvalidState(String),
    #[error("payer {payer_address} has reached the active reservation limit ({max_active})")]
    PayerReservationLimit {
        payer_address: String,
        max_active: i64,
    },
}
