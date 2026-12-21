pub mod error;
pub mod facilitator;
pub mod horizon;
pub mod reconcile;
pub mod rpc;
pub mod types;
pub mod xdr_auth;

pub use error::StellarError;
pub use facilitator::Rail402Client;
pub use horizon::{parse_stellar_amount_stroops, verify_usdc_payment_funding};
pub use reconcile::{
    CandidateCheck, PendingAuthExpectation, ReconcileOutcome, ReconcileReport,
    reconcile_without_hash,
};
pub use rpc::{FeeStatsResponse, GetTransactionResponse, LatestLedgerResponse, StellarRpcClient};
pub use types::{
    DEFAULT_RAIL402_URL, DEFAULT_TESTNET_HORIZON_URL, DEFAULT_TESTNET_RPC_URL, ExecutionMode,
    FacilitatorCompatibility, FacilitatorIdempotencyMode, IDEMPOTENCY_KEY_HEADER_NAME,
    IDEMPOTENCY_PROFILE_ID, IdempotencyExtension, IdempotencyFingerprintExtension,
    IdempotencyHeaderNames, NATIVE_IDEMPOTENCY_RECEIPT_EXTENSION, PAYMENT_ID_HEADER_NAME,
    PaymentPayload, PaymentRequirements, PaymentRequirementsExtensions, PaymentRequirementsExtra,
    REQUEST_FINGERPRINT_CANONICALIZATION, ResourceInfo, STELLAR_TESTNET_NETWORK,
    STELLAR_TESTNET_PASSPHRASE, STELLAR_TESTNET_USDC_SAC, SettleRequest, SettleResponse,
    StellarPayload, SupportedResponse, VerifyRequest, VerifyResponse,
};
pub use xdr_auth::{
    AuthCredentialVersion, VerifiedTransferAuth, build_unsigned_transfer_tx,
    decode_transaction_envelope, extract_exact_transfer, sign_soroban_auth_entry,
    unpack_inner_transaction,
};
