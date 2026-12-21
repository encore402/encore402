# Facilitator Compatibility Matrix

Encore402 implements the Stellar x402 Idempotency Profile v1
([`SPEC.md`](../SPEC.md)) on top of the **standard x402 v2 facilitator surface
only**: `GET /supported`, `POST /verify`, `POST /settle`. It never polls private
facilitator status endpoints and never requires a facilitator-side extension.

## 1. Required facilitator surface

| x402 v2 endpoint | Usage in Encore402 | Failure handling |
| :--- | :--- | :--- |
| `GET /supported` | Startup capability probe (2 s timeout). Detects optional native `idempotency-receipt` extension; advertises mode. | Timeout/error/unknown kinds → falls back to `encore_local` mode; service starts normally. |
| `POST /verify` | Preflight admission for every paid request (before simulation, balance check, reservation, compute). | `4xx` → `402`-class rejection with zero compute. `5xx`/transport → `503 facilitator_verify_unavailable`, zero compute. |
| `POST /settle` | Settlement, in the order defined by the endpoint's `executionMode` (after compute for cheap GETs; before compute for expensive POSTs). | Transport drop/timeout → receipt marked `unknown_do_not_repay` (`202`); reconciler confirms on-chain and completes recovery/execution. Never re-settled automatically. |

## 2. Compatibility matrix

| Facilitator behaviour | Supported | How Encore402 behaves |
| :--- | :---: | :--- |
| Standard x402 v2 `exact` Stellar: `/supported`, `/verify`, `/settle` (e.g. Rail402 Testnet) | Yes | Full profile: compute-before-settle GET + settle-before-compute POST, keyless on-chain recovery, single-flight execution. Mode header: `encore_local`. |
| `/supported` advertises an `extensions` entry matching `idempotency-receipt` (native receipt absorption) | Yes | Mode header: `native`; discovery reports `nativeExtensionAdvertised: true`. Encore402 **still enforces** the local reservation/receipt state machine — `dependsOnNativeExtension: false`. |
| Future facilitator or spec absorbs receipts natively | Yes | Encore402 becomes the conformance + recovery layer: the same wire semantics, receipts, and proofs apply without protocol breakage. |
| `/supported` unavailable, slow, or custom payload | Yes | 2 s probe timeout → `encore_local` fallback; no startup failure, no dependency. |
| Facilitator `/verify` or `/settle` returns `4xx` | Yes | Fail closed: `402`-class error before compute; receipt never locked without verify; unknown settle → `unknown_do_not_repay`. |
| Facilitator unreachable at settle time | Yes | Receipt locked first; `202 unknown_do_not_repay`; reconciler verifies on-chain state from public Stellar RPC. |
| Private facilitator status/transaction APIs | **Not required** | Never called. Recovery uses public Stellar RPC (`getEvents` + `getTransaction`) and the Soroban authorization fingerprint. |
| Non-Stellar chains, non-`exact` schemes | No | Out of scope for profile v1. |

## 3. Detection & negotiation algorithm

1. On startup, `GET {FACILITATOR_URL}/supported` with a 2 s timeout
   (`crates/encore-seller/src/lib.rs::from_config`).
2. Parse `SupportedResponse`. If the response's `extensions` array contains any
   entry matching `idempotency-receipt` (exact, dotted-suffix, or containing),
   build `FacilitatorCompatibility` with
   `idempotency_mode = native`, `native_extension = Some(<matched string>)`.
3. Otherwise (or on any error) build `FacilitatorCompatibility::encore_local()`
   with `native_extension = None`.
4. In both cases: `depends_on_native_extension = false`,
   `standard_endpoints = ["GET /supported", "POST /verify", "POST /settle"]`,
   `local_profile = "stellar-x402-idempotency-v1"`.

## 4. Where the mode is exposed

| Surface | Field / header | Values |
| :--- | :--- | :--- |
| Paid route response headers | `X-Encore-Idempotency-Mode` | `native` \| `encore_local` |
| Paid route response headers | `X-Encore-Execution-Mode` | `compute_before_settle` \| `settle_before_compute` |
| Paid route response headers | `X-Encore-Profile` | `stellar-x402-idempotency-v1` |
| A2A agent card (`GET /.well-known/agent.json`, `a2a`) | `facilitatorCompatibility` | `{ idempotencyMode, nativeExtension, nativeExtensionAdvertised, dependsOnNativeExtension, standardEndpoints, localProfile }` |
| A2A authenticated extended card | same as above | same |
| MCP `encore_x402_offer` | per-endpoint `executionMode`, `idempotencyProfile`, `idempotencyHeader`, `idempotencyKeyAlias`, `bodyLimitBytes`, `accepts[].extra.extensions.idempotency` | profile values |
| 402 challenge | `accepts[].extra.extensions.idempotency` | profile object |

## 5. Tests

- `crates/encore-stellar/src/types.rs` unit tests: `/supported` payload with and
  without `idempotency-receipt` yields `native` vs `encore_local`, with
  `depends_on_native_extension == false`.
- `crates/encore-seller/src/agent_protocols.rs` unit tests: agent card exposes
  `facilitatorCompatibility` and per-endpoint execution modes.
- `sdk/js/encore402.test.mjs`: client-side handling of profile errors and headers.
