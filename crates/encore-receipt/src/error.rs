use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReceiptError {
    #[error("invalid encryption key")]
    InvalidKey,
    #[error("payload encryption failed")]
    EncryptionFailed,
    #[error("payload decryption failed")]
    DecryptionFailed,
    #[error("invalid Stellar address")]
    InvalidAddress,
    #[error("invalid signature")]
    InvalidSignature,
    #[error("invalid receipt status")]
    InvalidStatus,
    #[error("ownership challenge expired")]
    ChallengeExpired,
}
