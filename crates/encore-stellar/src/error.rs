use thiserror::Error;

#[derive(Debug, Error)]
pub enum StellarError {
    #[error("invalid strkey address '{address}': {reason}")]
    InvalidAddress { address: String, reason: String },

    #[error("XDR decode error: {0}")]
    XdrDecode(String),

    #[error("XDR encode error: {0}")]
    XdrEncode(String),

    #[error("unsupported transaction envelope type: {0}")]
    UnsupportedEnvelope(&'static str),

    #[error("transaction structure invalid: {0}")]
    InvalidTransactionStructure(String),

    #[error("authorization entry invalid: {0}")]
    InvalidAuthorization(String),

    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("RPC error ({code}): {message}")]
    RpcError { code: i64, message: String },

    #[error("RPC response malformed: {0}")]
    MalformedRpcResponse(String),

    #[error("facilitator error (HTTP {status}): {body}")]
    FacilitatorHttp { status: u16, body: String },

    #[error("simulation failed: {0}")]
    SimulationFailed(String),

    #[error("preflight failed: {0}")]
    PreflightFailed(String),
}
