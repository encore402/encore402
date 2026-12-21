pub mod challenge;
pub mod crypto;
pub mod error;
pub mod job;
pub mod status;

pub use challenge::{
    OwnershipChallenge, canonical_challenge_message, sign_challenge, verify_challenge_signature,
};
pub use crypto::{
    EncryptedPayload, PayloadCipher, REQUEST_FINGERPRINT_V2_DOMAIN, compute_request_fingerprint,
    compute_request_fingerprint_v2, compute_sha256_hex, fingerprint_matches,
    normalize_content_type,
};
pub use error::ReceiptError;
pub use job::{compute_job_id, compute_job_result_bytes, job_compute_units};
pub use status::ReceiptStatus;

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use ed25519_dalek::SigningKey;
    use stellar_strkey::ed25519::PublicKey;

    use super::*;

    fn stellar_g_address(signing_key: &SigningKey) -> String {
        let vk_bytes = signing_key.verifying_key().to_bytes();
        PublicKey(vk_bytes).to_string().as_str().to_owned()
    }

    #[test]
    fn encryption_round_trip_and_sha256() {
        let key_hex = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let cipher = PayloadCipher::from_hex_key(key_hex).expect("valid hex key");
        let plaintext = br#"{"answer":42,"report":"premium-data"}"#;
        let aad = "payment_123";

        let encrypted = cipher.encrypt(plaintext, aad).expect("encrypt succeeds");
        assert_eq!(encrypted.sha256_hex, compute_sha256_hex(plaintext));
        assert_ne!(encrypted.ciphertext, plaintext);

        let decrypted = cipher
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, aad)
            .expect("decrypt succeeds");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn encryption_rejects_wrong_aad() {
        let cipher = PayloadCipher::from_bytes([7u8; 32]);
        let encrypted = cipher
            .encrypt(b"secret payload", "payment_a")
            .expect("encrypt succeeds");

        let err = cipher
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, "payment_b")
            .expect_err("wrong aad must fail");
        assert_eq!(err, ReceiptError::DecryptionFailed);
    }

    #[test]
    fn encryption_rejects_wrong_key() {
        let cipher_a = PayloadCipher::from_bytes([1u8; 32]);
        let cipher_b = PayloadCipher::from_bytes([2u8; 32]);

        let encrypted = cipher_a
            .encrypt(b"secret payload", "payment_a")
            .expect("encrypt succeeds");

        let err = cipher_b
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, "payment_a")
            .expect_err("wrong key must fail");
        assert_eq!(err, ReceiptError::DecryptionFailed);
    }

    #[test]
    fn invalid_hex_key_rejected() {
        assert_eq!(
            PayloadCipher::from_hex_key("not-hex").unwrap_err(),
            ReceiptError::InvalidKey
        );
        assert_eq!(
            PayloadCipher::from_hex_key("abcd").unwrap_err(),
            ReceiptError::InvalidKey
        );
    }

    #[test]
    fn request_fingerprint_stability() {
        let fp1 = compute_request_fingerprint("get", "/api/v1/report/", Some("b=2&a=1"));
        let fp2 = compute_request_fingerprint("GET", "//api//v1/report", Some("?a=1&b=2"));
        let fp3 = compute_request_fingerprint("POST", "/api/v1/report", Some("a=1&b=2"));
        let fp4 = compute_request_fingerprint("GET", "/api/v1/report", None);

        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp3);
        assert_ne!(fp1, fp4);
        assert_eq!(fp1.len(), 64);
    }

    #[test]
    fn ownership_challenge_valid_wrong_payer_and_expired() {
        let payer_key = SigningKey::from_bytes(&[11u8; 32]);
        let other_key = SigningKey::from_bytes(&[22u8; 32]);
        let payer_addr = stellar_g_address(&payer_key);

        let challenge = OwnershipChallenge {
            challenge_nonce: "nonce-abc-123".to_owned(),
            payment_id: "pay-001".to_owned(),
            payer_address: payer_addr,
            domain: "proxy.encore402.test".to_owned(),
            expires_at_unix: 1_700_000_120,
        };

        let valid_sig = sign_challenge(&challenge, &payer_key);
        verify_challenge_signature(&challenge, &valid_sig, 1_700_000_000)
            .expect("valid signature must pass");

        let wrong_payer_sig = sign_challenge(&challenge, &other_key);
        let err = verify_challenge_signature(&challenge, &wrong_payer_sig, 1_700_000_000)
            .expect_err("wrong payer signature must fail");
        assert_eq!(err, ReceiptError::InvalidSignature);

        let expired_err = verify_challenge_signature(&challenge, &valid_sig, 1_700_000_120)
            .expect_err("expired challenge must fail");
        assert_eq!(expired_err, ReceiptError::ChallengeExpired);

        let mut bad_addr_challenge = challenge.clone();
        bad_addr_challenge.payer_address = "NOT_A_STELLAR_ADDRESS".to_owned();
        let addr_err = verify_challenge_signature(&bad_addr_challenge, &valid_sig, 1_700_000_000)
            .expect_err("invalid address must fail");
        assert_eq!(addr_err, ReceiptError::InvalidAddress);
    }

    #[test]
    fn receipt_status_round_trip() {
        for status in [
            ReceiptStatus::PendingSettle,
            ReceiptStatus::UnknownDoNotRepay,
            ReceiptStatus::Paid,
            ReceiptStatus::Escalated,
            ReceiptStatus::Expired,
        ] {
            let s = status.as_str();
            assert_eq!(status.to_string(), s);
            assert_eq!(ReceiptStatus::from_str(s).unwrap(), status);
        }

        assert_eq!(
            ReceiptStatus::from_str("bogus").unwrap_err(),
            ReceiptError::InvalidStatus
        );
    }
}
