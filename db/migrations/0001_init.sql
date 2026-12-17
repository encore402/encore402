CREATE TABLE receipts (
    payment_id TEXT PRIMARY KEY,
    payer_address TEXT NOT NULL,
    recipient_address TEXT NOT NULL,
    network TEXT NOT NULL,
    asset_contract TEXT NOT NULL,
    amount_stroops BIGINT NOT NULL CHECK (amount_stroops > 0),
    request_fingerprint TEXT NOT NULL,
    auth_nonce BIGINT NOT NULL,
    signature_expiration_ledger BIGINT NOT NULL,
    auth_entry_fingerprint TEXT NOT NULL UNIQUE,
    auth_intent_fingerprint TEXT NOT NULL,
    start_ledger BIGINT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending_settle', 'unknown_do_not_repay', 'paid', 'escalated', 'expired')),
    payload_ciphertext BYTEA,
    payload_nonce BYTEA,
    payload_sha256 TEXT NOT NULL,
    settled_tx_hash TEXT,
    settled_ledger BIGINT,
    settled_op_index INTEGER,
    compute_count INTEGER NOT NULL DEFAULT 1,
    recovery_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    payload_expires_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT uq_receipts_payer_nonce UNIQUE (payer_address, auth_nonce)
);

CREATE UNIQUE INDEX uq_receipts_network_tx_op
    ON receipts (network, settled_tx_hash, settled_op_index)
    WHERE settled_tx_hash IS NOT NULL;

CREATE INDEX idx_receipts_pending_status
    ON receipts (status, created_at)
    WHERE status IN ('pending_settle', 'unknown_do_not_repay');

CREATE TABLE recovery_challenges (
    challenge_nonce TEXT PRIMARY KEY,
    payment_id TEXT NOT NULL REFERENCES receipts(payment_id) ON DELETE CASCADE,
    payer_address TEXT NOT NULL,
    domain TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    consumed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
