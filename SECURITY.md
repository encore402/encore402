# Security Policy

## Current Security Status & Audit Disclaimer

**Encore402 is the open-source reference implementation of the Stellar x402 Idempotency Profile v1 ([`SPEC.md`](SPEC.md)) for Stellar Testnet.**

- **Testnet only — zero mainnet users:** Encore402 is currently deployed and empirically verified exclusively on **Stellar Testnet (`stellar:testnet`)**. It has **zero mainnet users** and handles **no real funds**.
- **Unaudited:** This codebase has **not undergone an independent third-party security or cryptography audit**.
- **Do not deploy on Mainnet as-is:** Encore402 **must NOT be deployed with Stellar Mainnet USDC or real funds** without first completing an independent external security audit, operational key-management hardening (KMS/HSM-backed envelope encryption and rotation), and deployment-specific threat modeling.

---

## Supported Scope

Security reports are in scope for the components maintained in this repository:

| Component | Scope Details |
| :--- | :--- |
| **Network & Scheme** | Stellar Testnet (`stellar:testnet`, Protocol 30), `x402` v2 `exact` scheme (`0.01 USDC` / `100000` stroops on Testnet USDC SAC `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA`). |
| **Paid Endpoints** | Paid `GET` endpoints (`/api/fee-stats`, `/api/ledger-head`, execution mode `compute_before_settle`), paid `POST /api/jobs` (bounded JSON body, execution mode `settle_before_compute`), and recovery endpoints (`/api/receipts/{payment_id}`, `/api/recovery/challenge`, `/api/recovery/claim`). |
| **Rust Workspace Crates** | `encore-stellar` (including `encore_verify` CLI), `encore-receipt`, `encore-db`, `encore-proxy`, `encore-seller`, `encore-worker`, and `encore-buyer`. |
| **Hosted JS/TS SDK** | Zero-dependency ESM SDK (`sdk/js/encore402.mjs`, `sdk/js/encore402.d.ts`, served at `GET /sdk/encore402.mjs`). |
| **Agent Protocols** | Streamable HTTP MCP endpoint (`POST /mcp`) and Google A2A discovery + JSON-RPC endpoints (`GET /.well-known/agent.json`, `POST /a2a`). |
| **Multi-Tenant Portal & Auth** | SIWS / SEP-43 wallet authentication, Demo User (`guest_testnet`) sandbox, session cookies, and tenant API key lifecycle (`/api/auth/*`, `/api/tenant/*`). |

Out of scope: upstream third-party availability or bugs in public Stellar Testnet RPC (`https://soroban-testnet.stellar.org`), `Rail402 Testnet` facilitator, or third-party browser wallet extensions (Freighter, Albedo, xBull, LOBSTR).

---

## Threat Model & Implemented Controls

Encore402 is designed around **zero-trust on-chain reconciliation** and **strict service isolation** (`encore-buyer` holds the ephemeral Testnet demo signing key; `encore-seller`, `encore-proxy`, and `encore-worker` never see buyer private keys; `encore-worker` has no facilitator access and no `txHash` hints).

### 1. Encrypted Payload Escrow & Bounded Retention
- Paid response bytes are encrypted at rest in PostgreSQL 16 using **AES-256-GCM** (`aes-gcm 0.10`) with per-payload random 96-bit nonces and **`payment_id` bound as Additional Authenticated Data (AAD)**, preventing cross-receipt ciphertext substitution.
- Escrowed ciphertexts have bounded retention controlled by `PAYLOAD_RETENTION_SECONDS` (`payload_retention_seconds`, default **600 seconds / 10 minutes**). Once purged by `encore-worker`, recovery claims return **`HTTP 410 Gone`** along with the verifiable on-chain settlement proof (`settled_tx_hash`, `settled_ledger`) rather than exposing stale payload bytes.

### 2. Twin Unpaid Order Prevention (`HTTP 409 Conflict`)
- Encore402 never credits a receipt on `(payer, recipient, amount)` tuples alone and never trusts client-supplied `txHash` values.
- Before `/settle`, `encore-seller` parses the buyer's Protocol 30 XDR payload and binds the receipt to the exact Soroban `AuthorizationEntry` **64-bit `nonce`**, `signature_expiration_ledger`, and **canonical XDR SHA-256 fingerprint** (`auth_entry_fingerprint`).
- During reconciliation, `encore-worker` polls public Stellar RPC (`getEvents` + `getTransaction`), unwraps `FeeBumpTransaction` envelopes, validates the single `InvokeHostFunction` `transfer` structure, and requires an exact match on contract, payer, recipient, amount, `nonce`, `signature_expiration_ledger`, and `auth_entry_fingerprint`.
- PostgreSQL enforces an atomic 1-to-1 unique constraint on `(network, tx_hash)` (`mark_paid_atomic`). Identical unpaid twin orders with distinct Soroban auth nonces cannot hijack a settled transaction and remain locked (`HTTP 409 Conflict`).

### 3. Single-Use Payer Ownership Challenge
- Claiming a reconciled payload requires signing a **single-use Ed25519 ownership challenge** (`ed25519-dalek 2.2`) canonically bound to `(challenge_nonce, payment_id, payer_address, domain)` plus a short expiration window (`120s` for recovery claims; `180s` for SIWS tenant login).
- Challenges are consumed atomically in PostgreSQL on verification so captured signatures cannot be replayed across requests, payment IDs, or domains.

### 4. Multi-Tenant PostgreSQL 16 Isolation & Credential Hygiene
- Tenant receipts and API keys are strictly partitioned by `tenant_id` in PostgreSQL 16; cross-tenant lookups and revocations are rejected.
- Browser sessions use **HMAC-SHA256 signed session cookies** (`HttpOnly; Path=/; SameSite=Lax; Max-Age=86400`, with `Secure` enabled on HTTPS origins).
- Programmatic credentials (`enc_live_...` accepted via `Authorization: Bearer` or `X-API-Key`) are displayed **once** at mint time and persisted **only as SHA-256 hashes** in PostgreSQL; revoked keys are rejected immediately.
- **Cookie-only least privilege on key management:** `/api/tenant/api-keys` (`GET`, `POST`, `DELETE`) require an authenticated session cookie and reject API-key authentication, preventing a leaked `enc_live_...` token from minting, enumerating, or revoking other keys.
- **Atomic Demo User quota:** Ephemeral `guest_testnet` workspaces are atomically capped at **1 active API key** in PostgreSQL, returning **`HTTP 429 Too Many Requests`** (`demo_api_key_limit_reached`) on attempts to mint a second active key (SIWS wallet-authenticated tenants are capped at 20 active keys, returning `HTTP 409 Conflict`).

### 5. Network, SDK, Header & CI Hardening
- **SSRF & URL validation:** `encore-seller` and `encore-proxy` validate configured upstream URLs (`UPSTREAM_FACILITATOR_URL`, `DEMO_BUYER_URL`, `STELLAR_RPC_URL`) to reject embedded userinfo credentials (e.g., `http://localhost@evil.example`), query/fragment smuggling, and unexpected schemes; outbound HTTP clients disable redirects and enforce bounded reads.
- **Credentialed SDK transport hardening (CWE-201 / CWE-319):** `sdk/js/encore402.mjs` enforces HTTPS on credentialed requests (allowing `http://` only for `localhost`, `127.0.0.1`, or `[::1]`) and sends `redirect: "manual"`, refusing to follow 3xx redirects that could leak `Authorization` / `X-API-Key` headers or payment signatures across origins.
- **Byte-exact digest verification:** Recovery claims return `payload_raw` alongside the server-stored SHA-256 digest, and `encoreFetch` verifies the exact raw response bytes via Web Crypto (`crypto.subtle.digest("SHA-256", ...)`) pinned to the receipt digest rather than re-serialized JSON.
- **Rate limiting with trusted-proxy guard:** Public demo orchestration endpoints (`/api/demo/run`, `/api/demo/recover`) enforce per-IP sliding-window rate limits (`HTTP 429`). Client IP extraction inspects `ConnectInfo<SocketAddr>` and only honors forwarded IP headers when the direct TCP peer is a trusted loopback, private IPv4, or RFC 4193 IPv6 ULA proxy address—preventing header-spoofing rate-limit bypasses.
- **HTTP security headers:** HTML and static responses set `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin`, and `Permissions-Policy: camera=(), microphone=(), geolocation=()`. Auth and tenant API responses set `Cache-Control: no-store`.
- **Automated secret scanning:** CI runs **Gitleaks** with `.gitleaks.toml`, including custom rules guarding against Stellar StrKey `S...` secret seeds and hardcoded `ENCORE_ENCRYPTION_KEY` values. Sensitive headers and secrets are excluded from structured logs.

---

## Pinned Cryptographic Dependencies

The Rust workspace intentionally pins the following core cryptographic crates in `Cargo.toml` / `Cargo.lock`:

| Crate | Pinned Line | Lockfile Version | Purpose |
| :--- | :---: | :---: | :--- |
| `ed25519-dalek` | `2.2` | `2.2.0` | Ed25519 challenge signing & SIWS / recovery verification |
| `rand` | `0.8` | `0.8.8` | CSPRNG nonce, challenge, and key generation |
| `sha2` | `0.10` | `0.10.9` | XDR fingerprinting, payload digests, API key hashing, HMAC |
| `aes-gcm` | `0.10` | `0.10.3` | AES-256-GCM authenticated encryption for escrowed payloads |

These versions are deliberately held on the stable, mutually compatible **RustCrypto / `rand_core 0.6`** line pending full upstream ecosystem alignment across `ed25519-dalek`, `aes-gcm`, `sha2`, and `rand` major releases. Upgrades will be evaluated together once compatible stable releases land across the full dependency graph.

---

## Explicit Non-Goals & Known Limitations

1. **Bounded paid GET + paid POST routes only:** Encore402 guarantees exact-byte idempotent recovery for the side-effect-free paid `GET` routes (`compute_before_settle`) and the bounded deterministic `POST /api/jobs` route (`settle_before_compute`, ≤ 128 KiB JSON, single-flight execution, no placeholder payloads). It must **not** be placed in front of arbitrary non-idempotent `POST`/`PUT`/`DELETE` mutations whose upstream effects are not deterministic under replay.
2. **Residual preflight risk (honest):** Preflight simulation, balance/trustline checks, expiry margin, reservations, and compute caps make griefing fail closed before paid compute in the common case, but payer balance, nonce, or ledger state can still change between simulation and settlement. Reservations and short expiries bound — and do not eliminate — the maximum loss; expensive upstreams should use `settle_before_compute`, price accordingly, or escrow (see [`docs/IDEMPOTENCY_PROFILE.md`](docs/IDEMPOTENCY_PROFILE.md)).
3. **Stellar Testnet only & unaudited:** Not audited for Mainnet USDC, real-value escrow, or regulated production workloads.
4. **Public Soroban RPC availability dependency:** Pure zero-`txHash` reconciliation depends on public Stellar RPC (`getEvents` + `getTransaction`) availability and ledger retention windows. Prolonged RPC outages delay reconciliation until the worker catches up or receipts escalate.
5. **No automatic on-chain refunds:** Encore402 recovers the paid response bytes; it never initiates reverse USDC transfers or facilitator refunds.
6. **Buffered responses only:** Escrowed payloads are buffered and size-bounded; chunked or Server-Sent Events (SSE) streaming endpoints are out of scope.
7. **Shared Testnet demo buyer:** The hosted demo buyer wallet (`encore-buyer`) holds **Testnet funds only** and is rate-limited per IP; its availability depends on Testnet Friendbot / DEX Testnet USDC liquidity.
8. **Single-key envelope model:** Local deployments configure a single 32-byte `ENCORE_ENCRYPTION_KEY` via environment variable; key rotation and KMS/HSM envelope encryption are post-hackathon requirements prior to any Mainnet deployment.

---

## Reporting a Vulnerability

If you discover a security vulnerability in Encore402, please report it privately so we can investigate and remediate before public disclosure:

1. **GitHub Private Vulnerability Reporting (Preferred):** Open a private advisory via **Security → Advisories → Report a vulnerability** on this repository.
2. **Email:** Send details to **`security@sieralabs.com`**.

**Response target:** We aim to acknowledge receipt within **72 hours** and provide a remediation assessment as soon as reproducible details are confirmed.

### What to Include (and Never Include)
- **Include:** Affected component/endpoint, reproduction steps or minimal PoC, expected vs. observed behavior, and potential impact.
- **NEVER include live secrets in issues, PRs, or emails:** Never paste real Stellar `S...` secret seeds, `ENCORE_ENCRYPTION_KEY` values, database passwords, session cookies, or active `enc_live_...` API keys into public GitHub issues or reports.
