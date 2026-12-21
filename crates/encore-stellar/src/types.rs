use serde::{Deserialize, Serialize};

pub const STELLAR_TESTNET_NETWORK: &str = "stellar:testnet";
pub const STELLAR_TESTNET_PASSPHRASE: &str = "Test SDF Network ; September 2015";
pub const STELLAR_TESTNET_USDC_SAC: &str =
    "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA";
pub const STELLAR_TESTNET_USDC_ISSUER: &str =
    "GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5";
pub const DEFAULT_TESTNET_RPC_URL: &str = "https://soroban-testnet.stellar.org";
pub const DEFAULT_TESTNET_HORIZON_URL: &str = "https://horizon-testnet.stellar.org";
pub const DEFAULT_RAIL402_URL: &str = "https://testnet.rail402.dev";

pub const IDEMPOTENCY_PROFILE_ID: &str = "stellar-x402-idempotency-v1";
pub const PAYMENT_ID_HEADER_NAME: &str = "X-Payment-Id";
pub const IDEMPOTENCY_KEY_HEADER_NAME: &str = "Idempotency-Key";
pub const REQUEST_FINGERPRINT_CANONICALIZATION: &str = "encore402.request.v2";
pub const NATIVE_IDEMPOTENCY_RECEIPT_EXTENSION: &str = "idempotency-receipt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    ComputeBeforeSettle,
    SettleBeforeCompute,
}

impl ExecutionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ComputeBeforeSettle => "compute_before_settle",
            Self::SettleBeforeCompute => "settle_before_compute",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "compute_before_settle" => Ok(Self::ComputeBeforeSettle),
            "settle_before_compute" => Ok(Self::SettleBeforeCompute),
            other => Err(format!("unknown execution mode '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdempotencyHeaderNames {
    pub payment_id: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdempotencyFingerprintExtension {
    pub algorithm: String,
    pub canonicalization: String,
    pub domain: String,
    pub body_sha256: bool,
    pub legacy_get_accepted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdempotencyExtension {
    pub profile: String,
    pub version: u8,
    pub header_names: IdempotencyHeaderNames,
    pub fingerprint: IdempotencyFingerprintExtension,
    pub execution_mode: ExecutionMode,
    pub body_limit_bytes: u64,
    pub compute_units: u64,
    pub settlements_single_flight: bool,
    pub recovery_without_hash: bool,
}

impl IdempotencyExtension {
    pub fn new(execution_mode: ExecutionMode, body_limit_bytes: u64, compute_units: u64) -> Self {
        Self {
            profile: IDEMPOTENCY_PROFILE_ID.to_string(),
            version: 1,
            header_names: IdempotencyHeaderNames {
                payment_id: PAYMENT_ID_HEADER_NAME.to_string(),
                idempotency_key: IDEMPOTENCY_KEY_HEADER_NAME.to_string(),
            },
            fingerprint: IdempotencyFingerprintExtension {
                algorithm: "sha256".to_string(),
                canonicalization: REQUEST_FINGERPRINT_CANONICALIZATION.to_string(),
                domain: REQUEST_FINGERPRINT_CANONICALIZATION.to_string(),
                body_sha256: true,
                legacy_get_accepted: true,
            },
            execution_mode,
            body_limit_bytes,
            compute_units,
            settlements_single_flight: true,
            recovery_without_hash: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRequirementsExtensions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyExtension>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRequirementsExtra {
    pub are_fees_sponsored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<PaymentRequirementsExtensions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FacilitatorIdempotencyMode {
    Native,
    EncoreLocal,
}

impl FacilitatorIdempotencyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::EncoreLocal => "encore_local",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRequirements {
    pub scheme: String,
    pub network: String,
    pub amount: String,
    pub asset: String,
    pub pay_to: String,
    pub max_timeout_seconds: u64,
    pub extra: PaymentRequirementsExtra,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceInfo {
    pub url: String,
    pub description: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StellarPayload {
    pub transaction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaymentPayload {
    pub x402_version: u8,
    pub resource: ResourceInfo,
    pub accepted: PaymentRequirements,
    pub payload: StellarPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyRequest {
    pub x402_version: u8,
    pub payment_payload: PaymentPayload,
    pub payment_requirements: PaymentRequirements,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyResponse {
    pub is_valid: bool,
    #[serde(default)]
    pub invalid_reason: Option<String>,
    #[serde(default)]
    pub invalid_message: Option<String>,
    #[serde(default)]
    pub payer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleRequest {
    pub x402_version: u8,
    pub payment_payload: PaymentPayload,
    pub payment_requirements: PaymentRequirements,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettleResponse {
    pub success: bool,
    #[serde(default)]
    pub error_reason: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub transaction: Option<String>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub payer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupportedKind {
    #[serde(rename = "x402Version")]
    pub x402_version: u8,
    pub scheme: String,
    pub network: String,
    #[serde(default)]
    pub extra: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupportedResponse {
    pub kinds: Vec<SupportedKind>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub signers: serde_json::Value,
}

impl SupportedResponse {
    pub fn native_idempotency_extension(&self) -> Option<&str> {
        self.extensions
            .iter()
            .map(String::as_str)
            .find(|extension| {
                let normalized = extension.trim().to_ascii_lowercase();
                normalized == NATIVE_IDEMPOTENCY_RECEIPT_EXTENSION
                    || normalized.ends_with(".idempotency-receipt")
                    || normalized.contains("idempotency-receipt")
            })
    }

    pub fn idempotency_mode(&self) -> FacilitatorIdempotencyMode {
        if self.native_idempotency_extension().is_some() {
            FacilitatorIdempotencyMode::Native
        } else {
            FacilitatorIdempotencyMode::EncoreLocal
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FacilitatorCompatibility {
    pub idempotency_mode: FacilitatorIdempotencyMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_extension: Option<String>,
    pub x402_standard_endpoints: Vec<String>,
    pub depends_on_native_extension: bool,
    pub local_profile: String,
}

impl FacilitatorCompatibility {
    pub fn from_supported(supported: &SupportedResponse) -> Self {
        let native_extension = supported
            .native_idempotency_extension()
            .map(ToOwned::to_owned);
        Self {
            idempotency_mode: supported.idempotency_mode(),
            native_extension,
            x402_standard_endpoints: vec![
                "GET /supported".to_string(),
                "POST /verify".to_string(),
                "POST /settle".to_string(),
            ],
            depends_on_native_extension: false,
            local_profile: IDEMPOTENCY_PROFILE_ID.to_string(),
        }
    }

    pub fn encore_local() -> Self {
        Self {
            idempotency_mode: FacilitatorIdempotencyMode::EncoreLocal,
            native_extension: None,
            x402_standard_endpoints: vec![
                "GET /supported".to_string(),
                "POST /verify".to_string(),
                "POST /settle".to_string(),
            ],
            depends_on_native_extension: false,
            local_profile: IDEMPOTENCY_PROFILE_ID.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn supported_payload_with_native_idempotency_extension_reports_native_mode() {
        let supported: SupportedResponse = serde_json::from_value(json!({
            "kinds": [{"x402Version": 2, "scheme": "exact", "network": "stellar:testnet"}],
            "extensions": ["idempotency-receipt"],
            "signers": {}
        }))
        .expect("parse supported");
        assert_eq!(
            supported.native_idempotency_extension(),
            Some("idempotency-receipt")
        );
        assert_eq!(
            supported.idempotency_mode(),
            FacilitatorIdempotencyMode::Native
        );
        let compat = FacilitatorCompatibility::from_supported(&supported);
        assert_eq!(compat.idempotency_mode, FacilitatorIdempotencyMode::Native);
        assert_eq!(
            compat.native_extension.as_deref(),
            Some("idempotency-receipt")
        );
        assert!(!compat.depends_on_native_extension);
        assert_eq!(compat.idempotency_mode.as_str(), "native");
        assert_eq!(compat.local_profile, IDEMPOTENCY_PROFILE_ID);
    }

    #[test]
    fn supported_payload_without_native_extension_falls_back_to_encore_local() {
        let supported: SupportedResponse = serde_json::from_value(json!({
            "kinds": [
                {"x402Version": 2, "scheme": "exact", "network": "stellar:testnet"},
                {"x402Version": 2, "scheme": "exact", "network": "stellar:testnet"}
            ],
            "extensions": ["other.extension"],
            "signers": {"stellar:*": ["GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK"]}
        }))
        .expect("parse supported");
        assert_eq!(supported.native_idempotency_extension(), None);
        assert_eq!(
            supported.idempotency_mode(),
            FacilitatorIdempotencyMode::EncoreLocal
        );
        let compat = FacilitatorCompatibility::from_supported(&supported);
        assert_eq!(
            compat.idempotency_mode,
            FacilitatorIdempotencyMode::EncoreLocal
        );
        assert_eq!(compat.native_extension, None);
        assert!(!compat.depends_on_native_extension);
        assert_eq!(compat.idempotency_mode.as_str(), "encore_local");
        assert_eq!(compat.x402_standard_endpoints.len(), 3);
    }

    #[test]
    fn supported_payload_without_extensions_field_parses_as_local() {
        let supported: SupportedResponse = serde_json::from_value(json!({
            "kinds": [],
            "signers": {}
        }))
        .expect("parse supported");
        assert_eq!(
            supported.idempotency_mode(),
            FacilitatorIdempotencyMode::EncoreLocal
        );
        let compat = FacilitatorCompatibility::encore_local();
        assert!(!compat.depends_on_native_extension);
        assert_eq!(compat.local_profile, IDEMPOTENCY_PROFILE_ID);
    }

    #[test]
    fn execution_modes_round_trip_wire_values() {
        assert_eq!(
            ExecutionMode::ComputeBeforeSettle.as_str(),
            "compute_before_settle"
        );
        assert_eq!(
            ExecutionMode::SettleBeforeCompute.as_str(),
            "settle_before_compute"
        );
        assert_eq!(
            ExecutionMode::parse("compute_before_settle"),
            Ok(ExecutionMode::ComputeBeforeSettle)
        );
        assert_eq!(
            ExecutionMode::parse("settle_before_compute"),
            Ok(ExecutionMode::SettleBeforeCompute)
        );
        assert!(ExecutionMode::parse("unknown").is_err());
    }

    #[test]
    fn idempotency_extension_serializes_wire_fields() {
        let ext = IdempotencyExtension::new(ExecutionMode::SettleBeforeCompute, 131_072, 64);
        let value = serde_json::to_value(&ext).expect("serialize");
        assert_eq!(value["profile"], IDEMPOTENCY_PROFILE_ID);
        assert_eq!(value["executionMode"], "settle_before_compute");
        assert_eq!(value["bodyLimitBytes"], 131_072);
        assert_eq!(value["computeUnits"], 64);
        assert_eq!(value["headerNames"]["paymentId"], "X-Payment-Id");
        assert_eq!(value["headerNames"]["idempotencyKey"], "Idempotency-Key");
        assert_eq!(
            value["fingerprint"]["canonicalization"],
            "encore402.request.v2"
        );
        assert_eq!(value["settlementsSingleFlight"], true);
    }
}
