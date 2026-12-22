use std::fmt;

use encore_stellar::DEFAULT_TESTNET_RPC_URL;
use encore_stellar::types::DEFAULT_TESTNET_HORIZON_URL;
use encore_stellar::xdr_auth::strkey_account_to_sc_address;

pub const DEFAULT_SELLER_BIND_ADDR: &str = "0.0.0.0:4020";
pub const DEFAULT_FACILITATOR_URL: &str = "http://127.0.0.1:4021";
/// Public upstream facilitator advertised to agents in MCP/A2A offers.
/// The internal fault-injection proxy (`http://proxy:4021`) must never leak
/// into public offers; agents settle against this public URL instead.
pub const DEFAULT_PUBLIC_FACILITATOR_URL: &str = "https://testnet.rail402.dev";
pub const DEFAULT_ENCORE_DOMAIN: &str = "encore402.local";
pub const DEFAULT_PAYLOAD_RETENTION_SECONDS: i64 = 600;
pub const DEFAULT_PRICE_STROOPS: i64 = 100_000;
pub const DEFAULT_EVIDENCE_DIR: &str = "evidence";
pub const DEFAULT_MAX_COMPUTE_UNITS_PER_PAYMENT: u64 = 64;
/// Ledgers of expiry headroom required at preflight. The x402 offer window is
/// ~12 ledgers (60s maxTimeout), so a 10-ledger margin left only ~2 ledgers
/// (~10s) of signing/verify latency before valid authorizations were rejected
/// as expiring too soon. 4 ledgers (~20s) still covers facilitator submission
/// and inclusion after preflight while failing closed on stale authorizations.
pub const DEFAULT_EXPIRY_SAFETY_LEDGER_MARGIN: u32 = 4;
pub const DEFAULT_RESERVATION_TTL_SECONDS: i64 = 60;
pub const DEFAULT_MAX_ACTIVE_RESERVATIONS_PER_PAYER: i64 = 1;
pub const DEFAULT_PAID_POST_BODY_LIMIT_BYTES: usize = 128 * 1024;
pub const MIN_PAID_POST_BODY_LIMIT_BYTES: usize = 64 * 1024;
pub const MAX_PAID_POST_BODY_LIMIT_BYTES: usize = 256 * 1024;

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
    pub horizon_url: String,
    pub facilitator_url: String,
    pub public_facilitator_url: String,
    pub seller_pay_to: String,
    pub domain: String,
    pub payload_retention_seconds: i64,
    pub price_stroops: i64,
    pub max_compute_units_per_payment: u64,
    pub expiry_safety_ledger_margin: u32,
    pub reservation_ttl_seconds: i64,
    pub max_active_reservations_per_payer: i64,
    pub paid_post_body_limit_bytes: usize,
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
            .field("horizon_url", &self.horizon_url)
            .field("facilitator_url", &self.facilitator_url)
            .field("public_facilitator_url", &self.public_facilitator_url)
            .field("seller_pay_to", &self.seller_pay_to)
            .field("domain", &self.domain)
            .field("payload_retention_seconds", &self.payload_retention_seconds)
            .field("price_stroops", &self.price_stroops)
            .field(
                "max_compute_units_per_payment",
                &self.max_compute_units_per_payment,
            )
            .field(
                "expiry_safety_ledger_margin",
                &self.expiry_safety_ledger_margin,
            )
            .field("reservation_ttl_seconds", &self.reservation_ttl_seconds)
            .field(
                "max_active_reservations_per_payer",
                &self.max_active_reservations_per_payer,
            )
            .field(
                "paid_post_body_limit_bytes",
                &self.paid_post_body_limit_bytes,
            )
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
        let horizon_url = optional_env("STELLAR_HORIZON_URL", DEFAULT_TESTNET_HORIZON_URL);
        let facilitator_url = optional_env("FACILITATOR_URL", DEFAULT_FACILITATOR_URL);
        let public_facilitator_url =
            optional_env("PUBLIC_FACILITATOR_URL", DEFAULT_PUBLIC_FACILITATOR_URL);
        let seller_pay_to = required_env("SELLER_PAY_TO")?;
        let domain = optional_env("ENCORE_DOMAIN", DEFAULT_ENCORE_DOMAIN);

        let payload_retention_seconds = parse_positive_i64(
            "PAYLOAD_RETENTION_SECONDS",
            DEFAULT_PAYLOAD_RETENTION_SECONDS,
        )?;
        let price_stroops = parse_positive_i64("PRICE_STROOPS", DEFAULT_PRICE_STROOPS)?;
        let max_compute_units_per_payment = parse_positive_i64(
            "MAX_COMPUTE_UNITS_PER_PAYMENT",
            DEFAULT_MAX_COMPUTE_UNITS_PER_PAYMENT as i64,
        )? as u64;
        let expiry_safety_ledger_margin = parse_positive_i64(
            "PAYMENT_EXPIRY_SAFETY_LEDGER_MARGIN",
            DEFAULT_EXPIRY_SAFETY_LEDGER_MARGIN as i64,
        )? as u32;
        let reservation_ttl_seconds =
            parse_positive_i64("RESERVATION_TTL_SECONDS", DEFAULT_RESERVATION_TTL_SECONDS)?;
        let max_active_reservations_per_payer = parse_positive_i64(
            "MAX_ACTIVE_RESERVATIONS_PER_PAYER",
            DEFAULT_MAX_ACTIVE_RESERVATIONS_PER_PAYER,
        )?;
        let paid_post_body_limit_bytes = parse_positive_i64(
            "PAID_POST_BODY_LIMIT_BYTES",
            DEFAULT_PAID_POST_BODY_LIMIT_BYTES as i64,
        )? as usize;
        if !(MIN_PAID_POST_BODY_LIMIT_BYTES..=MAX_PAID_POST_BODY_LIMIT_BYTES)
            .contains(&paid_post_body_limit_bytes)
        {
            return Err(ConfigError::InvalidEnv {
                key: "PAID_POST_BODY_LIMIT_BYTES",
                reason: format!(
                    "must be between {MIN_PAID_POST_BODY_LIMIT_BYTES} and {MAX_PAID_POST_BODY_LIMIT_BYTES} bytes"
                ),
            });
        }
        let normalized_horizon = horizon_url.trim().trim_end_matches('/').to_string();
        if !is_allowed_facilitator_url(&normalized_horizon) {
            return Err(ConfigError::InvalidEnv {
                key: "STELLAR_HORIZON_URL",
                reason: "must start with https://, http://localhost, or http://127.0.0.1"
                    .to_string(),
            });
        }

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

        // Public facilitator URL is advertised to external agents, so it
        // must be a public https URL - never the internal proxy host.
        let normalized_public_facilitator = public_facilitator_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        if !is_allowed_public_facilitator_url(&normalized_public_facilitator) {
            return Err(ConfigError::InvalidEnv {
                key: "PUBLIC_FACILITATOR_URL",
                reason: "must be a public https:// URL without userinfo, query, or fragment"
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
            horizon_url: normalized_horizon,
            facilitator_url: normalized_facilitator,
            public_facilitator_url: normalized_public_facilitator,
            seller_pay_to,
            domain,
            payload_retention_seconds,
            price_stroops,
            max_compute_units_per_payment,
            expiry_safety_ledger_margin,
            reservation_ttl_seconds,
            max_active_reservations_per_payer,
            paid_post_body_limit_bytes,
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

/// Public facilitator URLs advertised in MCP/A2A offers: https only, and
/// never an internal service host (`proxy`, `buyer`, loopback).
pub fn is_allowed_public_facilitator_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https"
        || parsed.cannot_be_a_base()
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
    // DNS root dot: "localhost." and "service.internal." are the same hosts.
    let host = host.trim_end_matches('.');
    if matches!(host, "proxy" | "buyer" | "localhost")
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    // Reject loopback/private/link-local IP literals by classification
    // (all of 127/8 is loopback, not just 127.0.0.1).
    match host
        .trim_matches(|ch| ch == '[' || ch == ']')
        .parse::<std::net::IpAddr>()
    {
        Ok(std::net::IpAddr::V4(ip)) => {
            !ip.is_loopback() && !ip.is_private() && !ip.is_link_local() && !ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            // Classify the embedded IPv4 of v4-mapped addresses
            // (::ffff:127.0.0.1 is loopback, ::ffff:10.0.0.1 is private).
            if let Some(v4) = ip.to_ipv4_mapped() {
                return !v4.is_loopback()
                    && !v4.is_private()
                    && !v4.is_link_local()
                    && !v4.is_unspecified();
            }
            !ip.is_loopback()
                && !ip.is_unspecified()
                && !ip.is_unique_local()
                && !ip.is_unicast_link_local()
        }
        Err(_) => true,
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
    use super::{
        is_allowed_demo_buyer_url, is_allowed_facilitator_url, is_allowed_public_facilitator_url,
    };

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
        assert!(is_allowed_public_facilitator_url(
            "https://testnet.rail402.dev"
        ));
        assert!(!is_allowed_public_facilitator_url("http://proxy:4021"));
        assert!(!is_allowed_public_facilitator_url("https://proxy:4021"));
        assert!(!is_allowed_public_facilitator_url("https://127.0.0.2:4021"));
        assert!(!is_allowed_public_facilitator_url("https://10.0.0.1"));
        assert!(!is_allowed_public_facilitator_url("https://[::1]"));
        assert!(!is_allowed_public_facilitator_url("https://localhost."));
        assert!(!is_allowed_public_facilitator_url(
            "https://service.internal."
        ));
        assert!(!is_allowed_public_facilitator_url(
            "https://[::ffff:127.0.0.1]"
        ));
        assert!(!is_allowed_public_facilitator_url(
            "https://[::ffff:10.0.0.1]"
        ));
        assert!(!is_allowed_public_facilitator_url("http://127.0.0.1:4021"));
        assert!(!is_allowed_demo_buyer_url("http://evil.example.com"));
        assert!(!is_allowed_demo_buyer_url("data:text/plain,hello"));
    }
}
