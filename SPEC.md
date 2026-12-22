# Stellar x402 Idempotency Profile v1 — Wire Specification

**Profile ID:** `stellar-x402-idempotency-v1`
**Status:** Stable draft (implemented by this repository as the reference implementation)
**Scope:** x402 v2 `exact` scheme on Stellar (USDC SAC or compatible asset), facilitator-mediated `/verify` + `/settle`
**Testnet constraint:** All normative examples reference Stellar Testnet. This profile makes no mainnet claims.

This document is the wire-level specification. The reference-implementation mapping
(headers, state machine, recovery proof, conformance vectors) lives in
[`docs/IDEMPOTENCY_PROFILE.md`](docs/IDEMPOTENCY_PROFILE.md); facilitator
interoperability is detailed in [`docs/FACILITATOR_COMPATIBILITY.md`](docs/FACILITATOR_COMPATIBILITY.md).

---

## 1. Purpose

x402 payments are irreversible once included in a Stellar ledger. When a `/settle`
reply or the paid HTTP response drops in flight, naive retries double-charge the
payer, and compute-capable endpoints can be griefed into doing paid work for
authorizations that will never settle. This profile defines:

1. A **request idempotency key** carried in standard HTTP headers.
2. A **domain-separated request fingerprint** (v2) that binds the key to the exact
   request bytes, including the body.
3. A **receipt state machine** that makes replay, in-flight duplication, reuse
   conflicts, dropped-settle recovery, and settle-then-fail execution explicit and
   honest.
4. **Preflight (fail-closed) admission control** so no paid compute happens before
   the payment is verifiably settleable.
5. **Facilitator compatibility rules** that work with any conforming x402 v2
   `exact` Stellar facilitator and detect — but never require — native receipt
   support.

---

## 2. Headers

| Header | Direction | Semantics |
| :--- | :--- | :--- |
| `X-Payment-Id` | request (all paid calls) | Payer-chosen idempotency key. Stable across retries of one logical request. Must be `[A-Za-z0-9._-]{1,128}`. |
| `Idempotency-Key` | request (optional alias) | Standard alias for `X-Payment-Id`. If both are present they MUST be equal; unequal values are rejected with `400 idempotency_key_mismatch`. If only one is present, it is the key. |
| `PAYMENT-SIGNATURE` | request (after paying) | Unchanged from x402 v2 exact: base64 x402 payment payload. |
| `X-Encore-Idempotency-Mode` | response | `native` or `encore_local` — whether receipts are absorbed by a facilitator extension or enforced locally by the seller. |
| `X-Encore-Execution-Mode` | response | `compute_before_settle` or `settle_before_compute` for the endpoint that served the response. |
| `X-Encore-Profile` | response | Always `stellar-x402-idempotency-v1` on paid routes. |
| `X-Encore-Replay` | response | `true` when the response is a stored replay of an already-computed paid result. |
| `Retry-After` | response (`429`) | Seconds after which the payer may retry (per-payer reservation cap exceeded). |

`Idempotency-Key` is an alias, not a second key: exactly one logical key exists per
request. The profile is compatible with clients that only set the standard header.

---

## 3. Payment requirements extension

Sellers advertise the profile inside the x402 `402 Payment Required` challenge, in
`accepts[].extra.extensions.idempotency` (JSON, camelCase on the wire):

```json
{
  "profile": "stellar-x402-idempotency-v1",
  "version": 1,
  "headerNames": {
    "paymentId": "X-Payment-Id",
    "idempotencyKey": "Idempotency-Key"
  },
  "fingerprint": {
    "algorithm": "sha256",
    "canonicalization": "encore402.request.v2",
    "domain": "encore402.request.v2",
    "bodySha256": true,
    "legacyGetAccepted": true
  },
  "executionMode": "settle_before_compute",
  "bodyLimitBytes": 131072,
  "computeUnits": 64,
  "settlementsSingleFlight": true,
  "recoveryWithoutHash": true
}
```

- `executionMode` is per endpoint (Section 6): `compute_before_settle` or
  `settle_before_compute`.
- `bodyLimitBytes` is `0` for bodyless endpoints.
- `legacyGetAccepted: true` declares that receipts created under the v1 GET-only
  fingerprint remain replayable (Section 4.3).
- Unknown fields MUST be ignored by clients (forward compatibility).

---

## 4. Request fingerprint

### 4.1 v2 canonical form (normative)

```
fingerprint_v2 = SHA-256(
  "encore402.request.v2"            \n
  METHOD_uppercase_trimmed          \n
  PATH_normalized                   \n
  QUERY_sorted_or_empty             \n
  CONTENT_TYPE_normalized           \n
  SHA-256(raw_body_bytes)           (lowercase hex)
)
```

- `PATH_normalized`: path with a single leading `/`, trailing slash removed
  (except root `/`), trimmed.
- `QUERY_sorted_or_empty`: query string with leading `?` stripped, split on `&`,
  each part split on the first `=` into `(key, value)` pairs (missing value =
  `""`), pairs sorted lexicographically as raw strings, re-joined with `&`.
  Empty or absent query is the empty string.
- `CONTENT_TYPE_normalized`: media type only — value before the first `;`,
  trimmed, lowercased. Absent content type is the empty string.
- The body hash is over the **exact request bytes** as received. There is no JSON
  canonicalization: byte-level equality is the retry rule.

### 4.2 Domain separation

The literal `encore402.request.v2` first line prevents any cross-protocol replay
of a v2 fingerprint as a v1 fingerprint or as a body hash.

### 4.3 Legacy v1 acceptance (back-compat)

Receipts created before this profile used:

```
fingerprint_v1 = SHA-256(
  METHOD_uppercase_trimmed \n PATH_normalized "?" QUERY_sorted_or_empty
)
```

Sellers MUST accept replay of an existing receipt when either
`stored_fingerprint == fingerprint_v2` or
`stored_fingerprint == fingerprint_v1` for a **GET** request. v1 is never
computed for POST; a v1-only stored fingerprint on a POST route is a conflict
(`422`).

### 4.4 Exact-byte retry rule

A retry that expects a stored replay MUST send the **same header set that
contributes to the fingerprint** (`Content-Type`) and the **same body bytes**.
Whitespace, key order, or formatting changes in JSON produce a different
fingerprint and are treated as a different request (`422`). Query-string ordering
and `Content-Type` parameter differences (e.g. `; charset=utf-8`) do **not**
change the fingerprint.

---

## 5. Error semantics

All errors are JSON: `{"error": "<code>", "message": "...", ...}`.

| Status | Code | Meaning | Repay? |
| :--- | :--- | :--- | :--- |
| `402` | `payment_required` | No/invalid/unverified payment. Challenge in body. | Pay, then retry. |
| `409` | `reservation_in_flight` | An identical request (same key + fingerprint) is currently being computed or settled by another in-flight attempt. Poll the receipt instead. | Never. |
| `409` | `duplicate_authorization` | This exact Soroban authorization (payer + nonce fingerprint) is already bound to a different payment. | Never — authorization is burned. |
| `413` | `payload_too_large` | Body exceeded the endpoint `bodyLimitBytes`, rejected before `/verify`, preflight, or compute. | Not with this body. |
| `422` | `idempotency_key_reuse` | Key was already used with a **different** request fingerprint. Body includes `stored_request_fingerprint` and `request_fingerprint` as mismatch proof. | Never. |
| `422` | `compute_budget_exceeded` | Declared compute units for the request exceed the endpoint budget or the seller max per payment. Rejected before compute. | Not with this request. |
| `429` | `payer_reservation_limit` | Payer exceeded the configurable cap of concurrent active reservations. `Retry-After` present. | Retry later, no new funds needed. |
| `202` | `unknown_do_not_repay` / `execution_pending` | Settlement outcome unknown (dropped `/settle` reply) in `compute_before_settle`, or settlement confirmed but compute not yet finished in `settle_before_compute`. Body carries `payload_sha256` when already computed. | Never. Poll receipt. |
| `502` | `paid_upstream_failed` | Payment **settled**; upstream compute failed. `paid: true`, `do_not_repay: true`, `retryable: true`. | Never. Replaying the identical request retries execution only. |
| `410` | `payload_purged_after_retention` | Encrypted payload purged after retention; settlement proof (`tx_hash`, ledger) still returned. | Never. |

`202` and `502`/`503`/`504` responses MUST be treated by clients as
"do not repay": poll `GET /api/receipts/{payment_id}` (Section 7).

---

## 6. Execution modes

Two `ExecutionMode` values exist per route and are advertised in discovery and in
the 402 challenge extension.

### 6.1 `compute_before_settle` — cheap routes (paid GET)

```
decode PAYMENT-SIGNATURE
  -> validate asset / payee / amount
  -> existing-receipt fast path (replay or honest non-replay status)
  -> facilitator POST /verify
  -> strict preflight simulation (authMode=enforce) on the exact envelope
  -> authorization expiry margin vs latest ledger (configurable)
  -> explicit payer balance + recipient trustline check (defense in depth)
  -> atomic per-payment reservation in PostgreSQL (single-flight)
  -> upstream compute
  -> encrypt payload, lock pending receipt (unique payment_id, auth fingerprint, payer+nonce)
  -> facilitator POST /settle
  -> mark paid atomically on confirmed settlement (or reconcile later)
```

Compute happens **before** settlement, so a dropped settle reply still leaves the
exact bytes escrowed and recoverable. The reservation guarantees that concurrent
duplicates of one authorization produce **exactly one** compute.

### 6.2 `settle_before_compute` — expensive routes (paid POST)

```
same admission path (verify, simulate, balance/expiry, reservation)
  -> encrypt + store request body, lock pending receipt (compute_count = 0, no payload)
  -> facilitator POST /settle FIRST
  -> on confirmed settlement: status = PAID_PENDING_EXECUTION
  -> single-flight execution claim; deterministic compute
  -> success: store encrypted payload, status = PAID, compute_count = 1
  -> upstream failure: status = PAID_UPSTREAM_FAILED (502, honest error, no refund)
```

- Settlement is confirmed before any upstream compute; a griefing request can
  never burn paid compute without a settled payment.
- `PAID_PENDING_EXECUTION` receipts never serve a placeholder payload; they
  return `202 execution_pending` with `compute_count: 0` until the result exists.
- Execution retry (`paid_upstream_failed` replay, or worker recovery of a stale
  claim) never requires repayment and never triggers a second `/settle`.
- A dropped `/settle` reply in this mode yields `202 unknown_do_not_repay`; the
  reconciler confirms the on-chain settlement and execution proceeds exactly once
  (single-flight claim on the `PAID_PENDING_EXECUTION` transition).

---

## 7. Receipt & recovery surface (normative minimum)

- `GET /api/receipts/{payment_id}` — status, `execution_mode`, `compute_units`,
  `compute_count`, `payload_sha256` (when computed), `settled_tx_hash`,
  `settled_ledger`, `recovery_count`.
- `POST /api/recovery/challenge` — single-use, domain-bound Ed25519 challenge.
- `POST /api/recovery/claim` — returns the exact original paid response bytes for
  `PAID` receipts after signature verification; `409` if unpaid; `410` after
  retention purge. Recovery is always keyless (no `txHash` required from the
  payer) and never requires a second payment.

The profile requires that the receipt be durable **before** `/settle` is
attempted in `compute_before_settle`, and **before** any compute in
`settle_before_compute`, so recovery after a seller crash is always possible.

---

## 8. Preflight admission control (fail-closed)

Before any paid upstream compute, in either mode:

1. **Strict simulation:** facilitator `/verify` MUST pass, then the seller calls
   Stellar RPC `simulateTransaction` with `authMode=enforce` on the exact payment
   envelope. Simulation errors reject with `402`-class failure and **zero
   compute**.
2. **Expiry margin:** the authorization's expiration ledger must exceed
   `latest_ledger + margin` (configurable, reference-implementation default 4 ledgers) so compute +
   settle fit inside validity; otherwise reject before compute.
3. **Balance & trustline (defense in depth):** explicit payer USDC balance and
   recipient trustline/limit check via Horizon or RPC. Insufficient funding
   rejects with `402`-class failure and zero compute.
4. **Reservation:** an atomic PostgreSQL reservation (unique on `payment_id`,
   `auth_entry_fingerprint`, and `(payer, auth_nonce)`; per-payer active cap;
   TTL expiry) admits exactly one executor. Losers receive `409`
   `reservation_in_flight` without computing.
5. **Compute budget:** each endpoint declares `compute_units`; requests whose
   effective units exceed the endpoint budget or the seller-wide
   `max_compute_units_per_payment` are rejected `422` before compute. For POST,
   declared units derive from the bounded body size.

**Residual risk (honest):** balance, nonce, or ledger state can still change
between simulation and settlement; a reservation only bounds concurrency, not
chain-state drift. Short reservation TTLs, the expiry margin, per-payment compute
caps, and per-payer reservation caps bound the maximum loss. Sellers running
genuinely expensive upstreams should prefer `settle_before_compute`, price
accordingly, or escrow. This profile reduces — and does not claim to eliminate —
settlement-race griefing.

---

## 9. Facilitator compatibility

- Requirements on the facilitator are exactly the x402 v2 standard surface:
  `GET /supported`, `POST /verify`, `POST /settle`. No private status APIs, no
  seller-controlled facilitator state.
- If `/supported` advertises a native `idempotency-receipt` extension, the seller
  reports `X-Encore-Idempotency-Mode: native` (and `native: true` in discovery)
  but **still enforces the local profile**: detection never becomes a dependency
  (`depends_on_native_extension` is always `false`). If a future facilitator or
  spec absorbs receipts natively, implementations of this profile become the
  conformance/recovery layer instead of breaking.
- See [`docs/FACILITATOR_COMPATIBILITY.md`](docs/FACILITATOR_COMPATIBILITY.md)
  for the full matrix and negotiation algorithm.

---

## 10. Conformance checklist (summary)

1. 402 challenge carries `extra.extensions.idempotency` with the profile ID.
2. `X-Payment-Id` accepted; `Idempotency-Key` accepted as alias; mismatch `400`.
3. v2 fingerprint over method + path + sorted query + content type + body SHA-256,
   domain-separated; legacy v1 GET fingerprints still replay.
4. Body limit enforced (`413`) before verify/compute; over-budget rejected (`422`).
5. Atomic reservation single-flights duplicates (`409`); per-payer cap (`429`).
6. Strict preflight simulation + balance + expiry margin; all fail closed with
   zero compute.
7. Receipt durable before settle (CBS) / before compute (SBC); placeholder payloads
   never served.
8. `202 unknown_do_not_repay` / `execution_pending` and `502 paid_upstream_failed`
   semantics per Section 5; recovery never requires repayment.
9. Compatibility mode surfaced via header + discovery; native extension detected,
   never required.

Machine-checkable vectors are in
[`docs/IDEMPOTENCY_PROFILE.md`](docs/IDEMPOTENCY_PROFILE.md#11-conformance-test-vectors).
