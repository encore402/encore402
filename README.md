# Encore402

[![Network: Stellar Testnet](https://img.shields.io/badge/Stellar-Testnet%20Protocol%2030-000000?logo=stellar)](https://stellar.expert/explorer/testnet)
[![Rust 2024](https://img.shields.io/badge/Rust-Edition%202024-DEA584?logo=rust)](Cargo.toml)
[![x402 Exact](https://img.shields.io/badge/x402-exact%20USDC%20SAC-2563EB)](https://developers.stellar.org/docs/build/agentic-payments/x402/quickstart-guide)
[![License: MIT](https://img.shields.io/badge/License-MIT-22C55E)](LICENSE)

### Paid. Response lost. Recover the exact bytes — never pay twice.

**Recovery-first middleware for Stellar x402 v2 Exact paid APIs.**

Encore402 is a deterministic recovery layer for **Stellar x402** paid HTTP APIs. When a paid request settles on Stellar Testnet via a facilitator (`Rail402 Testnet`), but the `/settle` response or HTTP reply drops in flight, Encore402 reconciles the settlement directly from **public Stellar RPC** (`getEvents` + `getTransaction`) using the cryptographic **Soroban authorization entry fingerprint** — with zero `txHash` hints and zero private facilitator status APIs — then lets the original payer prove Ed25519 key ownership and claim the exact AES-256-GCM escrowed response bytes without paying a second time.

---

## Live Demo & Quick Start

- **Live HTTPS Demo:** [https://encore402.sieralabs.com](https://encore402.sieralabs.com) *(Stellar Testnet · live 1-click Order A dropped-reply recovery vs Negative Control Order B)*
- **Local One-Command Start (Fresh Clone):**

```bash
git clone https://github.com/encore402/encore402.git
cd encore402
./scripts/up.sh
```

`./scripts/up.sh` copies `.env.example` to `.env`, generates a fresh 64-hex-char AES-256-GCM key locally (never printed), builds all five Rust binaries inside Docker, and starts `postgres`, `proxy`, `seller`, `worker`, and the isolated `buyer` service. Once healthy, open:

- **Interactive Demo UI:** `http://localhost:4020`

You can also run `docker compose up --build` directly after setting `ENCORE_ENCRYPTION_KEY` in `.env`.

---

## Verified On-Chain Evidence (Stellar Testnet Protocol 30)

Committed machine-readable proof lives in [evidence/manifest.json](evidence/manifest.json) and can be independently verified against live public Stellar Testnet RPC at any time using `encore_verify`.

| Evidence Item | Status | On-Chain Tx / Result | Ledger | Details |
| :--- | :--- | :--- | :---: | :--- |
| **Order A — Paid, `/settle` reply dropped** | `MATCHED` & Verified | [`4c585674613b...9a00366f`](https://stellar.expert/explorer/testnet/tx/4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f) | `6303643` | `FeeBumpTransaction`, `0.01 USDC` (`100000` stroops) on USDC SAC `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA` via `Rail402 Testnet`. Exact `SorobanAuthorizationEntry` XDR SHA-256 match (`41942ea1...2ee97ac8`, nonce `7670650822481345963`). Recovered in `10,934 ms` with **zero `txHash` hints**. |
| **Order B — Unpaid Negative Control** | `NOT_FOUND` (Zero False Unlock) | Rejected Order A tx (`4c585674...`) | `6303641–6303644` | Identical contract, payer (`GCRWBOHY...PNWER`), recipient (`GBOB7J5R...YJUNK`), and amount (`100000` stroops), but distinct Soroban auth nonce (`4884164706681414206`). Correctly rejected with `Soroban auth nonce mismatch`. |
| **20x Live Dropped-Reply Regression + Mid-Flight Restart** | **20/20 PASS** (`100%`) | Trial #1: [`fa0bac92834c...5a43dd7`](https://stellar.expert/explorer/testnet/tx/fa0bac92834c94461d24e4d450ac252658a0ad07d7a1bd6faf20167df5a43dd7)<br>Trial #10 (Restart): [`7184c9ec38be...1d5208`](https://stellar.expert/explorer/testnet/tx/7184c9ec38beec8673e18dc10eb4c4472df69c8f29b333de8349f2fcf91d5208) | `6304929–6304970` | Full machine-readable log in [evidence/regression_20x.json](evidence/regression_20x.json): Normal `/api/fee-stats` & `/api/ledger-head` both `200 OK`; **20/20** dropped-reply recoveries (`median 3,666 ms`, `p95 13,039 ms`, `max 13,041 ms`, all `< 30s`); `compute_count=1` & `recovery_count=2` with zero second transfer; **5/5** Negative Control B locked (`409 Conflict`); Trial #10 survived live `encore-seller` + `encore-worker` restart right after `202 Accepted` (`3,319 ms`). |

### Independently Verify the Evidence Yourself

Anyone can verify [evidence/manifest.json](evidence/manifest.json) against live public Stellar Testnet RPC (`https://soroban-testnet.stellar.org`):

```bash
# With local Rust toolchain
cargo run --release --bin encore_verify -- --manifest evidence/manifest.json

# Or inside the built Docker image (no local Rust needed)
docker compose run --rm --entrypoint encore_verify seller --manifest /home/encore/evidence/manifest.json
```

### How to Distinguish a New Live Test from Historical Proof

The Demo UI intentionally separates historical committed evidence from live runs so judges can verify real-time execution at a glance:

1. **Dedicated panels:** Historical committed evidence is shown inside the **Historical Verified Proof** card (sourced from `GET /api/evidence/manifest`, fixed at ledger `6303643` and tx `4c585674...9a00366f`). Triggering a live test updates the separate **Live Run** panel.
2. **Fresh identifiers:** Every live run mints a brand-new `demo-a-<uuid>` payment ID and a new random 64-bit Soroban authorization `nonce`.
3. **Fresh ledger & timestamps:** Live runs settle at a current Stellar Testnet ledger sequence strictly greater than historical ledger `6303643` and display live UTC timestamps alongside a clickable Stellar Expert link for the newly settled transaction.

---

## Why Stellar Cannot Be Replaced by a Plain Payments Table

A naive recovery system tries to match lost payments by saving `(txHash)` or scanning `(payer, recipient, amount)`. Both approaches fail on Stellar x402 `exact`:

1. **Client-computed `txHash` is unreliable under x402 facilitators:** In Stellar x402 `exact`, the buyer signs a Soroban authorization entry and sends a signed payment payload to the seller, who forwards it to a facilitator (such as `Rail402 Testnet`). The facilitator sponsors fees, may reconstruct the outer envelope, and submits a **`FeeBumpTransaction`** wrapping the inner `InvokeHostFunction` (`transfer`). Consequently, the final on-chain transaction hash cannot be trusted from the client — and when the `/settle` response drops in flight, the seller never receives the facilitator's `txHash` at all.
2. **A plain `(payer, recipient, amount)` table suffers from cross-order collision:** If the same AI agent or buyer sends two `0.01 USDC` requests (Order A and Order B) to the same seller, and only Order A settles while Order B's signature is never submitted, a plain payments table cannot distinguish which order the on-chain transfer belongs to — risking a **false unlock** of unpaid Order B.
3. **Stellar's `SorobanAuthorizationEntry` solves this cryptographically:** Before forwarding `/settle`, `encore-seller` parses the buyer's XDR payload (`stellar-xdr 30.0.0`), computes the SHA-256 fingerprint of the canonical `SorobanAuthorizationEntry` XDR bytes, and persists `(asset_contract, payer, recipient, amount_stroops, auth_nonce, signature_expiration_ledger, auth_entry_fingerprint, start_ledger)` alongside the AES-256-GCM encrypted response payload.
4. **Pure public-RPC reconciliation:** `encore-worker` polls public Stellar RPC `getEvents` for the USDC SAC contract starting at `start_ledger`, fetches candidate transactions with `getTransaction`, unwraps `FeeBumpTransaction` envelopes, validates the single `InvokeHostFunction` `transfer` structure, and requires an **exact match** on contract, payer, recipient, amount, `nonce`, `signature_expiration_ledger`, and `auth_entry_fingerprint`. No private facilitator status endpoint is needed, and Order B (same payer/recipient/amount, different nonce) is mathematically guaranteed never to unlock on Order A's transaction.

---

## Architecture

```mermaid
flowchart LR
    UI["Demo UI (apps/demo)"] -->|"HTTP GET/POST"| Seller["encore-seller (:4020)"]
    UI -->|"Trigger live demo"| Seller
    Seller <-->|"Optional demo orchestration"| Buyer["encore-buyer (:4022, isolated Testnet signer)"]
    Buyer -->|"Signed x402 PAYMENT-SIGNATURE & Ed25519 claim"| Seller
    Seller <-->|"Encrypted receipts + atomic tx claim"| PG[("PostgreSQL 16")]
    Seller -->|"/verify & /settle"| Proxy["encore-proxy (:4021, fault-injection proxy)"]
    Proxy -->|"Forward (or drop /settle reply)"| Rail["Rail402 Testnet Facilitator"]
    Rail -->|"FeeBumpTransaction (USDC SAC transfer)"| Stellar["Stellar Testnet (Protocol 30)"]
    Worker["encore-worker (pure RPC-only, NO txHash hints)"] <-->|"Pending receipts -> PAID / ESCALATED"| PG
    Worker -->|"Public RPC getEvents + getTransaction ONLY"| Stellar
```

**Strict isolation boundaries:**
- **`encore-buyer`** is the only service holding the ephemeral demo buyer private key; `encore-seller`, `encore-proxy`, and `encore-worker` never see buyer private keys.
- **`encore-worker`** connects only to PostgreSQL and public Stellar RPC (`getEvents` + `getTransaction`). It has zero access to the facilitator, zero `txHash` hints, and zero private keys.
- **`encore-proxy`** forwards `/supported`, `/verify`, and `/settle` to `Rail402 Testnet` with redirects disabled and bounded reads. When fault injection is enabled (`ENCORE_DROP_SETTLE_REPLY=true` or per-request `x-encore-drop-settle-reply: true` when `ENCORE_ALLOW_DEMO_FAULT_HEADER=true`), it transmits `/settle` upstream so real settlement occurs on Stellar, then discards the reply & `txHash` and returns `504 Gateway Timeout`.

---

## Crate Map & API Reference

### Workspace Crates (7 Crates)

| Crate | Role |
| :--- | :--- |
| `encore-stellar` | Stellar Protocol 30 XDR parsing (`FeeBumpTransaction` unwrapping, `SorobanAuthorizationEntry` fingerprinting), `Rail402` client, public Stellar RPC client (`getEvents`, `getTransaction`, `getLatestLedger`), `reconcile_without_hash`, and `encore_verify` CLI. |
| `encore-receipt` | Receipt state machine (`PENDING_RECONCILE`, `PAID`, `RECOVERED`, `EXPIRED`, `ESCALATED`), AES-256-GCM payload encryption/decryption, and single-use Ed25519 recovery challenge signing/verification. |
| `encore-db` | `sqlx` PostgreSQL 16 repository, migrations (`db/migrations`), atomic tx-hash uniqueness claims (`mark_paid_atomic`), single-use challenge consumption, and payload retention purging. |
| `encore-proxy` | Transparent x402 facilitator proxy (`:4021`) with controlled `/settle` reply-drop fault injection and SSRF/redirect hardening. |
| `encore-seller` | x402 protected API server (`:4020`), encrypted response escrow, recovery challenge/claim endpoints, embedded Demo UI (`apps/demo`), and committed evidence manifest endpoint. |
| `encore-worker` | Pure public-RPC reconciliation daemon polling pending receipts against Stellar RPC `getEvents` + `getTransaction`, plus expired payload cleanup. |
| `encore-buyer` | Isolated Testnet buyer service (`:4022`) that auto-generates and auto-funds an ephemeral Stellar Testnet keypair (Friendbot + DEX USDC swap), signs x402 `PAYMENT-SIGNATURE` payloads, and signs Ed25519 recovery claims. |

### Seller HTTP Endpoints (`:4020`)

| Method & Path | Description |
| :--- | :--- |
| `GET /` | Embedded interactive Demo UI (Live Run panel + Historical Verified Proof card). |
| `GET /healthz` | Service health check. |
| `GET /api/fee-stats` | x402-gated Stellar Testnet fee statistics (`0.01 USDC`). Returns `402 Payment Required` without valid `PAYMENT-SIGNATURE`; escrows encrypted bytes & returns `503`/`202` recovery receipt on dropped `/settle`. |
| `GET /api/ledger-head` | x402-gated latest Stellar Testnet ledger snapshot (`0.01 USDC`). |
| `GET /api/receipts/{payment_id}` | Read current receipt status, reconciliation metadata, matched `tx_hash`, and settled ledger. |
| `POST /api/recovery/challenge` | Mint a short-lived, single-use Ed25519 ownership challenge bound to `payment_id`, domain, and payer address. |
| `POST /api/recovery/claim` | Verify the payer's Ed25519 signature over the challenge and return the exact original paid response bytes (or `410 Gone` with settlement proof after payload retention expiry). |
| `GET /api/evidence/manifest` | Serve the committed `evidence/manifest.json` proof bundle. |

---

## Security Invariants & Honest Limitations (Non-Goals)

### Security Invariants
- **Read-only `GET` endpoints only:** Encore402 guarantees exact-byte idempotent recovery only for side-effect-free `GET` API endpoints.
- **Zero-trust reconciliation:** `encore-worker` never trusts client-supplied `txHash` values and never polls private facilitator status endpoints; every unlock requires a verified on-chain `FeeBumpTransaction` / `InvokeHostFunction` `transfer` matching the exact `SorobanAuthorizationEntry` XDR SHA-256 fingerprint and nonce.
- **Atomic 1-to-1 settlement binding:** PostgreSQL enforces a unique constraint on `(network, tx_hash)` so a single on-chain transaction can never unlock two receipts.
- **Payer-authenticated claim:** Claiming escrowed bytes requires signing a single-use, domain-bound challenge with the payer's Stellar Ed25519 key (`ed25519-dalek 2.2`).
- **Bounded encrypted payload retention:** Escrowed response bodies are encrypted at rest with AES-256-GCM and purged after `PAYLOAD_RETENTION_SECONDS` (default **10 minutes / `600s`**). Claims after purge return **`410 Gone`** along with the verifiable on-chain settlement proof (`tx_hash`, ledger).
- **Secret hygiene:** `PAYMENT-SIGNATURE`, `ENCORE_ENCRYPTION_KEY`, and `DEMO_BUYER_SECRET` are never written to logs, and `.gitleaks.toml` guards CI against accidental secret commits.

### Honest Limitations (Non-Goals)
- **Testnet only (no Mainnet):** Built and verified exclusively for **Stellar Testnet**.
- **No automatic refunds:** Encore402 recovers the paid response bytes; it does not initiate on-chain refunds.
- **No cross-chain support:** Purpose-built for Stellar Soroban SAC transfers and x402 `exact`.
- **No streaming responses:** Escrowed payloads are buffered and bounded; chunked/SSE streaming APIs are out of scope.
- **No private facilitator status polling:** Recovery relies strictly on public Stellar RPC.
- **Testnet funding fallback:** `encore-buyer` automatically provisions an ephemeral Testnet wallet via Friendbot + a Testnet DEX XLM→USDC swap on startup when `DEMO_BUYER_SECRET` is blank. If Testnet Friendbot or DEX liquidity is temporarily rate-limited, supply a pre-funded Testnet secret via `DEMO_BUYER_SECRET` or follow the manual Testnet USDC faucet steps in the [Stellar x402 Quickstart Guide](https://developers.stellar.org/docs/build/agentic-payments/x402/quickstart-guide).

---

## SDK & Protocol Provenance

| Component | Version / Reference |
| :--- | :--- |
| **Network & Protocol** | Stellar Testnet — **Protocol 30** |
| **XDR & StrKey** | `stellar-xdr 30.0.0`, `stellar-strkey 1.0.1` |
| **Cryptography** | `ed25519-dalek 2.2`, `aes-gcm 0.10`, `sha2 0.10` |
| **Web & Persistence** | `axum 0.8`, `sqlx 0.8`, PostgreSQL 16 |
| **x402 Facilitator** | `Rail402 Testnet` (`https://testnet.rail402.dev`) |
| **Settlement Asset** | Testnet USDC SAC — `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA` |
| **License** | [MIT License](LICENSE) |
