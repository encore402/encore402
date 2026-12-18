use std::fmt;

use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, COOKIE};
use base64::Engine;
use base64::engine::general_purpose::{
    STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_STANDARD_NO_PAD,
    URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD,
};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stellar_strkey::ed25519::PublicKey;

pub const SESSION_COOKIE_NAME: &str = "encore_session";
pub const SESSION_TTL_SECONDS: i64 = 86_400;

const SESSION_MAC_DOMAIN_SEP: &[u8] = b"encore402:session-mac:v1:";
const SEP43_MESSAGE_PREFIX: &[u8] = b"Stellar Signed Message:\n";
const SHA256_BLOCK_SIZE: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    MalformedToken,
    InvalidSignature,
    Expired,
    InvalidPayload,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedToken => write!(f, "session token is malformed"),
            Self::InvalidSignature => write!(f, "session token signature is invalid"),
            Self::Expired => write!(f, "session token has expired"),
            Self::InvalidPayload => write!(f, "session token payload is invalid"),
        }
    }
}

impl std::error::Error for SessionError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiwsError {
    ForbiddenChars,
    Expired,
    InvalidAddress,
    InvalidSignature,
}

impl fmt::Display for SiwsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForbiddenChars => write!(f, "sign-in message contains forbidden characters"),
            Self::Expired => write!(f, "sign-in challenge has expired"),
            Self::InvalidAddress => write!(f, "invalid Stellar G-address"),
            Self::InvalidSignature => write!(f, "invalid Ed25519 or SEP-43 wallet signature"),
        }
    }
}

impl std::error::Error for SiwsError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionClaims {
    pub tid: String,
    pub wal: String,
    pub exp: i64,
}

/// Derives a dedicated 32-byte HMAC key from the master encryption key bytes.
pub fn derive_session_mac_key(encryption_key_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(SESSION_MAC_DOMAIN_SEP);
    hasher.update(encryption_key_bytes);
    hasher.finalize().into()
}

/// Pure RFC 2104 HMAC-SHA256 using `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; SHA256_BLOCK_SIZE];
    if key.len() > SHA256_BLOCK_SIZE {
        let digest: [u8; 32] = Sha256::digest(key).into();
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; SHA256_BLOCK_SIZE];
    let mut opad = [0x5cu8; SHA256_BLOCK_SIZE];
    for i in 0..SHA256_BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash: [u8; 32] = inner.finalize().into();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Constant-time byte slice equality comparison.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn sign_session_token(
    mac_key: &[u8; 32],
    claims: &SessionClaims,
) -> Result<String, SessionError> {
    if claims.tid.is_empty() || claims.wal.is_empty() {
        return Err(SessionError::InvalidPayload);
    }
    let json_bytes = serde_json::to_vec(claims).map_err(|_| SessionError::InvalidPayload)?;
    let payload_b64 = BASE64_URL_SAFE_NO_PAD.encode(json_bytes);
    let mac = hmac_sha256(mac_key, payload_b64.as_bytes());
    Ok(format!("{payload_b64}.{}", hex::encode(mac)))
}

pub fn verify_session_token(
    mac_key: &[u8; 32],
    token: &str,
    now_unix: i64,
) -> Result<SessionClaims, SessionError> {
    let trimmed = token.trim();
    let Some((payload_b64, mac_hex)) = trimmed.split_once('.') else {
        return Err(SessionError::MalformedToken);
    };
    if payload_b64.is_empty() || mac_hex.contains('.') || mac_hex.len() != 64 {
        return Err(SessionError::MalformedToken);
    }

    let provided_mac = hex::decode(mac_hex).map_err(|_| SessionError::MalformedToken)?;
    let provided_mac: [u8; 32] = provided_mac
        .try_into()
        .map_err(|_| SessionError::MalformedToken)?;

    let expected_mac = hmac_sha256(mac_key, payload_b64.as_bytes());
    if !constant_time_eq(&expected_mac, &provided_mac) {
        return Err(SessionError::InvalidSignature);
    }

    let payload_bytes = BASE64_URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| SessionError::InvalidPayload)?;
    let claims: SessionClaims =
        serde_json::from_slice(&payload_bytes).map_err(|_| SessionError::InvalidPayload)?;

    if claims.tid.is_empty() || claims.wal.is_empty() {
        return Err(SessionError::InvalidPayload);
    }
    if now_unix >= claims.exp {
        return Err(SessionError::Expired);
    }

    Ok(claims)
}

pub fn should_set_secure_cookie(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    d != "localhost:4020" && !d.starts_with("localhost") && !d.starts_with("127.0.0.1")
}

pub fn build_session_cookie(token: &str, domain: &str) -> String {
    let secure = if should_set_secure_cookie(domain) {
        "; Secure"
    } else {
        ""
    };
    format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; Path=/; SameSite=Lax; Max-Age={SESSION_TTL_SECONDS}{secure}"
    )
}

pub fn build_logout_cookie(domain: &str) -> String {
    let secure = if should_set_secure_cookie(domain) {
        "; Secure"
    } else {
        ""
    };
    format!("{SESSION_COOKIE_NAME}=; HttpOnly; Path=/; SameSite=Lax; Max-Age=0{secure}")
}

pub fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for header_val in headers.get_all(COOKIE) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name.trim() == SESSION_COOKIE_NAME {
                let v = value.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn validate_stellar_g_address(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.starts_with('G') {
        return Err("wallet address must be a valid Stellar G-address");
    }
    let pk = PublicKey::from_string(trimmed)
        .map_err(|_| "wallet address failed Stellar StrKey checksum validation")?;
    VerifyingKey::from_bytes(&pk.0)
        .map_err(|_| "wallet address is not a valid Ed25519 public key")?;
    Ok(trimmed.to_string())
}

fn has_forbidden_field_chars(s: &str) -> bool {
    s.is_empty() || s.chars().any(|c| c.is_control())
}

pub fn canonical_siws_message(
    domain: &str,
    wallet_address: &str,
    nonce: &str,
    expires_at_unix: i64,
) -> String {
    format!(
        "Encore402 Tenant Sign-In\ndomain={domain}\nwallet={wallet_address}\nnonce={nonce}\nexpires_at={expires_at_unix}"
    )
}

fn decode_ed25519_signature(raw: &str) -> Result<Signature, SiwsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SiwsError::InvalidSignature);
    }

    if let Ok(bytes) = BASE64_STANDARD.decode(trimmed)
        && let Ok(arr) = <[u8; 64]>::try_from(bytes)
    {
        return Ok(Signature::from_bytes(&arr));
    }

    if let Ok(bytes) = BASE64_STANDARD_NO_PAD.decode(trimmed)
        && let Ok(arr) = <[u8; 64]>::try_from(bytes)
    {
        return Ok(Signature::from_bytes(&arr));
    }

    if let Ok(bytes) = BASE64_URL_SAFE_NO_PAD.decode(trimmed)
        && let Ok(arr) = <[u8; 64]>::try_from(bytes)
    {
        return Ok(Signature::from_bytes(&arr));
    }

    if let Ok(bytes) = hex::decode(trimmed)
        && let Ok(arr) = <[u8; 64]>::try_from(bytes)
    {
        return Ok(Signature::from_bytes(&arr));
    }

    Err(SiwsError::InvalidSignature)
}

/// Verifies a Sign-In With Stellar (SIWS) signature.
/// Accepts BOTH:
/// 1. Raw Ed25519 signature over `message.as_bytes()` (Albedo / xBull / WebCrypto).
/// 2. SEP-43 Stellar Signed Message over `SHA-256(b"Stellar Signed Message:\n" || message.as_bytes())` (Freighter `signMessage`).
pub fn verify_siws_signature(
    domain: &str,
    wallet_address: &str,
    nonce: &str,
    expires_at_unix: i64,
    signature_b64: &str,
    now_unix: i64,
) -> Result<(), SiwsError> {
    if has_forbidden_field_chars(domain)
        || has_forbidden_field_chars(wallet_address)
        || has_forbidden_field_chars(nonce)
    {
        return Err(SiwsError::ForbiddenChars);
    }

    if now_unix >= expires_at_unix {
        return Err(SiwsError::Expired);
    }

    let pk = PublicKey::from_string(wallet_address).map_err(|_| SiwsError::InvalidAddress)?;
    let verifying_key = VerifyingKey::from_bytes(&pk.0).map_err(|_| SiwsError::InvalidAddress)?;
    let signature = decode_ed25519_signature(signature_b64)?;

    let message = canonical_siws_message(domain, wallet_address, nonce, expires_at_unix);

    // Path 1: Raw Ed25519 signature over canonical message bytes.
    if verifying_key
        .verify_strict(message.as_bytes(), &signature)
        .is_ok()
    {
        return Ok(());
    }

    // Path 2: SEP-43 Freighter signed message digest.
    let mut hasher = Sha256::new();
    hasher.update(SEP43_MESSAGE_PREFIX);
    hasher.update(message.as_bytes());
    let sep43_digest = hasher.finalize();

    if verifying_key
        .verify_strict(&sep43_digest, &signature)
        .is_ok()
    {
        return Ok(());
    }

    Err(SiwsError::InvalidSignature)
}

/// Mints an isolated ephemeral Stellar Ed25519 public key `G...` and discards the private key immediately.
pub fn generate_ephemeral_guest_wallet() -> String {
    let signing_key = SigningKey::generate(&mut OsRng);
    let pk_bytes = signing_key.verifying_key().to_bytes();
    drop(signing_key);
    PublicKey(pk_bytes).to_string().as_str().to_owned()
}

/// Computes the lowercase SHA-256 hex digest of a plaintext tenant API key.
pub fn hash_api_key(plaintext: &str) -> String {
    hex::encode(Sha256::digest(plaintext.as_bytes()))
}

fn parse_api_key_candidate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let suffix = trimmed.strip_prefix("enc_live_")?;
    if suffix.is_empty() || suffix.len() > 128 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Extracts a tenant API key (`enc_live_<hex>`) from either
/// `Authorization: Bearer <key>` (case-insensitive `Bearer` scheme)
/// or `X-API-Key: <key>`.
pub fn extract_api_key_header(headers: &HeaderMap) -> Option<String> {
    for header_val in headers.get_all(AUTHORIZATION) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace)
            && scheme.eq_ignore_ascii_case("bearer")
            && let Some(key) = parse_api_key_candidate(rest)
        {
            return Some(key);
        }
    }

    for header_val in headers.get_all("x-api-key") {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        if let Some(key) = parse_api_key_candidate(raw) {
            return Some(key);
        }
    }

    None
}

/// Generates a new per-tenant API key: `(plaintext_key, key_prefix, key_hash)`.
pub fn generate_tenant_api_key() -> (String, String, String) {
    let mut random_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut random_bytes);
    let plaintext = format!("enc_live_{}", hex::encode(random_bytes));
    let key_prefix = plaintext[..17].to_string();
    let key_hash = hash_api_key(&plaintext);
    (plaintext, key_prefix, key_hash)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use ed25519_dalek::Signer;

    use super::*;

    fn wallet_for_key(sk: &SigningKey) -> String {
        PublicKey(sk.verifying_key().to_bytes())
            .to_string()
            .as_str()
            .to_owned()
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vectors() {
        // RFC 4231 Test Case 1
        let key1 = [0x0bu8; 20];
        let data1 = b"Hi There";
        let mac1 = hmac_sha256(&key1, data1);
        assert_eq!(
            hex::encode(mac1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        // RFC 4231 Test Case 2
        let key2 = b"Jefe";
        let data2 = b"what do ya want for nothing?";
        let mac2 = hmac_sha256(key2, data2);
        assert_eq!(
            hex::encode(mac2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn hmac_session_round_trip_tamper_and_expiry() {
        let mac_key = derive_session_mac_key(&[0x42u8; 32]);
        let wrong_key = derive_session_mac_key(&[0x99u8; 32]);
        let claims = SessionClaims {
            tid: "ten_0123456789abcdef".to_string(),
            wal: "GCRWBOHYPV4GHBFLQNCUULQC3HPPEBDONWER3DJOPGXEPEVCKFNPNWER".to_string(),
            exp: 2_000_000_000,
        };

        let token = sign_session_token(&mac_key, &claims).expect("sign session token");
        let verified =
            verify_session_token(&mac_key, &token, 1_999_999_000).expect("verify valid token");
        assert_eq!(verified, claims);

        // Wrong MAC key rejected.
        assert_eq!(
            verify_session_token(&wrong_key, &token, 1_999_999_000),
            Err(SessionError::InvalidSignature)
        );

        // Tampered payload rejected.
        let (payload_b64, sig_hex) = token.split_once('.').unwrap();
        let mut tampered_payload = payload_b64.as_bytes().to_vec();
        tampered_payload[0] = if tampered_payload[0] == b'e' {
            b'f'
        } else {
            b'e'
        };
        let tampered_token = format!("{}.{sig_hex}", String::from_utf8(tampered_payload).unwrap());
        assert_eq!(
            verify_session_token(&mac_key, &tampered_token, 1_999_999_000),
            Err(SessionError::InvalidSignature)
        );

        // Tampered MAC rejected.
        let mut tampered_sig = sig_hex.as_bytes().to_vec();
        tampered_sig[0] = if tampered_sig[0] == b'a' { b'b' } else { b'a' };
        let bad_sig_token = format!("{payload_b64}.{}", String::from_utf8(tampered_sig).unwrap());
        assert_eq!(
            verify_session_token(&mac_key, &bad_sig_token, 1_999_999_000),
            Err(SessionError::InvalidSignature)
        );

        // Expired token rejected at exact exp and after exp.
        assert_eq!(
            verify_session_token(&mac_key, &token, 2_000_000_000),
            Err(SessionError::Expired)
        );
        assert_eq!(
            verify_session_token(&mac_key, &token, 2_000_000_001),
            Err(SessionError::Expired)
        );

        // Malformed token rejected.
        assert_eq!(
            verify_session_token(&mac_key, "no-dot-here", 1_999_999_000),
            Err(SessionError::MalformedToken)
        );
    }

    #[test]
    fn siws_verifies_raw_ed25519_and_sep43_and_rejects_tampering() {
        let sk_alice = SigningKey::from_bytes(&[11u8; 32]);
        let sk_bob = SigningKey::from_bytes(&[22u8; 32]);
        let wallet_alice = wallet_for_key(&sk_alice);
        let wallet_bob = wallet_for_key(&sk_bob);
        let domain = "encore402.dev";
        let nonce = "nonce-siws-001";
        let exp = 2_000_000_500;
        let now = 2_000_000_000;

        let msg = canonical_siws_message(domain, &wallet_alice, nonce, exp);

        // 1. Raw Ed25519 signature (base64 & hex).
        let raw_sig = sk_alice.sign(msg.as_bytes());
        let raw_sig_b64 = BASE64_STANDARD.encode(raw_sig.to_bytes());
        let raw_sig_hex = hex::encode(raw_sig.to_bytes());

        verify_siws_signature(domain, &wallet_alice, nonce, exp, &raw_sig_b64, now)
            .expect("raw Ed25519 base64 must pass");
        verify_siws_signature(domain, &wallet_alice, nonce, exp, &raw_sig_hex, now)
            .expect("raw Ed25519 hex fallback must pass");

        // 2. SEP-43 Freighter signature (SHA-256("Stellar Signed Message:\n" || msg)).
        let mut sep43_hasher = Sha256::new();
        sep43_hasher.update(SEP43_MESSAGE_PREFIX);
        sep43_hasher.update(msg.as_bytes());
        let sep43_digest = sep43_hasher.finalize();
        let sep43_sig = sk_alice.sign(&sep43_digest);
        let sep43_sig_b64 = BASE64_STANDARD.encode(sep43_sig.to_bytes());
        let sep43_sig_hex = hex::encode(sep43_sig.to_bytes());

        verify_siws_signature(domain, &wallet_alice, nonce, exp, &sep43_sig_b64, now)
            .expect("SEP-43 Freighter base64 must pass");
        verify_siws_signature(domain, &wallet_alice, nonce, exp, &sep43_sig_hex, now)
            .expect("SEP-43 Freighter hex fallback must pass");

        // 3. Reject wrong wallet.
        assert_eq!(
            verify_siws_signature(domain, &wallet_bob, nonce, exp, &raw_sig_b64, now),
            Err(SiwsError::InvalidSignature)
        );
        assert_eq!(
            verify_siws_signature(domain, &wallet_bob, nonce, exp, &sep43_sig_b64, now),
            Err(SiwsError::InvalidSignature)
        );

        // 4. Reject signature produced by wrong signer.
        let wrong_signer_sig = BASE64_STANDARD.encode(sk_bob.sign(msg.as_bytes()).to_bytes());
        assert_eq!(
            verify_siws_signature(domain, &wallet_alice, nonce, exp, &wrong_signer_sig, now),
            Err(SiwsError::InvalidSignature)
        );

        // 5. Reject tampered nonce / domain.
        assert_eq!(
            verify_siws_signature(
                domain,
                &wallet_alice,
                "nonce-tampered",
                exp,
                &sep43_sig_b64,
                now
            ),
            Err(SiwsError::InvalidSignature)
        );
        assert_eq!(
            verify_siws_signature("evil.example", &wallet_alice, nonce, exp, &raw_sig_b64, now),
            Err(SiwsError::InvalidSignature)
        );

        // 6. Reject control-char / newline injection.
        assert_eq!(
            verify_siws_signature(
                domain,
                &wallet_alice,
                "nonce-1\ndomain=evil",
                exp,
                &raw_sig_b64,
                now
            ),
            Err(SiwsError::ForbiddenChars)
        );

        // 7. Reject expired challenge.
        assert_eq!(
            verify_siws_signature(domain, &wallet_alice, nonce, exp, &sep43_sig_b64, exp),
            Err(SiwsError::Expired)
        );

        // 8. Reject invalid Stellar StrKey address.
        assert_eq!(
            verify_siws_signature(domain, "NOT_A_WALLET", nonce, exp, &raw_sig_b64, now),
            Err(SiwsError::InvalidAddress)
        );
    }

    #[test]
    fn cookie_helpers_and_key_generators_work() {
        assert!(!should_set_secure_cookie("localhost:4020"));
        assert!(!should_set_secure_cookie("localhost"));
        assert!(!should_set_secure_cookie("127.0.0.1:4020"));
        assert!(should_set_secure_cookie("encore402.dev"));

        let cookie_local = build_session_cookie("abc.def", "localhost:4020");
        assert!(cookie_local.contains("encore_session=abc.def"));
        assert!(cookie_local.contains("HttpOnly"));
        assert!(cookie_local.contains("SameSite=Lax"));
        assert!(cookie_local.contains("Max-Age=86400"));
        assert!(!cookie_local.contains("; Secure"));

        let cookie_prod = build_session_cookie("abc.def", "encore402.dev");
        assert!(cookie_prod.contains("; Secure"));

        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_static("theme=dark; encore_session=tok123.mac456; foo=bar"),
        );
        assert_eq!(
            extract_session_cookie(&headers).as_deref(),
            Some("tok123.mac456")
        );

        let guest = generate_ephemeral_guest_wallet();
        assert!(validate_stellar_g_address(&guest).is_ok());

        let (plaintext, prefix, hash) = generate_tenant_api_key();
        assert!(plaintext.starts_with("enc_live_"));
        assert_eq!(plaintext.len(), 9 + 48);
        assert_eq!(prefix.len(), 17);
        assert_eq!(hash.len(), 64);
        assert_eq!(hash_api_key(&plaintext), hash);
    }

    #[test]
    fn extract_api_key_header_supports_bearer_and_x_api_key() {
        let (key, _, _) = generate_tenant_api_key();

        let mut bearer_headers = HeaderMap::new();
        bearer_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {key}")).unwrap(),
        );
        assert_eq!(
            extract_api_key_header(&bearer_headers).as_deref(),
            Some(key.as_str())
        );

        let mut lower_bearer_headers = HeaderMap::new();
        lower_bearer_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("bearer   {key}")).unwrap(),
        );
        assert_eq!(
            extract_api_key_header(&lower_bearer_headers).as_deref(),
            Some(key.as_str())
        );

        let mut upper_bearer_headers = HeaderMap::new();
        upper_bearer_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("BEARER {key}")).unwrap(),
        );
        assert_eq!(
            extract_api_key_header(&upper_bearer_headers).as_deref(),
            Some(key.as_str())
        );

        let mut x_api_key_headers = HeaderMap::new();
        x_api_key_headers.insert("x-api-key", HeaderValue::from_str(&key).unwrap());
        assert_eq!(
            extract_api_key_header(&x_api_key_headers).as_deref(),
            Some(key.as_str())
        );

        // Reject invalid schemes, prefixes, non-hex suffixes, and empty headers.
        let mut basic_headers = HeaderMap::new();
        basic_headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        assert!(extract_api_key_header(&basic_headers).is_none());

        let mut bad_prefix = HeaderMap::new();
        bad_prefix.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer bad_prefix_0123456789abcdef"),
        );
        assert!(extract_api_key_header(&bad_prefix).is_none());

        let mut non_hex = HeaderMap::new();
        non_hex.insert("x-api-key", HeaderValue::from_static("enc_live_nothex!!"));
        assert!(extract_api_key_header(&non_hex).is_none());

        assert!(extract_api_key_header(&HeaderMap::new()).is_none());
    }
}
