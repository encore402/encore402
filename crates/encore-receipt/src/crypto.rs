use std::fmt;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ReceiptError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedPayload {
    pub ciphertext: Vec<u8>,
    pub nonce: [u8; 12],
    pub sha256_hex: String,
}

#[derive(Clone)]
pub struct PayloadCipher {
    key: [u8; 32],
}

impl fmt::Debug for PayloadCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayloadCipher")
            .field("key", &"[REDACTED]")
            .finish()
    }
}

impl PayloadCipher {
    pub fn from_hex_key(hex_key: &str) -> Result<Self, ReceiptError> {
        let decoded = hex::decode(hex_key.trim()).map_err(|_| ReceiptError::InvalidKey)?;
        let key: [u8; 32] = decoded.try_into().map_err(|_| ReceiptError::InvalidKey)?;
        Ok(Self { key })
    }

    pub fn from_bytes(key: [u8; 32]) -> Self {
        Self { key }
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &str) -> Result<EncryptedPayload, ReceiptError> {
        let sha256_hex = compute_sha256_hex(plaintext);
        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);

        let key: &Key<Aes256Gcm> = (&self.key).into();
        let cipher = Aes256Gcm::new(key);
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| ReceiptError::EncryptionFailed)?;

        Ok(EncryptedPayload {
            ciphertext,
            nonce: nonce_bytes,
            sha256_hex,
        })
    }

    pub fn decrypt(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
        aad: &str,
    ) -> Result<Vec<u8>, ReceiptError> {
        let nonce_bytes: [u8; 12] = nonce
            .try_into()
            .map_err(|_| ReceiptError::DecryptionFailed)?;
        let key: &Key<Aes256Gcm> = (&self.key).into();
        let cipher = Aes256Gcm::new(key);
        let nonce = Nonce::from(nonce_bytes);

        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| ReceiptError::DecryptionFailed)
    }
}

pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

pub const REQUEST_FINGERPRINT_V2_DOMAIN: &str = "encore402.request.v2";

pub fn compute_request_fingerprint(method: &str, path: &str, query: Option<&str>) -> String {
    let normalized_method = method.trim().to_ascii_uppercase();
    let normalized_path = normalize_path(path);

    let canonical = match normalize_query(query) {
        Some(sorted_query) => format!("{normalized_method}\n{normalized_path}?{sorted_query}"),
        None => format!("{normalized_method}\n{normalized_path}"),
    };

    compute_sha256_hex(canonical.as_bytes())
}

pub fn normalize_content_type(content_type: Option<&str>) -> String {
    let Some(raw) = content_type else {
        return String::new();
    };
    raw.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

pub fn compute_request_fingerprint_v2(
    method: &str,
    path: &str,
    query: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
) -> String {
    let normalized_method = method.trim().to_ascii_uppercase();
    let normalized_path = normalize_path(path);
    let normalized_query = normalize_query_v2(query).unwrap_or_default();
    let normalized_content_type = normalize_content_type(content_type);
    let body_sha256 = compute_sha256_hex(body);
    let canonical = format!(
        "{REQUEST_FINGERPRINT_V2_DOMAIN}\n{normalized_method}\n{normalized_path}\n{normalized_query}\n{normalized_content_type}\n{body_sha256}"
    );
    compute_sha256_hex(canonical.as_bytes())
}

pub fn fingerprint_matches(stored: &str, candidate: &str, legacy_candidate: Option<&str>) -> bool {
    stored == candidate || legacy_candidate.is_some_and(|legacy| stored == legacy)
}

fn normalize_query_v2(query: Option<&str>) -> Option<String> {
    let raw = query?.trim();
    let raw = raw.strip_prefix('?').unwrap_or(raw);
    if raw.is_empty() {
        return None;
    }

    let mut pairs: Vec<(&str, &str)> = raw
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| part.split_once('=').unwrap_or((part, "")))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    pairs.sort_unstable();
    Some(
        pairs
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&"),
    )
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "/".to_owned();
    }

    let mut out = String::with_capacity(trimmed.len() + 1);
    if !trimmed.starts_with('/') {
        out.push('/');
    }

    let mut prev_slash = false;
    for ch in trimmed.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
                prev_slash = true;
            }
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }

    if out.len() > 1 && out.ends_with('/') {
        out.pop();
    }

    out
}

fn normalize_query(query: Option<&str>) -> Option<String> {
    let raw = query?.trim();
    let raw = raw.strip_prefix('?').unwrap_or(raw);
    if raw.is_empty() {
        return None;
    }

    let mut pairs: Vec<(&str, Option<&str>)> = raw
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (part, None),
        })
        .collect();

    if pairs.is_empty() {
        return None;
    }

    pairs.sort_unstable();

    let joined = pairs
        .into_iter()
        .map(|(k, v)| match v {
            Some(val) => format!("{k}={val}"),
            None => k.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&");

    Some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_v2_normalizes_method_path_query_order_and_content_type_params() {
        let body = br#"{"input":"hello"}"#;
        let a = compute_request_fingerprint_v2(
            "post",
            "/api/jobs",
            Some("b=2&a=1"),
            Some("application/json"),
            body,
        );
        let b = compute_request_fingerprint_v2(
            "POST",
            "/api/jobs/",
            Some("?a=1&b=2"),
            Some("Application/JSON; charset=utf-8"),
            body,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn fingerprint_v2_binds_exact_body_bytes_and_content_type() {
        let base = compute_request_fingerprint_v2(
            "POST",
            "/api/jobs",
            None,
            Some("application/json"),
            br#"{"a":1,"b":2}"#,
        );
        let reordered = compute_request_fingerprint_v2(
            "POST",
            "/api/jobs",
            None,
            Some("application/json"),
            br#"{"b":2,"a":1}"#,
        );
        let changed = compute_request_fingerprint_v2(
            "POST",
            "/api/jobs",
            None,
            Some("application/json"),
            br#"{"a":1,"b":3}"#,
        );
        let other_content_type = compute_request_fingerprint_v2(
            "POST",
            "/api/jobs",
            None,
            Some("text/plain"),
            br#"{"a":1,"b":2}"#,
        );
        assert_ne!(base, reordered);
        assert_ne!(base, changed);
        assert_ne!(base, other_content_type);
    }

    #[test]
    fn fingerprint_v2_query_change_changes_fingerprint() {
        let a = compute_request_fingerprint_v2("GET", "/api/fee-stats", Some("z=1&a=2"), None, &[]);
        let b = compute_request_fingerprint_v2("GET", "/api/fee-stats", Some("a=2&z=1"), None, &[]);
        let c = compute_request_fingerprint_v2("GET", "/api/fee-stats", Some("a=2&z=2"), None, &[]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn fingerprint_v2_domain_separated_from_v1_and_legacy_get_replays() {
        let v1 = compute_request_fingerprint("GET", "/api/fee-stats", None);
        let v2 = compute_request_fingerprint_v2("GET", "/api/fee-stats", None, None, &[]);
        assert_ne!(v1, v2);

        // Pin the exact v2 canonical string (domain-separated).
        let expected = compute_sha256_hex(
            format!(
                "encore402.request.v2\nGET\n/api/fee-stats\n\n\n{}",
                compute_sha256_hex(b"")
            )
            .as_bytes(),
        );
        assert_eq!(v2, expected);

        // Existing receipts stored under the legacy GET fingerprint still replay.
        assert!(fingerprint_matches(&v1, &v2, Some(&v1)));
        assert!(!fingerprint_matches(&v1, &v2, None));
        assert!(fingerprint_matches(&v2, &v2, Some(&v1)));
        assert!(!fingerprint_matches(&v1, &v2, Some(&v2)));
    }

    #[test]
    fn normalize_content_type_strips_parameters_and_lowercases() {
        assert_eq!(
            normalize_content_type(Some("Application/JSON; charset=utf-8")),
            "application/json"
        );
        assert_eq!(
            normalize_content_type(Some(" application/json ")),
            "application/json"
        );
        assert_eq!(normalize_content_type(None), "");
    }
}
