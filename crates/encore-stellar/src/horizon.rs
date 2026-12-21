use ed25519_dalek::{Signer, SigningKey};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
use stellar_strkey::Strkey;
use stellar_xdr::{
    AccountId, AlphaNum4, Asset, AssetCode4, ChangeTrustAsset, ChangeTrustOp, DecoratedSignature,
    EnvelopeType, Limits, Memo, MuxedAccount, Operation, OperationBody, PathPaymentStrictReceiveOp,
    Preconditions, PublicKey, SequenceNumber, Signature, SignatureHint, Transaction,
    TransactionEnvelope, TransactionExt, TransactionSignaturePayload,
    TransactionSignaturePayloadTaggedTransaction, TransactionV1Envelope, Uint256, VecM, WriteXdr,
};

use crate::error::StellarError;
use crate::types::{
    DEFAULT_TESTNET_HORIZON_URL, STELLAR_TESTNET_PASSPHRASE, STELLAR_TESTNET_USDC_ISSUER,
};
use crate::xdr_auth::signing_key_to_g_address;

#[derive(Debug, Deserialize)]
struct HorizonAccount {
    sequence: String,
}

#[derive(Debug, Deserialize)]
struct HorizonBalancesResponse {
    #[serde(default)]
    balances: Vec<HorizonBalance>,
}

#[derive(Debug, Deserialize)]
struct HorizonBalance {
    asset_type: String,
    #[serde(default)]
    asset_code: Option<String>,
    #[serde(default)]
    asset_issuer: Option<String>,
    balance: String,
    #[serde(default)]
    limit: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HorizonSubmitResponse {
    hash: Option<String>,
    successful: Option<bool>,
}

pub fn parse_stellar_amount_stroops(value: &str) -> Result<i128, StellarError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(StellarError::PreflightFailed(format!(
            "invalid Stellar amount '{value}'"
        )));
    }
    let mut parts = trimmed.split('.');
    let whole = parts.next().unwrap_or_default();
    let fraction = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 7
    {
        return Err(StellarError::PreflightFailed(format!(
            "invalid Stellar amount '{value}'"
        )));
    }
    let whole_value: i128 = whole
        .parse()
        .map_err(|_| StellarError::PreflightFailed(format!("invalid Stellar amount '{value}'")))?;
    let fraction_padded = format!("{fraction:0<7}");
    let fraction_value: i128 = fraction_padded
        .parse()
        .map_err(|_| StellarError::PreflightFailed(format!("invalid Stellar amount '{value}'")))?;
    whole_value
        .checked_mul(10_000_000)
        .and_then(|v| v.checked_add(fraction_value))
        .ok_or_else(|| StellarError::PreflightFailed(format!("amount overflow '{value}'")))
}

async fn fetch_horizon_account(
    http: &Client,
    horizon_url: &str,
    account: &str,
    role: &str,
) -> Result<HorizonBalancesResponse, StellarError> {
    let response = http
        .get(format!(
            "{}/accounts/{}",
            horizon_url.trim_end_matches('/'),
            account
        ))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(StellarError::PreflightFailed(format!(
            "{role} account lookup returned HTTP {}: {}",
            status.as_u16(),
            body.chars().take(200).collect::<String>()
        )));
    }
    response.json().await.map_err(|err| {
        StellarError::PreflightFailed(format!("{role} account response malformed: {err}"))
    })
}

fn find_testnet_usdc_balance<'a>(
    balances: &'a [HorizonBalance],
    role: &str,
) -> Result<&'a HorizonBalance, StellarError> {
    balances
        .iter()
        .find(|entry| {
            entry.asset_type != "native"
                && entry.asset_code.as_deref() == Some("USDC")
                && entry.asset_issuer.as_deref() == Some(STELLAR_TESTNET_USDC_ISSUER)
        })
        .ok_or_else(|| {
            StellarError::PreflightFailed(format!("{role} has no Stellar Testnet USDC trustline"))
        })
}

/// Defense-in-depth funding check performed after strict auth simulation.
pub async fn verify_usdc_payment_funding(
    horizon_url: &str,
    payer: &str,
    recipient: &str,
    required_stroops: i128,
) -> Result<(), StellarError> {
    if required_stroops <= 0 {
        return Err(StellarError::PreflightFailed(
            "required payment amount must be positive".to_string(),
        ));
    }
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;

    let payer_account = fetch_horizon_account(&http, horizon_url, payer, "payer").await?;
    let payer_balance = find_testnet_usdc_balance(&payer_account.balances, "payer")?;
    let available = parse_stellar_amount_stroops(&payer_balance.balance)?;
    if available < required_stroops {
        return Err(StellarError::PreflightFailed(format!(
            "payer USDC balance {available} is below required amount {required_stroops}"
        )));
    }

    let recipient_account =
        fetch_horizon_account(&http, horizon_url, recipient, "recipient").await?;
    let recipient_balance = find_testnet_usdc_balance(&recipient_account.balances, "recipient")?;
    let limit = recipient_balance
        .limit
        .as_deref()
        .map(parse_stellar_amount_stroops)
        .transpose()?
        .unwrap_or(0);
    if limit <= 0 {
        return Err(StellarError::PreflightFailed(
            "recipient USDC trustline limit is zero".to_string(),
        ));
    }
    Ok(())
}

fn usdc_classic_asset() -> Result<Asset, StellarError> {
    let issuer_pk = match Strkey::from_string(STELLAR_TESTNET_USDC_ISSUER) {
        Ok(Strkey::PublicKeyEd25519(pk)) => Uint256(pk.0),
        _ => {
            return Err(StellarError::InvalidAddress {
                address: STELLAR_TESTNET_USDC_ISSUER.to_string(),
                reason: "invalid USDC issuer G-address".to_string(),
            });
        }
    };
    Ok(Asset::CreditAlphanum4(AlphaNum4 {
        asset_code: AssetCode4(*b"USDC"),
        issuer: AccountId(PublicKey::PublicKeyTypeEd25519(issuer_pk)),
    }))
}

fn sign_classic_tx(
    tx: Transaction,
    signing_key: &SigningKey,
    network_passphrase: &str,
) -> Result<TransactionEnvelope, StellarError> {
    let network_id = stellar_xdr::Hash(Sha256::digest(network_passphrase.as_bytes()).into());
    let sig_payload = TransactionSignaturePayload {
        network_id,
        tagged_transaction: TransactionSignaturePayloadTaggedTransaction::Tx(tx.clone()),
    };
    let payload_xdr = sig_payload
        .to_xdr(Limits::none())
        .map_err(|e| StellarError::XdrEncode(e.to_string()))?;
    let tx_hash: [u8; 32] = Sha256::digest(&payload_xdr).into();
    let sig = signing_key.sign(&tx_hash);

    let pk_bytes = signing_key.verifying_key().to_bytes();
    let hint = SignatureHint([pk_bytes[28], pk_bytes[29], pk_bytes[30], pk_bytes[31]]);
    let decorated = DecoratedSignature {
        hint,
        signature: Signature(
            sig.to_bytes()
                .to_vec()
                .try_into()
                .map_err(|e: stellar_xdr::Error| StellarError::XdrEncode(e.to_string()))?,
        ),
    };

    // Keep EnvelopeType referenced cleanly for classic signing invariant.
    let _ = EnvelopeType::Tx;

    Ok(TransactionEnvelope::Tx(TransactionV1Envelope {
        tx,
        signatures: VecM::try_from(vec![decorated])
            .map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    }))
}

/// Funds a Testnet G-account via Friendbot and establishes a USDC trustline.
/// When `swap_usdc_stroops > 0`, also swaps XLM -> USDC via PathPaymentStrictReceive.
pub async fn fund_testnet_account_with_usdc(
    signing_key: &SigningKey,
    swap_usdc_stroops: i64,
) -> Result<String, StellarError> {
    let http = Client::builder().timeout(Duration::from_secs(45)).build()?;
    let g_addr = signing_key_to_g_address(signing_key);

    // 1. Friendbot funding (10,000 Testnet XLM)
    let fb_resp = http
        .get(format!("https://friendbot.stellar.org?addr={g_addr}"))
        .send()
        .await?;
    if !fb_resp.status().is_success() {
        let status = fb_resp.status().as_u16();
        let body = fb_resp.text().await.unwrap_or_default();
        return Err(StellarError::FacilitatorHttp { status, body });
    }

    // 2. Fetch current sequence number from Horizon Testnet
    let acct: HorizonAccount = http
        .get(format!("{DEFAULT_TESTNET_HORIZON_URL}/accounts/{g_addr}"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let next_seq = acct
        .sequence
        .parse::<i64>()
        .map_err(|e| StellarError::MalformedRpcResponse(format!("bad sequence: {e}")))?
        + 1;

    let pk_bytes = signing_key.verifying_key().to_bytes();
    let usdc_asset = usdc_classic_asset()?;
    let trust_asset = match &usdc_asset {
        Asset::CreditAlphanum4(a4) => ChangeTrustAsset::CreditAlphanum4(a4.clone()),
        _ => unreachable!(),
    };

    let mut ops = vec![Operation {
        source_account: None,
        body: OperationBody::ChangeTrust(ChangeTrustOp {
            line: trust_asset,
            limit: i64::MAX,
        }),
    }];

    if swap_usdc_stroops > 0 {
        ops.push(Operation {
            source_account: None,
            body: OperationBody::PathPaymentStrictReceive(PathPaymentStrictReceiveOp {
                send_asset: Asset::Native,
                // Allow up to 2,000 Testnet XLM for a 5.00 USDC Testnet swap (Testnet DEX spreads can be wide)
                send_max: 2_000 * 10_000_000,
                destination: MuxedAccount::Ed25519(Uint256(pk_bytes)),
                dest_asset: usdc_asset,
                dest_amount: swap_usdc_stroops,
                path: VecM::default(),
            }),
        });
    }

    let op_count = ops.len() as u32;
    let tx = Transaction {
        source_account: MuxedAccount::Ed25519(Uint256(pk_bytes)),
        fee: 1_000 * op_count,
        seq_num: SequenceNumber(next_seq),
        cond: Preconditions::None,
        memo: Memo::None,
        operations: VecM::try_from(ops).map_err(|e| StellarError::XdrEncode(e.to_string()))?,
        ext: TransactionExt::V0,
    };

    let signed_env = sign_classic_tx(tx, signing_key, STELLAR_TESTNET_PASSPHRASE)?;
    let env_b64 = signed_env
        .to_xdr_base64(Limits::none())
        .map_err(|e| StellarError::XdrEncode(e.to_string()))?;

    let submit_resp = http
        .post(format!("{DEFAULT_TESTNET_HORIZON_URL}/transactions"))
        .form(&[("tx", env_b64)])
        .send()
        .await?;
    let status = submit_resp.status();
    if !status.is_success() {
        let body = submit_resp.text().await.unwrap_or_default();
        return Err(StellarError::FacilitatorHttp {
            status: status.as_u16(),
            body,
        });
    }
    let parsed: HorizonSubmitResponse = submit_resp.json().await?;
    if parsed.successful != Some(true) {
        return Err(StellarError::MalformedRpcResponse(
            "Horizon classic funding tx did not report successful=true".to_string(),
        ));
    }
    let hash = parsed.hash.unwrap_or_default();
    if hash.trim().is_empty() {
        return Err(StellarError::MalformedRpcResponse(
            "Horizon classic funding tx omitted transaction hash".to_string(),
        ));
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stellar_amounts_into_stroops() {
        assert_eq!(parse_stellar_amount_stroops("0.01").expect("0.01"), 100_000);
        assert_eq!(parse_stellar_amount_stroops("1").expect("1"), 10_000_000);
        assert_eq!(
            parse_stellar_amount_stroops("1.0000000").expect("1.0000000"),
            10_000_000
        );
        assert_eq!(
            parse_stellar_amount_stroops("0.0000001").expect("1 stroop"),
            1
        );
        assert_eq!(
            parse_stellar_amount_stroops("12345.6789012").expect("max precision"),
            123_456_789_012
        );
    }

    #[test]
    fn rejects_invalid_stellar_amounts() {
        assert!(parse_stellar_amount_stroops("").is_err());
        assert!(parse_stellar_amount_stroops("-1").is_err());
        assert!(parse_stellar_amount_stroops("+1").is_err());
        assert!(parse_stellar_amount_stroops("1.23456789").is_err());
        assert!(parse_stellar_amount_stroops("1.2.3").is_err());
        assert!(parse_stellar_amount_stroops("abc").is_err());
        assert!(parse_stellar_amount_stroops(".5").is_err());
    }
}
