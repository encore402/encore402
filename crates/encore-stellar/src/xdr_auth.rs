use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stellar_strkey::ed25519::PublicKey as StrkeyPublicKey;
use stellar_strkey::{Contract as StrkeyContract, Strkey};
use stellar_xdr::{
    AccountId, BytesM, ContractId, FeeBumpTransactionInnerTx, Hash, HashIdPreimage,
    HashIdPreimageSorobanAuthorization, HashIdPreimageSorobanAuthorizationWithAddress,
    HostFunction, Int128Parts, InvokeContractArgs, InvokeHostFunctionOp, Limits, Memo,
    MuxedAccount, Operation, OperationBody, Preconditions, PublicKey, ReadXdr, ScAddress, ScBytes,
    ScMap, ScMapEntry, ScSymbol, ScVal, ScVec, SequenceNumber, SorobanAddressCredentials,
    SorobanAuthorizationEntry, SorobanAuthorizedFunction, SorobanAuthorizedInvocation,
    SorobanCredentials, SorobanTransactionData, StringM, TimeBounds, TimePoint, Transaction,
    TransactionEnvelope, TransactionExt, TransactionV1Envelope, Uint256, VecM, WriteXdr,
};

use crate::error::StellarError;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthCredentialVersion {
    V1,
    V2,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifiedTransferAuth {
    pub contract_id: String,
    pub from: String,
    pub to: String,
    pub amount: i128,
    pub nonce: i64,
    pub signature_expiration_ledger: u32,
    pub credential_version: AuthCredentialVersion,
    pub is_fee_bump: bool,
    /// SHA-256 hex digest of the canonical XDR bytes of the single SorobanAuthorizationEntry.
    pub auth_entry_fingerprint: String,
    /// SHA-256 hex digest of canonical core auth fields (contract, from, to, amount, nonce, expiry, version).
    pub auth_intent_fingerprint: String,
}

/// Bounded XDR decoding limits for untrusted RPC / external inputs (prevents CWE-674 DoS).
const RPC_XDR_LIMITS: Limits = Limits {
    depth: 32,
    len: 2 * 1024 * 1024,
};

pub fn decode_transaction_envelope(
    envelope_b64: &str,
) -> Result<TransactionEnvelope, StellarError> {
    TransactionEnvelope::from_xdr_base64(envelope_b64.trim(), RPC_XDR_LIMITS)
        .map_err(|e| StellarError::XdrDecode(e.to_string()))
}

pub fn encode_transaction_envelope(env: &TransactionEnvelope) -> Result<String, StellarError> {
    env.to_xdr_base64(Limits::none())
        .map_err(|e| StellarError::XdrEncode(e.to_string()))
}

pub fn decode_auth_entry(auth_b64: &str) -> Result<SorobanAuthorizationEntry, StellarError> {
    SorobanAuthorizationEntry::from_xdr_base64(auth_b64.trim(), RPC_XDR_LIMITS)
        .map_err(|e| StellarError::XdrDecode(e.to_string()))
}

pub fn decode_soroban_transaction_data(
    data_b64: &str,
) -> Result<SorobanTransactionData, StellarError> {
    SorobanTransactionData::from_xdr_base64(data_b64.trim(), RPC_XDR_LIMITS)
        .map_err(|e| StellarError::XdrDecode(e.to_string()))
}

/// Validates that a simulated `SorobanAuthorizationEntry` returned by an RPC server
/// authorizes ONLY the exact intended single `transfer(from, to, amount)` on `contract_id`
/// with zero `sub_invocations`, BEFORE the buyer signs it (prevents CWE-20 malicious RPC signing).
pub fn verify_simulated_auth_entry_before_signing(
    entry: &SorobanAuthorizationEntry,
    expected_contract_id: &str,
    expected_from: &str,
    expected_to: &str,
    expected_amount: i128,
) -> Result<(), StellarError> {
    let (creds, _) = extract_address_credentials(&entry.credentials)?;
    let cred_addr = sc_address_to_strkey(&creds.address)?;
    if cred_addr != expected_from {
        return Err(StellarError::InvalidAuthorization(format!(
            "simulated auth credential address '{cred_addr}' does not match buyer '{expected_from}'"
        )));
    }
    if !entry.root_invocation.sub_invocations.is_empty() {
        return Err(StellarError::InvalidAuthorization(
            "simulated auth entry unexpectedly contains sub_invocations".to_string(),
        ));
    }
    let SorobanAuthorizedFunction::ContractFn(args) = &entry.root_invocation.function else {
        return Err(StellarError::InvalidAuthorization(
            "simulated auth root_invocation is not a ContractFn".to_string(),
        ));
    };
    let contract_id = sc_address_to_strkey(&args.contract_address)?;
    if contract_id != expected_contract_id {
        return Err(StellarError::InvalidAuthorization(format!(
            "simulated auth contract '{contract_id}' does not match '{expected_contract_id}'"
        )));
    }
    if args.function_name.to_utf8_string_lossy() != "transfer" || args.args.len() != 3 {
        return Err(StellarError::InvalidAuthorization(
            "simulated auth function is not transfer(from, to, amount)".to_string(),
        ));
    }
    let ScVal::Address(from_sc) = &args.args[0] else {
        return Err(StellarError::InvalidAuthorization(
            "simulated auth arg[0] is not Address".to_string(),
        ));
    };
    let ScVal::Address(to_sc) = &args.args[1] else {
        return Err(StellarError::InvalidAuthorization(
            "simulated auth arg[1] is not Address".to_string(),
        ));
    };
    let from = sc_address_to_strkey(from_sc)?;
    let to = sc_address_to_strkey(to_sc)?;
    let amount = scval_i128_to_native(&args.args[2])?;
    if from != expected_from || to != expected_to || amount != expected_amount {
        return Err(StellarError::InvalidAuthorization(format!(
            "simulated auth transfer args ({from}, {to}, {amount}) do not match expected ({expected_from}, {expected_to}, {expected_amount})"
        )));
    }
    Ok(())
}

pub fn unpack_inner_transaction(
    envelope: &TransactionEnvelope,
) -> Result<(&Transaction, bool), StellarError> {
    match envelope {
        TransactionEnvelope::Tx(v1) => Ok((&v1.tx, false)),
        TransactionEnvelope::TxFeeBump(fb) => match &fb.tx.inner_tx {
            FeeBumpTransactionInnerTx::Tx(inner_v1) => Ok((&inner_v1.tx, true)),
        },
        TransactionEnvelope::TxV0(_) => Err(StellarError::UnsupportedEnvelope("TxV0")),
    }
}

pub fn signing_key_to_g_address(signing_key: &SigningKey) -> String {
    let pk = signing_key.verifying_key().to_bytes();
    Strkey::PublicKeyEd25519(StrkeyPublicKey(pk))
        .to_string()
        .as_str()
        .to_owned()
}

pub fn sc_address_to_strkey(addr: &ScAddress) -> Result<String, StellarError> {
    match addr {
        ScAddress::Account(AccountId(PublicKey::PublicKeyTypeEd25519(Uint256(bytes)))) => {
            Ok(Strkey::PublicKeyEd25519(StrkeyPublicKey(*bytes))
                .to_string()
                .as_str()
                .to_owned())
        }
        ScAddress::Contract(ContractId(Hash(bytes))) => {
            Ok(Strkey::Contract(StrkeyContract(*bytes))
                .to_string()
                .as_str()
                .to_owned())
        }
        other => Err(StellarError::InvalidAuthorization(format!(
            "unsupported ScAddress variant: {other:?}"
        ))),
    }
}

pub fn strkey_account_to_sc_address(g_address: &str) -> Result<ScAddress, StellarError> {
    match Strkey::from_string(g_address) {
        Ok(Strkey::PublicKeyEd25519(pk)) => Ok(ScAddress::Account(AccountId(
            PublicKey::PublicKeyTypeEd25519(Uint256(pk.0)),
        ))),
        Ok(_) => Err(StellarError::InvalidAddress {
            address: g_address.to_string(),
            reason: "expected G-account Ed25519 public key".to_string(),
        }),
        Err(e) => Err(StellarError::InvalidAddress {
            address: g_address.to_string(),
            reason: e.to_string(),
        }),
    }
}

pub fn strkey_contract_to_sc_address(c_address: &str) -> Result<ScAddress, StellarError> {
    match Strkey::from_string(c_address) {
        Ok(Strkey::Contract(c)) => Ok(ScAddress::Contract(ContractId(Hash(c.0)))),
        Ok(_) => Err(StellarError::InvalidAddress {
            address: c_address.to_string(),
            reason: "expected C-contract address".to_string(),
        }),
        Err(e) => Err(StellarError::InvalidAddress {
            address: c_address.to_string(),
            reason: e.to_string(),
        }),
    }
}

pub fn scval_i128_to_native(val: &ScVal) -> Result<i128, StellarError> {
    match val {
        ScVal::I128(Int128Parts { hi, lo }) => Ok(((*hi as i128) << 64) | (*lo as i128)),
        other => Err(StellarError::InvalidTransactionStructure(format!(
            "expected ScVal::I128 amount, got {other:?}"
        ))),
    }
}

pub fn native_i128_to_scval(amount: i128) -> ScVal {
    ScVal::I128(Int128Parts {
        hi: (amount >> 64) as i64,
        lo: amount as u64,
    })
}

/// Strictly parses and verifies a Stellar x402 exact transfer envelope (including FeeBump inner tx).
pub fn extract_exact_transfer(
    envelope: &TransactionEnvelope,
) -> Result<VerifiedTransferAuth, StellarError> {
    let (tx, is_fee_bump) = unpack_inner_transaction(envelope)?;

    if tx.operations.len() != 1 {
        return Err(StellarError::InvalidTransactionStructure(format!(
            "expected exactly 1 operation, got {}",
            tx.operations.len()
        )));
    }

    let op = &tx.operations[0];
    let invoke_op = match &op.body {
        OperationBody::InvokeHostFunction(ihf) => ihf,
        other => {
            return Err(StellarError::InvalidTransactionStructure(format!(
                "expected InvokeHostFunction operation, got {other:?}"
            )));
        }
    };

    let invoke_args = match &invoke_op.host_function {
        HostFunction::InvokeContract(args) => args,
        other => {
            return Err(StellarError::InvalidTransactionStructure(format!(
                "expected HostFunction::InvokeContract, got {other:?}"
            )));
        }
    };

    let contract_id = match &invoke_args.contract_address {
        ScAddress::Contract(_) => sc_address_to_strkey(&invoke_args.contract_address)?,
        other => {
            return Err(StellarError::InvalidTransactionStructure(format!(
                "contract_address must be a C-contract, got {other:?}"
            )));
        }
    };

    if invoke_args.function_name.to_utf8_string_lossy() != "transfer" {
        return Err(StellarError::InvalidTransactionStructure(format!(
            "expected contract function 'transfer', got '{}'",
            invoke_args.function_name.to_utf8_string_lossy()
        )));
    }

    if invoke_args.args.len() != 3 {
        return Err(StellarError::InvalidTransactionStructure(format!(
            "expected 3 transfer args (from, to, amount), got {}",
            invoke_args.args.len()
        )));
    }

    let from_sc = match &invoke_args.args[0] {
        ScVal::Address(addr @ ScAddress::Account(_)) => addr,
        other => {
            return Err(StellarError::InvalidTransactionStructure(format!(
                "transfer arg[0] (from) must be an ordinary G-account ScAddress::Account, got {other:?}"
            )));
        }
    };
    let to_sc = match &invoke_args.args[1] {
        ScVal::Address(addr) => addr,
        other => {
            return Err(StellarError::InvalidTransactionStructure(format!(
                "transfer arg[1] (to) must be ScVal::Address, got {other:?}"
            )));
        }
    };
    let amount = scval_i128_to_native(&invoke_args.args[2])?;
    if amount <= 0 {
        return Err(StellarError::InvalidTransactionStructure(format!(
            "transfer amount must be positive, got {amount}"
        )));
    }

    let from = sc_address_to_strkey(from_sc)?;
    let to = sc_address_to_strkey(to_sc)?;

    if invoke_op.auth.len() != 1 {
        return Err(StellarError::InvalidAuthorization(format!(
            "expected exactly 1 SorobanAuthorizationEntry, got {}",
            invoke_op.auth.len()
        )));
    }

    let auth_entry = &invoke_op.auth[0];
    let (creds, credential_version) = extract_address_credentials(&auth_entry.credentials)?;

    if &creds.address != from_sc {
        return Err(StellarError::InvalidAuthorization(
            "authorization credential address does not match transfer 'from' address".to_string(),
        ));
    }

    if !auth_entry.root_invocation.sub_invocations.is_empty() {
        return Err(StellarError::InvalidAuthorization(
            "root_invocation must not contain sub_invocations".to_string(),
        ));
    }

    match &auth_entry.root_invocation.function {
        SorobanAuthorizedFunction::ContractFn(auth_fn) => {
            if auth_fn != invoke_args {
                return Err(StellarError::InvalidAuthorization(
                    "root_invocation contract function does not exactly match top-level transfer call"
                        .to_string(),
                ));
            }
        }
        other => {
            return Err(StellarError::InvalidAuthorization(format!(
                "expected ContractFn in root_invocation, got {other:?}"
            )));
        }
    }

    let auth_xdr_bytes = auth_entry
        .to_xdr(Limits::none())
        .map_err(|e| StellarError::XdrEncode(e.to_string()))?;
    let auth_entry_fingerprint = hex::encode(Sha256::digest(&auth_xdr_bytes));

    let intent_canonical = format!(
        "{contract_id}|{from}|{to}|{amount}|{}|{}|{credential_version:?}",
        creds.nonce, creds.signature_expiration_ledger
    );
    let auth_intent_fingerprint = hex::encode(Sha256::digest(intent_canonical.as_bytes()));

    Ok(VerifiedTransferAuth {
        contract_id,
        from,
        to,
        amount,
        nonce: creds.nonce,
        signature_expiration_ledger: creds.signature_expiration_ledger,
        credential_version,
        is_fee_bump,
        auth_entry_fingerprint,
        auth_intent_fingerprint,
    })
}

fn extract_address_credentials(
    credentials: &SorobanCredentials,
) -> Result<(&SorobanAddressCredentials, AuthCredentialVersion), StellarError> {
    match credentials {
        SorobanCredentials::Address(c) => Ok((c, AuthCredentialVersion::V1)),
        SorobanCredentials::AddressV2(c) => Ok((c, AuthCredentialVersion::V2)),
        SorobanCredentials::SourceAccount => Err(StellarError::InvalidAuthorization(
            "SorobanCredentials::SourceAccount is not permitted for x402 exact".to_string(),
        )),
        SorobanCredentials::AddressWithDelegates(_) => Err(StellarError::InvalidAuthorization(
            "SorobanCredentials::AddressWithDelegates is not permitted for x402 exact".to_string(),
        )),
    }
}

/// Builds an unsigned Stellar v1 TransactionEnvelope invoking `USDC_SAC.transfer(from, to, amount)`
/// using `NULL_ACCOUNT` (32 zero bytes, seq_num = 0) as the outer source account so Soroban RPC
/// simulation emits `SorobanCredentials::Address` (never `SourceAccount`), per `@x402/stellar` v2.
pub fn build_unsigned_transfer_tx(
    contract_c_address: &str,
    from_g_address: &str,
    to_g_address: &str,
    amount: i128,
) -> Result<TransactionEnvelope, StellarError> {
    let contract_addr = strkey_contract_to_sc_address(contract_c_address)?;
    let from_addr = strkey_account_to_sc_address(from_g_address)?;
    let to_addr = strkey_account_to_sc_address(to_g_address)?;

    let fn_name = ScSymbol(
        StringM::try_from("transfer").map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    );
    let args = VecM::try_from(vec![
        ScVal::Address(from_addr),
        ScVal::Address(to_addr),
        native_i128_to_scval(amount),
    ])
    .map_err(|e| StellarError::XdrEncode(e.to_string()))?;

    let op = Operation {
        source_account: None,
        body: OperationBody::InvokeHostFunction(InvokeHostFunctionOp {
            host_function: HostFunction::InvokeContract(InvokeContractArgs {
                contract_address: contract_addr,
                function_name: fn_name,
                args,
            }),
            auth: VecM::default(),
        }),
    };

    let tx = Transaction {
        // NULL_ACCOUNT (GAAAA...WHF) with sequence 0 so facilitator sponsors fees and simulation emits Address credentials.
        source_account: MuxedAccount::Ed25519(Uint256([0u8; 32])),
        fee: 100,
        seq_num: SequenceNumber(0),
        // Stellar JS SDK's `assembleTransaction(...).build()` inside @x402/stellar requires TimeBounds (0 = infinite).
        cond: Preconditions::Time(TimeBounds {
            min_time: TimePoint(0),
            max_time: TimePoint(0),
        }),
        memo: Memo::None,
        operations: VecM::try_from(vec![op]).map_err(|e| StellarError::XdrEncode(e.to_string()))?,
        ext: TransactionExt::V0,
    };

    Ok(TransactionEnvelope::Tx(TransactionV1Envelope {
        tx,
        signatures: VecM::default(),
    }))
}

/// Signs a simulated `SorobanAuthorizationEntry` using `HashIdPreimage::SorobanAuthorization` (V1)
/// or `HashIdPreimage::SorobanAuthorizationWithAddress` (CAP-71 V2) and the payer's Ed25519 key,
/// setting the provided `nonce` and `signature_expiration_ledger`.
pub fn sign_soroban_auth_entry(
    entry: &SorobanAuthorizationEntry,
    network_passphrase: &str,
    signing_key: &SigningKey,
    nonce: i64,
    signature_expiration_ledger: u32,
) -> Result<SorobanAuthorizationEntry, StellarError> {
    let mut updated = entry.clone();
    let (address, is_v2) = match &updated.credentials {
        SorobanCredentials::Address(c) => (c.address.clone(), false),
        SorobanCredentials::AddressV2(c) => (c.address.clone(), true),
        other => {
            return Err(StellarError::InvalidAuthorization(format!(
                "cannot sign non-address SorobanCredentials: {other:?}"
            )));
        }
    };

    let network_id = Hash(Sha256::digest(network_passphrase.as_bytes()).into());
    let preimage = if is_v2 {
        HashIdPreimage::SorobanAuthorizationWithAddress(
            HashIdPreimageSorobanAuthorizationWithAddress {
                network_id,
                nonce,
                signature_expiration_ledger,
                address: address.clone(),
                invocation: updated.root_invocation.clone(),
            },
        )
    } else {
        HashIdPreimage::SorobanAuthorization(HashIdPreimageSorobanAuthorization {
            network_id,
            nonce,
            signature_expiration_ledger,
            invocation: updated.root_invocation.clone(),
        })
    };

    let preimage_xdr = preimage
        .to_xdr(Limits::none())
        .map_err(|e| StellarError::XdrEncode(e.to_string()))?;
    let payload_hash: [u8; 32] = Sha256::digest(&preimage_xdr).into();
    let signature = signing_key.sign(&payload_hash);

    let pk_sym = ScSymbol(
        StringM::try_from("public_key").map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    );
    let sig_sym = ScSymbol(
        StringM::try_from("signature").map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    );
    let pk_val = ScVal::Bytes(ScBytes(
        BytesM::try_from(signing_key.verifying_key().to_bytes().to_vec())
            .map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    ));
    let sig_val = ScVal::Bytes(ScBytes(
        BytesM::try_from(signature.to_bytes().to_vec())
            .map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    ));

    // Keys in ScMap MUST be sorted lexicographically ("public_key" < "signature").
    let sig_map = ScVal::Map(Some(ScMap(
        VecM::try_from(vec![
            ScMapEntry {
                key: ScVal::Symbol(pk_sym),
                val: pk_val,
            },
            ScMapEntry {
                key: ScVal::Symbol(sig_sym),
                val: sig_val,
            },
        ])
        .map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    )));
    let sig_vec = ScVal::Vec(Some(ScVec(
        VecM::try_from(vec![sig_map]).map_err(|e| StellarError::XdrEncode(e.to_string()))?,
    )));

    let new_creds = SorobanAddressCredentials {
        address,
        nonce,
        signature_expiration_ledger,
        signature: sig_vec,
    };
    updated.credentials = if is_v2 {
        SorobanCredentials::AddressV2(new_creds)
    } else {
        SorobanCredentials::Address(new_creds)
    };
    Ok(updated)
}

/// Attaches signed `SorobanAuthorizationEntry` items and simulated `SorobanTransactionData`
/// to an unsigned transfer transaction envelope (keeping outer `signatures` empty for sponsor).
pub fn attach_auth_and_soroban_data(
    mut envelope: TransactionEnvelope,
    auth_entries: Vec<SorobanAuthorizationEntry>,
    soroban_data: SorobanTransactionData,
    min_resource_fee: u32,
) -> Result<TransactionEnvelope, StellarError> {
    let TransactionEnvelope::Tx(ref mut v1) = envelope else {
        return Err(StellarError::UnsupportedEnvelope(
            "expected TransactionEnvelope::Tx",
        ));
    };

    let mut ops = v1.tx.operations.to_vec();
    if ops.len() != 1 {
        return Err(StellarError::InvalidTransactionStructure(
            "expected 1 operation".to_string(),
        ));
    }
    match &mut ops[0].body {
        OperationBody::InvokeHostFunction(ihf) => {
            ihf.auth =
                VecM::try_from(auth_entries).map_err(|e| StellarError::XdrEncode(e.to_string()))?;
        }
        _ => {
            return Err(StellarError::InvalidTransactionStructure(
                "expected InvokeHostFunction".to_string(),
            ));
        }
    }
    v1.tx.operations = VecM::try_from(ops).map_err(|e| StellarError::XdrEncode(e.to_string()))?;
    v1.tx.fee = 100u32.saturating_add(min_resource_fee);
    v1.tx.ext = TransactionExt::V1(soroban_data);
    Ok(envelope)
}

/// Helper to build a synthetic signed transfer envelope for unit tests and negative-control testing.
pub fn build_signed_transfer_envelope_for_test(
    signing_key: &SigningKey,
    contract_c_address: &str,
    to_g_address: &str,
    amount: i128,
    nonce: i64,
    signature_expiration_ledger: u32,
    network_passphrase: &str,
) -> Result<TransactionEnvelope, StellarError> {
    build_signed_transfer_envelope_with_version(
        signing_key,
        contract_c_address,
        to_g_address,
        amount,
        nonce,
        signature_expiration_ledger,
        network_passphrase,
        AuthCredentialVersion::V1,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_signed_transfer_envelope_with_version(
    signing_key: &SigningKey,
    contract_c_address: &str,
    to_g_address: &str,
    amount: i128,
    nonce: i64,
    signature_expiration_ledger: u32,
    network_passphrase: &str,
    version: AuthCredentialVersion,
) -> Result<TransactionEnvelope, StellarError> {
    let from_g = signing_key_to_g_address(signing_key);
    let mut env = build_unsigned_transfer_tx(contract_c_address, &from_g, to_g_address, amount)?;

    let invoke_args = match &env {
        TransactionEnvelope::Tx(v1) => match &v1.tx.operations[0].body {
            OperationBody::InvokeHostFunction(ihf) => match &ihf.host_function {
                HostFunction::InvokeContract(args) => args.clone(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };

    let base_creds = SorobanAddressCredentials {
        address: strkey_account_to_sc_address(&from_g)?,
        nonce,
        signature_expiration_ledger,
        signature: ScVal::Void,
    };
    let draft_entry = SorobanAuthorizationEntry {
        credentials: match version {
            AuthCredentialVersion::V1 => SorobanCredentials::Address(base_creds),
            AuthCredentialVersion::V2 => SorobanCredentials::AddressV2(base_creds),
        },
        root_invocation: SorobanAuthorizedInvocation {
            function: SorobanAuthorizedFunction::ContractFn(invoke_args),
            sub_invocations: VecM::default(),
        },
    };
    let signed_entry = sign_soroban_auth_entry(
        &draft_entry,
        network_passphrase,
        signing_key,
        nonce,
        signature_expiration_ledger,
    )?;

    if let TransactionEnvelope::Tx(ref mut v1) = env {
        let mut ops = v1.tx.operations.to_vec();
        if let OperationBody::InvokeHostFunction(ref mut ihf) = ops[0].body {
            ihf.auth = VecM::try_from(vec![signed_entry])
                .map_err(|e| StellarError::XdrEncode(e.to_string()))?;
        }
        v1.tx.operations =
            VecM::try_from(ops).map_err(|e| StellarError::XdrEncode(e.to_string()))?;
    }

    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{STELLAR_TESTNET_PASSPHRASE, STELLAR_TESTNET_USDC_SAC};
    use stellar_xdr::{FeeBumpTransaction, FeeBumpTransactionEnvelope, FeeBumpTransactionExt};

    fn test_key(seed_byte: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed_byte; 32])
    }

    #[test]
    fn extracts_v1_and_fee_bump_with_identical_auth_fingerprint() {
        let payer = test_key(7);
        let recipient = test_key(9);
        let to_g = signing_key_to_g_address(&recipient);

        let env_v1 = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000, // 0.01 USDC
            424242,
            1_000_500,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("build signed envelope");

        let parsed_v1 = extract_exact_transfer(&env_v1).expect("extract v1");
        assert!(!parsed_v1.is_fee_bump);
        assert_eq!(parsed_v1.credential_version, AuthCredentialVersion::V1);
        assert_eq!(parsed_v1.amount, 100_000);
        assert_eq!(parsed_v1.nonce, 424242);
        assert_eq!(parsed_v1.contract_id, STELLAR_TESTNET_USDC_SAC);

        // Wrap same inner tx inside a FeeBumpTransaction sponsored by a facilitator key
        let facilitator = test_key(33);
        let inner_v1 = match env_v1 {
            TransactionEnvelope::Tx(v1) => v1,
            _ => unreachable!(),
        };
        let fee_bump_env = TransactionEnvelope::TxFeeBump(FeeBumpTransactionEnvelope {
            tx: FeeBumpTransaction {
                fee_source: MuxedAccount::Ed25519(Uint256(facilitator.verifying_key().to_bytes())),
                fee: 20_000,
                inner_tx: FeeBumpTransactionInnerTx::Tx(inner_v1),
                ext: FeeBumpTransactionExt::V0,
            },
            signatures: VecM::default(),
        });

        let parsed_fb = extract_exact_transfer(&fee_bump_env).expect("extract fee bump");
        assert!(parsed_fb.is_fee_bump);
        assert_eq!(
            parsed_fb.auth_entry_fingerprint,
            parsed_v1.auth_entry_fingerprint
        );
        assert_eq!(
            parsed_fb.auth_intent_fingerprint,
            parsed_v1.auth_intent_fingerprint
        );
    }

    #[test]
    fn supports_protocol_28_cap71_address_v2_credentials() {
        let payer = test_key(13);
        let recipient = test_key(14);
        let to_g = signing_key_to_g_address(&recipient);

        let env_v2 = build_signed_transfer_envelope_with_version(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000,
            987654,
            1_500_000,
            STELLAR_TESTNET_PASSPHRASE,
            AuthCredentialVersion::V2,
        )
        .expect("build v2 envelope");

        let parsed = extract_exact_transfer(&env_v2).expect("extract v2");
        assert_eq!(parsed.credential_version, AuthCredentialVersion::V2);
        assert_eq!(parsed.nonce, 987654);
    }

    #[test]
    fn identical_amount_and_parties_with_different_nonce_produce_distinct_fingerprints() {
        let payer = test_key(11);
        let recipient = test_key(12);
        let to_g = signing_key_to_g_address(&recipient);

        let order_a = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000,
            111_111,
            1_000_500,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("order A");
        let order_b = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            100_000,
            222_222,
            1_000_500,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("order B");

        let parsed_a = extract_exact_transfer(&order_a).expect("parse A");
        let parsed_b = extract_exact_transfer(&order_b).expect("parse B");

        assert_eq!(parsed_a.from, parsed_b.from);
        assert_eq!(parsed_a.to, parsed_b.to);
        assert_eq!(parsed_a.amount, parsed_b.amount);
        assert_ne!(parsed_a.nonce, parsed_b.nonce);
        assert_ne!(
            parsed_a.auth_entry_fingerprint,
            parsed_b.auth_entry_fingerprint
        );
        assert_ne!(
            parsed_a.auth_intent_fingerprint,
            parsed_b.auth_intent_fingerprint
        );
    }

    #[test]
    fn rejects_non_positive_amount() {
        let payer = test_key(15);
        let recipient = test_key(16);
        let to_g = signing_key_to_g_address(&recipient);

        let zero_env = build_signed_transfer_envelope_for_test(
            &payer,
            STELLAR_TESTNET_USDC_SAC,
            &to_g,
            0,
            999,
            1_000_500,
            STELLAR_TESTNET_PASSPHRASE,
        )
        .expect("build zero env");

        let err = extract_exact_transfer(&zero_env).expect_err("must reject 0 amount");
        assert!(err.to_string().contains("positive"));
    }
}
