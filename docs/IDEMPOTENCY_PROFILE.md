# Stellar x402 Idempotency Profile v1 — Reference Implementation Notes

Encore402 is the **reference implementation** of the wire specification in
[`SPEC.md`](../SPEC.md) (`stellar-x402-idempotency-v1`). This document maps every
normative requirement to the code that implements it, defines the receipt state
machine as deployed here, records the recovery proof, and lists conformance test
vectors.

---

## 1. Header handling (reference)

| Requirement | Implementation |
| :--- | :--- |
| `X-Payment-Id` key extraction + validation `[A-Za-z0-9._-]{1,128}` | `crates/encore-seller/src/handlers.rs` (`extract_idempotency_key`) |
| `Idempotency-Key` alias; `400 idempotency_key_mismatch` when both differ | same |
| Response headers `X-Encore-Idempotency-Mode`, `X-Encore-Execution-Mode`, `X-Encore-Profile` | `handle_paid_request` |
| `X-Encore-Replay: true` on stored replays | `replay_paid_receipt_response` |

## 2. Fingerprint canonical form (reference)

Implemented in `crates/encore-receipt/src/crypto.rs`:

- v2: `compute_request_fingerprint_v2` — domain `encore402.request.v2`, uppercase
  trimmed method, normalized path, `normalize_query_v2` (sorted raw `(k,v)` pairs),
  `normalize_content_type` (media type before `;`, lowercased), SHA-256 hex of the
  exact body bytes.
- Legacy v1 GET: `compute_request_fingerprint` — accepted for replay only via
  `fingerprint_matches(stored, v2_candidate, Some(v1_candidate))`.

## 3. Receipt state machine (as deployed)

States are the `receipts.status` CHECK-constrained values in
`db/migrations/` (`0001` base, `0003_preflight_execution_idempotency.sql`):

```
                         ┌───────────────────────────────────────────────┐
                         │                    PENDING                    │
                         │  (receipt locked before settle [CBS] or       │
                         │   before compute [SBC]; payload_ready flag)   │
                         └───────────────┬───────────────────────────────┘
             facilitator /settle outcome │
      ┌──────────────────────────────────┼───────────────────────────────────┐
      │ confirmed settled                │ reply dropped / transport error   │ upstream compute failed
      │                                  │                                   │ (SBC only, after settle)
      ▼                                  ▼                                   ▼
┌───────────────┐   CBS: worker reconcile   ┌──────────────────────────┐   ┌──────────────────────┐
│     PAID      │◄─── confirms on-chain ────│ UNKNOWN_DO_NOT_REPAY(202)│   │ PAID_UPSTREAM_FAILED │
│ compute_count │   └───────────────────────│ (settlement unresolved)  │   │ 502, paid:true,      │
│      = 1      │                           └──────────────────────────┘   │ do_not_repay:true,   │
└──────┬────────┘                                          │                 │ retryable:true       │
       │  SBC only: settled but not yet executed           │                 └──────────┬───────────┘
       │                                                   │                            │ replay identical
       ▼                                                   │                            ▼ request (no repay)
┌───────────────────────────┐                              │                   single-flight execution
│  PAID_PENDING_EXECUTION   │──────────────────────────────┘                   retry claim
│ 202 execution_pending,    │   stale claim reclaimed by worker
│ compute_count = 0,        │   (list_stale_paid_pending_executions + claim_stale_paid_execution)
│ payload_ready = false     │
└───────────────────────────┘
```

- `FAILED` / `EXPIRED` / `ESCALATED` are terminal negative states inherited from
  the base system (reconciliation gave up or authorization expired).
- `PAID_PENDING_EXECUTION` and `PAID_UPSTREAM_FAILED` receipts never serve a
  payload: `payload_ready = false` responses are `202 execution_pending`
  (`compute_count: 0`) or honest `502` errors respectively.
- Recovery claim (`POST /api/recovery/claim`) serves **only** `PAID` receipts;
  every other state returns an honest locked/`409`/`202` answer.
- The atomic settle binding remains: `(network, tx_hash)` is unique across
  receipts, so one on-chain transaction can never unlock two payments.

### State transitions (SQL)

| Transition | Function |
| :--- | :--- |
| insert pending (mode, units, request-body ciphertext) | `lock_pending_receipt` |
| pending → paid (CBS only) | `mark_paid_atomic` |
| pending → paid_pending_execution (SBC) | `mark_paid_pending_execution` |
| paid_pending_execution → paid (payload stored) | `complete_paid_execution` |
| paid_pending_execution → paid_upstream_failed | `fail_paid_execution` |
| paid_upstream_failed → paid_pending_execution (retry claim) | `claim_paid_execution_retry` |
| stale claim reclaim (worker crash recovery) | `list_stale_paid_pending_executions` + `claim_stale_paid_execution` |
| unknown_do_not_repay → paid / paid_pending_execution | reconciler `mark_paid_atomic` / `mark_paid_pending_execution` |

## 4. Reservation single-flight (anti-griefing)

`db/migrations/0003_preflight_execution_idempotency.sql` adds
`payment_reservations` with three uniqueness axes — `payment_id`,
`auth_entry_fingerprint`, `(payer_address, auth_nonce)` — plus status
(`active|claimed|completed|released|expired`), expiry, declared compute units, and
the v2 request fingerprint. `EncoreDb::reserve_payment`
(`crates/encore-db/src/repo.rs`) runs inside a per-payer transaction advisory
lock (`pg_advisory_xact_lock(hashtextextended(payer,0))`) and enforces:

- concurrent identical requests → exactly one `Reserved`, others
  `AlreadyActive` → `409 reservation_in_flight` (no compute);
- same payment id, different fingerprint → `RequestConflict` → `422
  idempotency_key_reuse` (with mismatch proof);
- same auth fingerprint or `(payer, nonce)` bound elsewhere →
  `DuplicateAuthorization` → `409`;
- per-payer active cap (configurable, default 1) → `PayerReservationLimit` →
  `429` + `Retry-After`;
- reservations are released on definitive pre-compute failure and completed on
  success; expired rows are cleaned up lazily by the next reservation and are
  consistent with the receipt lock (a completed reservation's receipt is the
  recovery source of truth).

## 5. Preflight pipeline (fail-closed, reference order)

In `crates/encore-seller/src/handlers.rs::handle_paid_request_inner`:

1. facilitator `POST /verify` (standard x402) — `402` on rejection;
2. `StellarRpcClient::simulate_transaction_enforced` — RPC `simulateTransaction`
   with `authMode=enforce`, empty-result rejected;
3. expiry margin — `signature_expiration_ledger > latest + config.expiry_safety_ledger_margin`
   (default 10);
4. `verify_usdc_payment_funding` — payer balance ≥ amount and recipient
   trustline limit > 0 via Horizon (defense in depth);
5. `reserve_payment` — atomic single-flight (above);
6. compute budget check — endpoint declared units vs
   `max_compute_units_per_payment` (default 64) → `422 compute_budget_exceeded`
   before compute. POST `/api/jobs` derives units from the bounded body size
   (`job_compute_units`, 1 + ⌈bytes/4096⌉-1 bounded by the endpoint max).

## 6. Dropped-`/settle` recovery proof (existing, preserved)

The 20-trial live Testnet regression (`evidence/regression_20x.json`) proves for
`compute_before_settle` routes: paid request → `/settle` reply dropped →
`202 unknown_do_not_repay` → reconciler matches the on-chain
`FeeBumpTransaction` via the exact `SorobanAuthorizationEntry` XDR SHA-256
fingerprint (no `txHash` hints) → payer claims byte-identical bytes via Ed25519
challenge → `compute_count = 1`, zero second transfer; unpaid twin order stays
locked (`409`). `settle_before_compute` reuses the same reconciliation engine and
adds single-flight execution (`encore-worker` `execute_paid_receipt`), so a
settled payment executes exactly once even across seller or worker restarts.

## 7. Facilitator compatibility (summary)

`SellerState` probes `GET /supported` at startup (2 s timeout). If the response
advertises the native `idempotency-receipt` extension,
`FacilitatorCompatibility { idempotency_mode: native, native_extension: Some(...) }`;
otherwise `encore_local`. Both are surfaced in
`X-Encore-Idempotency-Mode`, the A2A agent card (`facilitatorCompatibility`),
and the MCP `encore_x402_offer` tool. The local profile is always enforced;
`depends_on_native_extension` is always `false`. Full matrix:
[`docs/FACILITATOR_COMPATIBILITY.md`](FACILITATOR_COMPATIBILITY.md).

## 8. Conformance checklist (implementation status)

| # | SPEC requirement | Status |
| :--- | :--- | :--- |
| 1 | 402 challenge extension | implemented (`PaymentRequirementsExtra.extensions`) |
| 2 | `X-Payment-Id` + `Idempotency-Key` alias, mismatch `400` | implemented |
| 3 | v2 fingerprint + legacy GET replay | implemented |
| 4 | body limit `413` before verify; budget `422` | implemented (128 KiB default, `413` before any paid work) |
| 5 | reservation single-flight `409` / payer cap `429` | implemented |
| 6 | strict simulation + balance + expiry, fail closed | implemented |
| 7 | receipt-before-settle/compute; no placeholder payloads | implemented |
| 8 | `202` / `502 paid_upstream_failed` semantics, no-repay recovery | implemented |
| 9 | compatibility mode header + discovery, native detection | implemented |

## 9. Configuration surface (reference defaults)

| Env var | Default | Meaning |
| :--- | :--- | :--- |
| `STELLAR_HORIZON_URL` | `https://horizon-testnet.stellar.org` | balance/trustline defense-in-depth source |
| `MAX_COMPUTE_UNITS_PER_PAYMENT` | `64` | seller-wide per-payment compute cap |
| `PAYMENT_EXPIRY_SAFETY_LEDGER_MARGIN` | `10` | auth-expiry margin vs latest ledger |
| `RESERVATION_TTL_SECONDS` | `60` | reservation expiry |
| `MAX_ACTIVE_RESERVATIONS_PER_PAYER` | `1` | per-payer concurrent compute cap |
| `PAID_POST_BODY_LIMIT_BYTES` | `131072` | POST body limit (accepted range 64–256 KiB) |

## 10. Conformance test vectors

Fingerprint vectors (hex values computed with `compute_request_fingerprint_v2`
and `compute_request_fingerprint`; asserted in
`crates/encore-receipt/src/crypto.rs` unit tests):

1. Same bytes, different `Content-Type` parameter (`application/json` vs
   `application/json; charset=utf-8`) → same v2 fingerprint.
2. Same key set, different JSON key order in the body → **different** v2
   fingerprint (exact-byte rule).
3. Same body, query `?b=2&a=1` vs `?a=1&b=2` → same v2 fingerprint.
4. `GET` with empty body has one v2 fingerprint and one v1 fingerprint; a stored
   v1 GET fingerprint replays; the same stored fingerprint never matches a POST
   v2 candidate.
5. Domain separation: v2 canonical string always starts with
   `encore402.request.v2\n`; v1 canonical strings never do.

Behavioural vectors (SDK-level, `sdk/js/encore402.test.mjs`; server-level
invariants in the live E2E):

6. 402 → pay → 200: `pay()` exactly once, `Idempotency-Key` equals
   `X-Payment-Id`, body bytes identical on both wire attempts.
7. 202 `unknown_do_not_repay` → receipt `paid_pending_execution` → `paid` →
   claim returns byte-identical result, `compute_count: 1`, no second payment.
8. 422 `idempotency_key_reuse` fails fast; mismatch proof carries both
   fingerprints; `pay()` not called twice.
9. 502 `paid_upstream_failed` → identical signed request replayed → 200 with no
   second `pay()` and no second settle.
10. 409 `reservation_in_flight` fails fast without repaying.
