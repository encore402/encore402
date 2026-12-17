use std::fmt;

use encore_stellar::DEFAULT_TESTNET_RPC_URL;
use encore_stellar::xdr_auth::strkey_account_to_sc_address;

pub const DEFAULT_SELLER_BIND_ADDR: &str = "0.0.0.0:4020";
pub const DEFAULT_FACILITATOR_URL: &str = "http://127.0.0.1:4021";
pub const DEFAULT_ENCORE_DOMAIN: &str = "encore402.local";
pub const DEFAULT_PAYLOAD_RETENTION_SECONDS: i64 = 600;
pub const DEFAULT_PRICE_STROOPS: i64 = 100_000;
pub const DEFAULT_EVIDENCE_DIR: &str = "evidence";

#[derive(Debug)]
pub enum ConfigError {
    MissingEnv(&'static str),
    InvalidEnv { key: &'static str, reason: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEnv(key) => write!(f, "missing required environment variable: {key}"),
            Self::InvalidEnv { key, reason } => {
                write!(f, "invalid environment variable {key}: {reason}")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone)]
pub struct SellerConfig {
    pub bind_addr: String,
    pub database_url: String,
    pub encryption_key: String,
    pub stellar_rpc_url: String,
    pub facilitator_url: String,
    pub seller_pay_to: String,
    pub domain: String,
    pub payload_retention_seconds: i64,
    pub price_stroops: i64,
    pub allow_demo_fault_header: bool,
    pub demo_buyer_url: Option<String>,
    pub evidence_dir: String,
}

impl fmt::Debug for SellerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let demo_buyer_host = self.demo_buyer_url.as_deref().map(redact_url_for_debug);
        f.debug_struct("SellerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("database_url", &"[REDACTED]")
            .field("encryption_key", &"[REDACTED]")
            .field("stellar_rpc_url", &self.stellar_rpc_url)
            .field("facilitator_url", &self.facilitator_url)
            .field("seller_pay_to", &self.seller_pay_to)
            .field("domain", &self.domain)
            .field("payload_retention_seconds", &self.payload_retention_seconds)
            .field("price_stroops", &self.price_stroops)
            .field("allow_demo_fault_header", &self.allow_demo_fault_header)
            .field("demo_buyer_host", &demo_buyer_host)
            .field("evidence_dir", &self.evidence_dir)
            .finish()
    }
}

impl SellerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let bind_addr = optional_env("SELLER_BIND_ADDR", DEFAULT_SELLER_BIND_ADDR);
        let database_url = required_env("DATABASE_URL")?;
        let encryption_key = required_env("ENCORE_ENCRYPTION_KEY")?;
        let stellar_rpc_url = optional_env("STELLAR_RPC_URL", DEFAULT_TESTNET_RPC_URL);
        let facilitator_url = optional_env("FACILITATOR_URL", DEFAULT_FACILITATOR_URL);
        let seller_pay_to = required_env("SELLER_PAY_TO")?;
        let domain = optional_env("ENCORE_DOMAIN", DEFAULT_ENCORE_DOMAIN);

        let payload_retention_seconds = parse_positive_i64(
            "PAYLOAD_RETENTION_SECONDS",
            DEFAULT_PAYLOAD_RETENTION_SECONDS,
        )?;
        let price_stroops = parse_positive_i64("PRICE_STROOPS", DEFAULT_PRICE_STROOPS)?;

        // Validate Stellar recipient G-address checksum.
        strkey_account_to_sc_address(&seller_pay_to).map_err(|err| ConfigError::InvalidEnv {
            key: "SELLER_PAY_TO",
            reason: err.to_string(),
        })?;

        // Validate facilitator URL (https:// or local loopback http://).
        let normalized_facilitator = facilitator_url.trim().trim_end_matches('/').to_string();
        if !is_allowed_facilitator_url(&normalized_facilitator) {
            return Err(ConfigError::InvalidEnv {
                key: "FACILITATOR_URL",
                reason: "must start with https://, http://localhost, or http://127.0.0.1"
                    .to_string(),
            });
        }

        let allow_demo_fault_header = std::env::var("ENCORE_ALLOW_DEMO_FAULT_HEADER")
            .ok()
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false);

        let demo_buyer_url = match std::env::var("DEMO_BUYER_URL") {
            Ok(raw) if !raw.trim().is_empty() => {
                let normalized = raw.trim().trim_end_matches('/').to_string();
                if !is_allowed_demo_buyer_url(&normalized) {
                    return Err(ConfigError::InvalidEnv {
                        key: "DEMO_BUYER_URL",
                        reason: "must be https:// or http:// for localhost, 127.0.0.1, or buyer without userinfo, query, or fragment".to_string(),
                    });
                }
                Some(normalized)
            }
            _ => None,
        };

        let evidence_dir = optional_env("EVIDENCE_DIR", DEFAULT_EVIDENCE_DIR);

        Ok(Self {
            bind_addr,
            database_url,
            encryption_key,
            stellar_rpc_url,
            facilitator_url: normalized_facilitator,
            seller_pay_to,
            domain,
            payload_retention_seconds,
            price_stroops,
            allow_demo_fault_header,
            demo_buyer_url,
            evidence_dir,
        })
    }
}

fn required_env(key: &'static str) -> Result<String, ConfigError> {
    let val = std::env::var(key).map_err(|_| ConfigError::MissingEnv(key))?;
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::MissingEnv(key));
    }
    Ok(trimmed.to_string())
}

fn optional_env(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn parse_positive_i64(key: &'static str, default: i64) -> Result<i64, ConfigError> {
    match std::env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => {
            let parsed = raw
                .trim()
                .parse::<i64>()
                .map_err(|err| ConfigError::InvalidEnv {
                    key,
                    reason: format!("expected integer: {err}"),
                })?;
            if parsed <= 0 {
                return Err(ConfigError::InvalidEnv {
                    key,
                    reason: "must be positive".to_string(),
                });
            }
            Ok(parsed)
        }
        _ => Ok(default),
    }
}

pub fn is_allowed_facilitator_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.cannot_be_a_base()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => host == "localhost" || host == "127.0.0.1" || host == "proxy",
        _ => false,
    }
}

pub fn is_allowed_demo_buyer_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.cannot_be_a_base()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => host == "localhost" || host == "127.0.0.1" || host == "buyer",
        _ => false,
    }
}

fn redact_url_for_debug(raw: &str) -> String {
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|u| {
            u.host_str().map(|host| match u.port() {
                Some(port) => format!("{}://{host}:{port}", u.scheme()),
                None => format!("{}://{host}", u.scheme()),
            })
        })
        .unwrap_or_else(|| "[REDACTED]".to_string())
}

#[cfg(test)]
mod tests {
    use super::{is_allowed_demo_buyer_url, is_allowed_facilitator_url};

    #[test]
    fn facilitator_url_validation_blocks_ssrf_and_userinfo() {
        assert!(is_allowed_facilitator_url("https://testnet.rail402.dev"));
        assert!(is_allowed_facilitator_url("http://127.0.0.1:4021"));
        assert!(is_allowed_facilitator_url("http://localhost:4021"));
        assert!(is_allowed_facilitator_url("http://proxy:4021"));

        assert!(!is_allowed_facilitator_url(
            "http://127.0.0.1:4021@169.254.169.254"
        ));
        assert!(!is_allowed_facilitator_url(
            "https://user:pass@testnet.rail402.dev"
        ));
        assert!(!is_allowed_facilitator_url(
            "https://testnet.rail402.dev?foo=bar"
        ));
        assert!(!is_allowed_facilitator_url("http://169.254.169.254/latest"));
    }

    #[test]
    fn demo_buyer_url_validation_blocks_ssrf_and_userinfo() {
        assert!(is_allowed_demo_buyer_url("http://buyer:4022"));
        assert!(is_allowed_demo_buyer_url("http://127.0.0.1:4022"));
        assert!(is_allowed_demo_buyer_url("http://localhost:4022"));
        assert!(is_allowed_demo_buyer_url("https://buyer.encore402.dev"));

        assert!(!is_allowed_demo_buyer_url(
            "http://127.0.0.1:4022@169.254.169.254"
        ));
        assert!(!is_allowed_demo_buyer_url(
            "https://user:pass@buyer.encore402.dev"
        ));
        assert!(!is_allowed_demo_buyer_url(
            "https://buyer.encore402.dev?foo=bar"
        ));
        assert!(!is_allowed_demo_buyer_url("http://127.0.0.1:4022#frag"));
        assert!(!is_allowed_demo_buyer_url("http://169.254.169.254/latest"));
        assert!(!is_allowed_demo_buyer_url("http://proxy:4021"));
        assert!(!is_allowed_demo_buyer_url("http://evil.example.com"));
        assert!(!is_allowed_demo_buyer_url("data:text/plain,hello"));
    }
}
