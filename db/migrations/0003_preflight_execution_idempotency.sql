ALTER TABLE receipts
    DROP CONSTRAINT IF EXISTS receipts_status_check;

ALTER TABLE receipts
    ADD CONSTRAINT receipts_status_check
    CHECK (
        status IN (
            'pending_settle',
            'unknown_do_not_repay',
            'paid',
            'paid_pending_execution',
            'paid_upstream_failed',
            'escalated',
            'expired'
        )
    );

ALTER TABLE receipts
    ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'compute_before_settle'
        CHECK (execution_mode IN ('compute_before_settle', 'settle_before_compute')),
    ADD COLUMN compute_units INTEGER NOT NULL DEFAULT 1 CHECK (compute_units > 0),
    ADD COLUMN payload_ready BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN request_body_ciphertext BYTEA,
    ADD COLUMN request_body_nonce BYTEA,
    ADD COLUMN request_body_sha256 TEXT,
    ADD COLUMN execution_claimed_at TIMESTAMPTZ,
    ADD COLUMN execution_attempts INTEGER NOT NULL DEFAULT 0;

CREATE INDEX idx_receipts_execution_queue
    ON receipts (status, updated_at)
    WHERE status IN ('paid_pending_execution', 'paid_upstream_failed');

CREATE TABLE payment_reservations (
    reservation_id BIGSERIAL PRIMARY KEY,
    payment_id TEXT NOT NULL UNIQUE,
    auth_entry_fingerprint TEXT NOT NULL UNIQUE,
    payer_address TEXT NOT NULL,
    auth_nonce BIGINT NOT NULL,
    request_fingerprint TEXT NOT NULL,
    execution_mode TEXT NOT NULL
        CHECK (execution_mode IN ('compute_before_settle', 'settle_before_compute')),
    compute_units INTEGER NOT NULL CHECK (compute_units > 0),
    status TEXT NOT NULL
        CHECK (status IN ('active', 'claimed', 'completed', 'released', 'expired')),
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_payment_reservations_payer_nonce UNIQUE (payer_address, auth_nonce)
);

CREATE INDEX idx_payment_reservations_active_payer
    ON payment_reservations (payer_address, expires_at)
    WHERE status = 'active';

CREATE INDEX idx_payment_reservations_active_expiry
    ON payment_reservations (status, expires_at)
    WHERE status = 'active';
