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

pub fn compute_request_fingerprint(method: &str, path: &str, query: Option<&str>) -> String {
    let normalized_method = method.trim().to_ascii_uppercase();
    let normalized_path = normalize_path(path);

    let canonical = match normalize_query(query) {
        Some(sorted_query) => format!("{normalized_method}\n{normalized_path}?{sorted_query}"),
        None => format!("{normalized_method}\n{normalized_path}"),
    };

    compute_sha256_hex(canonical.as_bytes())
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
