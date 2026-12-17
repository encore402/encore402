use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use stellar_strkey::ed25519::PublicKey;

use crate::error::ReceiptError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipChallenge {
    pub challenge_nonce: String,
    pub payment_id: String,
    pub payer_address: String,
    pub domain: String,
    pub expires_at_unix: i64,
}

pub fn canonical_challenge_message(c: &OwnershipChallenge) -> String {
    format!(
        "encore402:recover:v1\ndomain={}\npayment_id={}\npayer={}\nnonce={}\nexpires_at={}",
        c.domain, c.payment_id, c.payer_address, c.challenge_nonce, c.expires_at_unix
    )
}

pub fn sign_challenge(c: &OwnershipChallenge, key: &SigningKey) -> String {
    let message = canonical_challenge_message(c);
    let signature = key.sign(message.as_bytes());
    STANDARD.encode(signature.to_bytes())
}

fn has_forbidden_field_chars(s: &str) -> bool {
    s.is_empty() || s.chars().any(|c| c.is_control())
}

pub fn verify_challenge_signature(
    c: &OwnershipChallenge,
    sig_b64: &str,
    now_unix: i64,
) -> Result<(), ReceiptError> {
    if has_forbidden_field_chars(&c.domain)
        || has_forbidden_field_chars(&c.payment_id)
        || has_forbidden_field_chars(&c.payer_address)
        || has_forbidden_field_chars(&c.challenge_nonce)
    {
        return Err(ReceiptError::InvalidSignature);
    }

    if now_unix >= c.expires_at_unix {
        return Err(ReceiptError::ChallengeExpired);
    }

    let public_key =
        PublicKey::from_string(&c.payer_address).map_err(|_| ReceiptError::InvalidAddress)?;
    let verifying_key =
        VerifyingKey::from_bytes(&public_key.0).map_err(|_| ReceiptError::InvalidAddress)?;

    let sig_bytes = STANDARD
        .decode(sig_b64.trim())
        .map_err(|_| ReceiptError::InvalidSignature)?;
    let sig_array: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| ReceiptError::InvalidSignature)?;
    let signature = Signature::from_bytes(&sig_array);

    let message = canonical_challenge_message(c);
    verifying_key
        .verify_strict(message.as_bytes(), &signature)
        .map_err(|_| ReceiptError::InvalidSignature)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;
    use stellar_strkey::ed25519::PublicKey as StrkeyPublicKey;

    use super::*;

    #[test]
    fn rejects_newline_injection_in_challenge_fields() {
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let payer = StrkeyPublicKey(signing_key.verifying_key().to_bytes())
            .to_string()
            .as_str()
            .to_owned();

        let bad_challenge = OwnershipChallenge {
            challenge_nonce: "nonce-1".to_string(),
            payment_id: "pay-1\ndomain=evil.example".to_string(),
            payer_address: payer,
            domain: "encore402.local".to_string(),
            expires_at_unix: 2_000_000_000,
        };

        let sig_b64 = sign_challenge(&bad_challenge, &signing_key);

        let err = verify_challenge_signature(&bad_challenge, &sig_b64, 1_900_000_000).unwrap_err();
        assert!(matches!(err, ReceiptError::InvalidSignature));
    }
}
