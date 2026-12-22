[![Watch the Encore402 demo](docs/encore402-demo-poster.jpg)](https://raw.githubusercontent.com/encore402/encore402/main/docs/encore402-demo.mp4)

<p align="center"><a href="https://youtu.be/TPvZkIMwffQ"><strong>Watch the demo on YouTube (2:31)</strong></a></p>

<h1 align="center">Encore402</h1>

<p align="center">
  <strong>Paid. Response lost. Recover the exact bytes — never pay twice.</strong><br />
  <em>Reference implementation of the Stellar x402 Idempotency Profile v1 (<a href="SPEC.md"><code>SPEC.md</code></a>) — deterministic, zero-<code>txHash</code> recovery for Stellar x402 v2 Exact paid GET and POST APIs, ready for facilitator/spec adoption.</em>
</p>

<p align="center">
  <a href="https://stellar.expert/explorer/testnet"><img src="https://img.shields.io/badge/Stellar-Testnet%20Protocol%2030-000000?logo=stellar" alt="Stellar Testnet Protocol 30" /></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?logo=rust" alt="Rust Edition 2024" /></a>
  <a href="https://developers.stellar.org/docs/build/agentic-payments/x402/quickstart-guide"><img src="https://img.shields.io/badge/x402-exact%20USDC%20SAC-2563EB" alt="x402 exact USDC SAC" /></a>
  <a href="evidence/regression_20x.json"><img src="https://img.shields.io/badge/Live%20Testnet%20Regression-20%2F20%20PASS%20(3.51s%20median)-10B981" alt="20/20 Live Testnet Pass" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-22C55E" alt="License: MIT" /></a>
</p>

<p align="center">
  <a href="#why-encore402"><strong>Why Encore402</strong></a> ·
  <a href="https://encore402.sieralabs.com"><strong>Live Demo (/)</strong></a> ·
  <a href="https://encore402.sieralabs.com/dashboard?view=inspector"><strong>Full XDR Inspector</strong></a> ·
  <a href="https://encore402.sieralabs.com/docs"><strong>Developer Docs</strong></a> ·
  <a href="https://encore402.sieralabs.com/pitch"><strong>Pitch Deck</strong></a> ·
  <a href="#repository-structure"><strong>Folder Structure</strong></a> ·
  <a href="SECURITY.md"><strong>SECURITY.md</strong></a>
</p>

---

**Encore402** solves the silent money-loss bug in agentic HTTP payments (**Stellar x402 `exact`**). When an AI agent or HTTP client pays `0.01 USDC` on Stellar Testnet via a facilitator (`Rail402 Testnet`), and the `/settle` reply or HTTP response drops in flight, naive clients retry and **double-pay** (`$0.02` for one call).

Encore402 runs **two execution modes**: cheap GET routes compute and escrow the **AES-256-GCM encrypted** response *before* settlement (`ComputeBeforeSettle`), while the paid `POST /api/jobs` route settles first, records the `PAID_PENDING_EXECUTION` receipt, then runs the job **single-flight** and serves the verified encrypted payload (`SettleBeforeCompute`). Both reconcile the on-chain `FeeBumpTransaction` directly from **public Stellar RPC** (`getEvents` + `getTransaction`) using the cryptographic **`SorobanAuthorizationEntry` XDR SHA-256 fingerprint** — with **zero `txHash` hints** and **zero private facilitator APIs** — and let the original payer prove Ed25519 key ownership to claim the byte-identical response without paying a second time. A reused idempotency key with a different body is rejected with `422 idempotency_key_reuse` before any recompute.

### Current Scope & Honest Status

- **Empirically Verified on Stellar Testnet:** `20/20` live dropped-`/settle` recoveries (`median 3.51s`, all `< 30s`), `5/5` twin unpaid Order B `HTTP 409` locks — all committed under `evidence/` and independently verifiable against live public Stellar Testnet RPC via `cargo run --bin encore_verify -- --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json`.
- **Paid `POST /api/jobs` Evidence on Stellar Testnet:** `5/5` live cases committed in [`evidence/post_jobs.json`](evidence/post_jobs.json) — dropped-`/settle` POST recovery `202 unknown_do_not_repay -> PAID_PENDING_EXECUTION -> PAID` on a single fee-bump x402 exact transfer (`compute_count: 1`, payer recovery claim digest verified), `422 idempotency_key_reuse` body-mismatch rejection with zero recompute (settled tx, ledger and payload sha256 unchanged), deterministic byte-identical paid replay, Order B `HTTP 409` lock, and concurrent duplicate single settlement. Independently verifiable against live public Stellar Testnet RPC via `cargo run --bin encore_verify -- --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json`.
- **Not Claimed Yet:** Stellar Testnet only · **zero mainnet users** · **unaudited prototype** — do not deploy with Mainnet USDC or real funds without an external security audit. See [`SECURITY.md`](SECURITY.md) for the full threat model, implemented controls, pinned cryptographic dependencies, and vulnerability reporting process.

### Stellar x402 Idempotency Profile v1 — Reference Implementation

Encore402 implements the **Stellar x402 Idempotency Profile v1** (`stellar-x402-idempotency-v1`): the wire specification is [`SPEC.md`](SPEC.md), the reference-implementation mapping and conformance vectors are in [`docs/IDEMPOTENCY_PROFILE.md`](docs/IDEMPOTENCY_PROFILE.md), and the facilitator interoperability matrix is in [`docs/FACILITATOR_COMPATIBILITY.md`](docs/FACILITATOR_COMPATIBILITY.md).

- **Two execution modes per route, advertised in the 402 challenge (`extra.extensions.idempotency`), the A2A agent card, the MCP `encore_x402_offer` tool, and `X-Encore-Execution-Mode`:**
  - **`ComputeBeforeSettle`** for cheap routes (existing paid GETs `/api/fee-stats`, `/api/ledger-head`): facilitator `/verify` + strict RPC `simulateTransaction(authMode=enforce)` + balance/expiry checks + atomic per-payer reservation (Postgres, one active compute per payer by default) → compute → encrypt → lock receipt → `/settle`. Existing dropped-reply recovery is unchanged.
  - **`SettleBeforeCompute`** for expensive routes (paid `POST /api/jobs`): verify + simulate + reserve → encrypt & store request body → lock receipt → `/settle` first → `PAID_PENDING_EXECUTION` → single-flight execution → `PAID` (or `PAID_UPSTREAM_FAILED` with `502 paid_upstream_failed`, `paid: true`, `do_not_repay: true`, `retryable: true`). Placeholder payloads are never served; execution retries never require repayment and never double-settle.
- **Idempotency headers & fingerprint v2:** `X-Payment-Id` and standard `Idempotency-Key` (alias; mismatch → `400`). Request fingerprint v2 is domain-separated `SHA-256(method, normalized path, sorted query, normalized content-type, SHA-256(exact body bytes))`; legacy v1 GET fingerprints remain replayable. Same key + byte-identical body replays the stored response (`compute_count: 1`); same key + different body/content-type/query returns `422 idempotency_key_reuse` with mismatch proof; concurrent in-flight duplicate returns `409`; over-limit body returns `413` before verify/compute.
- **Preflight anti-griefing (fail-closed, zero compute on rejection):** facilitator `/verify`, strict simulation on the exact payment envelope, configurable authorization-expiry ledger margin (default 4), explicit payer USDC balance + recipient trustline check (defense in depth), atomic PostgreSQL reservation unique on `payment_id` / auth fingerprint / `(payer, nonce)` with per-payer active cap, and declared per-endpoint compute budget (`compute_units`, seller-wide `max_compute_units_per_payment` default 64).
- **Residual risk (honest):** payer balance, nonce, or ledger state can still change between simulation and settlement; reservations + short expiry + expiry margin + per-payer and per-payment cost caps bound the loss but do **not** eliminate it. Expensive upstreams should use `SettleBeforeCompute`, price accordingly, or escrow.
- **Facilitator compatibility:** standard x402 v2 `/supported` + `/verify` + `/settle` only. Native `idempotency-receipt` advertisement in `/supported` switches the reported mode to `native` (`X-Encore-Idempotency-Mode`) without ever becoming a dependency (`dependsOnNativeExtension: false`, local enforcement always on); if a future facilitator/spec absorbs receipts natively, Encore402 becomes the conformance/recovery layer. See the matrix in [`docs/FACILITATOR_COMPATIBILITY.md`](docs/FACILITATOR_COMPATIBILITY.md).

---

## Why Encore402

- **The Agent & Seller Problem (By the Data):** In documented live x402 telemetry (`x402#4367`), **1,080 of 25,011 paid calls (`4.3%`)** resulted in paid-but-undelivered responses when HTTP replies dropped between seller and facilitator, and **5 of 10** tested x402 sellers double-charged AI agents that retried after uncertain timeouts. Because Stellar USDC settlement is irreversible once included in a ledger, blind retries turn a `$0.01` API call into `$0.02` (`2×` buyer spend) and waste duplicate upstream/LLM compute on the seller.
- **Why a Plain Payments Table Fails on Stellar:** When `/settle` drops in flight, neither seller nor buyer receives a `txHash`. A naive SQL ledger or amount-only RPC scan matching `(payer, recipient, amount)` falsely unlocks unpaid twin orders (`$0.01` from the same agent to the same seller). On the paid `POST /api/jobs` route Encore402 settles once, records `PAID_PENDING_EXECUTION`, executes the job single-flight (`compute_count: 1`), rejects a reused key with a different body via `422 idempotency_key_reuse` before any recompute — one settlement, one compute — unwraps `FeeBumpTransaction` envelopes directly from public Stellar Soroban RPC (`getEvents` + `getTransaction`), and requires an exact match on the 64-bit `SorobanAuthorizationEntry` `nonce` and canonical XDR SHA-256 fingerprint — with zero private facilitator APIs.
- **Empirically Proven on Live Stellar Testnet:** Across committed Testnet evidence ([`evidence/manifest.json`](evidence/manifest.json) and [`evidence/regression_20x.json`](evidence/regression_20x.json)), Encore402 recovered **`20/20` (`100%`)** consecutive dropped `/settle` replies (`3.51s` median, `10.03s` max — all under the `30s` SLA), strictly locked **`5/5`** identical unpaid twin orders at `HTTP 409 Conflict` (`Soroban auth nonce mismatch`). Anyone can independently re-verify the proof against live public Soroban RPC via `cargo run --bin encore_verify -- --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json`.
- **Native x402 Economics & Honest Boundaries:** Self-hosting the MIT Rust middleware stays **`$0`** forever, while hosted recovery pins a post-audit launch fee of **`$0.001 USDC` per successful recovery** settled natively via x402 (**no recovery, no fee** — `$4.30` total across `4,300` dropped calls out of `100,000` calls at `4.3%`, preventing `$43.00` in double-charge risk). Today, Encore402 is an **unaudited Stellar Testnet reference implementation** with zero mainnet users or revenue.

---

## 60-Second Judge Walkthrough (Live on Stellar Testnet)

Every claim in this repository is live at **[https://encore402.sieralabs.com](https://encore402.sieralabs.com)** across four purpose-built pages:

| Time | Live Page | What to Click & Verify |
| :---: | :--- | :--- |
| **0–15s** | **[`/` — Overview & Magic Stage](https://encore402.sieralabs.com/)** | View the 3D Stellar Orbital Vault and **Before/After** contrast strip (`$0.02` double-charge vs `$0.01` total at `3.5s` median). Click **Drop `/settle` & Recover** to fire a real `0.01 USDC` Testnet transfer whose `/settle` reply is dropped in flight (`HTTP 202`, `0 txHash`), watch pure public-RPC recovery unlock the exact Soroban Fee Market JSON, click **Re-Claim (0 New Tx)**, and inspect the clickable **Stellar Expert** / **Stellar Lab** links. Scroll down to explore the interactive **3D 20-Trial Telemetry Deck** (`30s` SLA ceiling, hover/drag orbit). |
| **15–35s** | **[`/dashboard` — Multi-Tenant Operator Console](https://encore402.sieralabs.com/dashboard)** | Click **Connect Stellar Wallet** to sign in via **SIWS / SEP-43** (**Freighter v6 SDK**, **Albedo**, **xBull**, or **LOBSTR**) — or choose **Continue as Demo User** (1-click isolated PostgreSQL 16 tenant workspace, rate-limited to 1 active API key). Run the **Side-by-Side Order A / Order B Live Simulator** to watch paid Order A unlock with matching WebCrypto SHA-256 while identical unpaid twin Order B stays strictly locked (`HTTP 409 Conflict`). Inspect **My Receipts**, mint/revoke `enc_live_...` **API Keys**, trace raw frames in **Live Wire Trace**, and audit **20× Evidence & CLI**. |
| **35–50s** | **[`/docs` — Developer Documentation](https://encore402.sieralabs.com/docs)** | Review the one-command `./scripts/up.sh` quickstart, 5-step cryptographic recovery invariant, Axum middleware integration snippet, full HTTP API reference, and `encore_verify` standalone RPC auditor CLI. |
| **50–60s** | **[`/pitch` — Interactive Judge Pitch Deck](https://encore402.sieralabs.com/pitch)** | Step through the 8-slide narrative deck covering the x402 non-delivery problem, target builders, 7-crate Rust architecture, why a plain SQL table fails on Stellar Soroban, 20/20 live Testnet results, and the pay-per-recovery over x402 business model (free MIT core, optional cloud layer second). |

### Visual Product Tour

<table>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/hero-contrast.jpg" alt="Encore402 Hero — 3D Stellar Orbital Vault and Before/After Value Contrast" />
      <br />
      <sub><strong>1. Overview Hero (<code>/</code>):</strong> 3D Orbital Vault &amp; instant Before/After cost contrast (<code>$0.02</code> blind retry vs <code>$0.01</code> public-RPC recovery).</sub>
    </td>
    <td width="50%">
      <img src="docs/screenshots/magic-stage-recovered.png" alt="Encore402 Magic Stage — Live Stellar Testnet Dropped Reply Recovered" />
      <br />
      <sub><strong>2. 1-Click Magic Stage (<code>/</code>):</strong> Real Stellar Testnet <code>0.01 USDC</code> call with dropped <code>/settle</code> reply recovered byte-for-byte while twin unpaid order is blocked (<code>HTTP 409</code>).</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/benchmark-20-trials-3d.png" alt="Encore402 3D 20-Trial Live Testnet Telemetry Deck" />
      <br />
      <sub><strong>3. Interactive 3D Telemetry Deck (<code>/</code>):</strong> 20 consecutive live Testnet recoveries under the <code>30s</code> SLA ceiling (median <code>3.51s</code>, max <code>10.03s</code>).</sub>
    </td>
    <td width="50%">
      <img src="docs/screenshots/wallet-connect-modal.png" alt="Encore402 Connect Stellar Wallet Modal — Freighter, Albedo, xBull, LOBSTR, and 1-Click Demo User" />
      <br />
      <sub><strong>4. SIWS / SEP-43 Wallet Connect (<code>/dashboard</code>):</strong> Freighter v6 SDK, Albedo, xBull, and LOBSTR (up to 20 API keys) plus instant 1-Click Demo User sandbox (max 1 API key).</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/dashboard-side-by-side.png" alt="Encore402 Operator Dashboard — Side-by-Side Order A Paid vs Order B Twin Unpaid Negative Control" width="92%" />
  <br />
  <sub><strong>5. Side-by-Side Operator Simulator (<code>/dashboard</code>):</strong> Order A (paid, reply dropped) vs Order B (identical USDC SAC, payer, recipient, and <code>0.01 USDC</code> amount, distinct Soroban auth nonce &amp; XDR SHA-256 — enforced <code>HTTP 409 Conflict</code>).</sub>
</p>

---

## Verified On-Chain Evidence (Stellar Testnet Protocol 30)

Committed machine-readable proof lives in [`evidence/manifest.json`](evidence/manifest.json), [`evidence/regression_20x.json`](evidence/regression_20x.json), and the separate [`evidence/post_jobs.json`](evidence/post_jobs.json) POST run. All of it can be independently verified against live public Stellar Testnet RPC at any time using `encore_verify`.

| Evidence Item | Status | On-Chain Tx / Result | Ledger | Details |
| :--- | :--- | :--- | :---: | :--- |
| **Order A — Paid, `/settle` reply dropped** | `MATCHED` & Verified | [`4c585674613b...9a00366f`](https://stellar.expert/explorer/testnet/tx/4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f) ([Lab](https://lab.stellar.org/transaction/dashboard?$=network$id=testnet&label=Testnet&horizonUrl=https:////horizon-testnet.stellar.org&rpcUrl=https:////soroban-testnet.stellar.org&passphrase=Test%20SDF%20Network%20/;%20September%202015;&txDashboard$transactionHash=4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f;;)) | `6303643` | `FeeBumpTransaction`, `0.01 USDC` (`100000` stroops) on USDC SAC `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA` via `Rail402 Testnet`. Exact `SorobanAuthorizationEntry` XDR SHA-256 match (`41942ea1...2ee97ac8`, nonce `7670650822481345963`). Recovered in `10,934 ms` with **zero `txHash` hints**. |
| **Order B — Unpaid Negative Control** | `NOT_FOUND` (Zero False Unlock) | Rejected Order A tx (`4c585674...`) | `6303641–6303644` | Identical contract, payer (`GCRWBOHY...PNWER`), recipient (`GBOB7J5R...YJUNK`), and amount (`100000` stroops), but distinct Soroban auth nonce (`4884164706681414206`). Correctly rejected with `Soroban auth nonce mismatch`. |
| **20× Live Dropped-Reply Regression** | **20/20 PASS** (`100%`) | Trial #1: [`803970f03e68...137a43`](https://stellar.expert/explorer/testnet/tx/803970f03e68c8f516a6f3cba3461ff42fde43b0fa7f65b6449e7be60d137a43)<br>Trial #10 (Order B locked): [`d2b0bfe070ca...70af`](https://stellar.expert/explorer/testnet/tx/d2b0bfe070ca663a927465aaa0663a8f9039320f30f32464ab3a9680715b70af) | `6372658–6372707` | Full log in [`evidence/regression_20x.json`](evidence/regression_20x.json): Normal `/api/fee-stats` & `/api/ledger-head` both `200 OK`; **20/20** dropped-reply recoveries (`median 3,512 ms`, `p95 9,032 ms`, `max 10,034 ms`, all `< 30s`); `compute_count=1` & `recovery_count=2` with zero second transfer; **5/5** Negative Control B locked (`409 Conflict`). |
| **Paid `POST /api/jobs` — settle-before-compute + 422 + dropped-reply recovery** | **5/5 PASS** (separate run) | Paid/replay + 422: [`912e1cb970a2...5656274`](https://stellar.expert/explorer/testnet/tx/912e1cb970a2ea2eb7b96ee53f81a10ef719f3a6c1436a9a115b281cb5656274) ([Lab](https://lab.stellar.org/transaction/dashboard?$=network$id=testnet&label=Testnet&horizonUrl=https:////horizon-testnet.stellar.org&rpcUrl=https:////soroban-testnet.stellar.org&passphrase=Test%20SDF%20Network%20/;%20September%202015;&txDashboard$transactionHash=912e1cb970a2ea2eb7b96ee53f81a10ef719f3a6c1436a9a115b281cb5656274;;))<br>Dropped-`/settle` recovery: [`2faaff220142...d8e654`](https://stellar.expert/explorer/testnet/tx/2faaff220142ff831feff05c2bb9f0c9003c4c18d14371e2c2b36b11f6d8e654) ([Lab](https://lab.stellar.org/transaction/dashboard?$=network$id=testnet&label=Testnet&horizonUrl=https:////horizon-testnet.stellar.org&rpcUrl=https:////soroban-testnet.stellar.org&passphrase=Test%20SDF%20Network%20/;%20September%202015;&txDashboard$transactionHash=2faaff220142ff831feff05c2bb9f0c9003c4c18d14371e2c2b36b11f6d8e654;;))<br>Concurrent duplicate: [`b58aaf5c0a85...95d86`](https://stellar.expert/explorer/testnet/tx/b58aaf5c0a856b7ea832a668d26e4267fa35ac63ffb4de7df976fb47e1a95d86) ([Lab](https://lab.stellar.org/transaction/dashboard?$=network$id=testnet&label=Testnet&horizonUrl=https:////horizon-testnet.stellar.org&rpcUrl=https:////soroban-testnet.stellar.org&passphrase=Test%20SDF%20Network%20/;%20September%202015;&txDashboard$transactionHash=b58aaf5c0a856b7ea832a668d26e4267fa35ac63ffb4de7df976fb47e1a95d86;;)) | `6377686–6377691` | Full log in [`evidence/post_jobs.json`](evidence/post_jobs.json): 402 extension probe; paid `200` with byte-identical replay; same key + different body rejected `422 idempotency_key_reuse` with zero recompute and unchanged settled tx/ledger/payload SHA-256; dropped reply `202 unknown_do_not_repay -> PAID_PENDING_EXECUTION -> PAID`, `compute_count=1`, payer claim digest verified, twin Order B locked `409`; concurrent duplicates settled once. |

### Independently Verify the Evidence Yourself

Anyone can re-verify [`evidence/manifest.json`](evidence/manifest.json) and [`evidence/post_jobs.json`](evidence/post_jobs.json) against live public Stellar Testnet RPC (`https://soroban-testnet.stellar.org`):

```bash
# With local Rust toolchain
cargo run --release --locked --bin encore_verify -- --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json

# Or inside the built Docker image (no local Rust needed)
docker compose run --rm --entrypoint encore_verify seller --manifest /home/encore/evidence/manifest.json --post-evidence /home/encore/evidence/post_jobs.json
```

### How to Distinguish a New Live Test from Historical Proof

The Demo UI intentionally separates historical committed evidence from live runs so judges can verify real-time execution at a glance:

1. **Dedicated panels:** Historical committed evidence is shown inside the **20× Evidence & CLI** / **Historical Verified Proof** panel (sourced from `GET /api/evidence/manifest`, fixed at ledger `6303643` and tx `4c585674...9a00366f`). Triggering a live test updates the separate **Live Run / Magic Stage** panel.
2. **Fresh identifiers:** Every live run mints a brand-new `demo-a-<uuid>` payment ID and a new random 64-bit Soroban authorization `nonce`.
3. **Fresh ledger & timestamps:** Live runs settle at a current Stellar Testnet ledger sequence strictly greater than historical ledger `6303643` and display live UTC timestamps alongside clickable Stellar Expert & Stellar Lab links for the newly settled transaction.

---

## How to run

### Prerequisites

- Git, plus `openssl` or `python3` (used once by `scripts/up.sh` to generate
  the local AES-256 key).
- Docker with the Compose v2 plugin (`docker compose version` must work). The
  demo stack builds the Rust services inside Docker, so a local Rust toolchain
  is **not** required for the one-command demo.
- Free local ports `4020` (seller/UI) and `4021` (facilitator proxy). The demo
  buyer on `4022` and PostgreSQL stay inside the Compose network.
- Outbound HTTPS access to Stellar Testnet RPC/Horizon, Friendbot, and the
  Rail402 Testnet facilitator. The isolated demo buyer auto-generates and
  auto-funds an ephemeral **Testnet-only** wallet on first start; never put a
  mainnet secret in `.env`.
- Optional, only for running the verifier/tests outside Docker: a stable Rust
  toolchain. Optional, only for the JS SDK tests: Node.js.

### One command

```bash
git clone https://github.com/encore402/encore402.git
cd encore402
./scripts/up.sh
```

`./scripts/up.sh` copies [`.env.example`](.env.example) to `.env` on first run,
generates a fresh 64-hex-char AES-256-GCM key locally (mode `600`, never printed
to stdout or logs), builds the Rust service binaries inside Docker, runs
PostgreSQL 16 migrations, and starts `postgres`, `proxy`, `seller`, `worker`,
and the isolated `buyer` service in the foreground.

### Expected output

The first build can take several minutes. A healthy start prints lines like:

```text
[encore402] Created .env with a fresh random AES-256 encryption key.
[encore402] Starting Encore402 stack (postgres, proxy, seller, worker, buyer)...
[encore402] Demo UI will be live at: http://localhost:4020
```

followed by Compose build/container logs and `encore-seller listening`,
`encore-proxy listening`, `encore-buyer listening`, and `encore-worker started`
log lines. Then, in a second terminal:

```bash
curl -fsS http://localhost:4020/healthz
# {"service":"encore-seller","status":"ok"}

curl -i -X POST http://localhost:4020/api/jobs \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: judge-probe-1' \
  -d '{"task":"summarize","input":"hello"}'
# HTTP/1.1 402 Payment Required, with extensions.idempotency
# executionMode=settle_before_compute in the x402 offer.
```

Open the demo surfaces:

- **Overview & Magic Stage:** `http://localhost:4020/`
- **Operator Dashboard:** `http://localhost:4020/dashboard`
- **Developer Docs:** `http://localhost:4020/docs`
- **Pitch Deck:** `http://localhost:4020/pitch`

Live hosted demo: <https://encore402.sieralabs.com/>.

### Configuration

[`.env.example`](.env.example) documents every runtime variable with safe
Testnet defaults and no real secrets. The only required secret is
`ENCORE_ENCRYPTION_KEY`, which `scripts/up.sh` generates for you; optional
variables cover bind addresses, Stellar RPC/Horizon and facilitator URLs,
price/retention, reservation and compute caps, paid-POST body limit, worker
reconciliation pacing, logging, and the isolated demo buyer. Test/evidence
runner variables are listed separately at the bottom of `.env.example` and are
not needed for the demo. If you change PostgreSQL credentials in `.env`, keep
`DATABASE_URL` consistent with them.

### Stop / reset

Press `Ctrl+C` in the terminal running `./scripts/up.sh`, then stop and remove
the containers while keeping the local database volume:

```bash
docker compose down
```

For a completely clean reset, including deleting the local PostgreSQL volume
and all local receipts/tenants:

```bash
docker compose down -v
rm .env
```

---

## Why Stellar Cannot Be Replaced by a Plain Payments Table

A naive recovery layer tries to reconcile lost payments by saving `(txHash)` or matching `(payer, recipient, amount)`. Both approaches break on Stellar x402 `exact`:

1. **Client-computed `txHash` is unreliable under x402 facilitators:** In Stellar x402 `exact`, the buyer signs a Soroban authorization entry and sends a signed payment payload to the seller, who forwards it to a facilitator (`Rail402 Testnet`). The facilitator sponsors fees, may reconstruct the outer envelope, and submits a **`FeeBumpTransaction`** wrapping the inner `InvokeHostFunction` (`transfer`). When the `/settle` response drops in flight, the seller never receives the facilitator's final `txHash`.
2. **A plain `(payer, recipient, amount)` table suffers from cross-order collision:** If the same AI agent sends two `0.01 USDC` requests (Order A and Order B) to the same seller, and only Order A settles while Order B's signature is never submitted, a plain SQL payments table cannot distinguish which order the on-chain transfer belongs to — risking a **false unlock** of unpaid Order B.
3. **Stellar's `SorobanAuthorizationEntry` solves this cryptographically:** Before forwarding `/settle`, `encore-seller` parses the buyer's XDR payload (`stellar-xdr 30.0.0`), computes the SHA-256 fingerprint of the canonical `SorobanAuthorizationEntry` XDR bytes, and persists `(asset_contract, payer, recipient, amount_stroops, auth_nonce, signature_expiration_ledger, auth_entry_fingerprint, start_ledger)` alongside the AES-256-GCM encrypted response payload.
4. **Pure public-RPC reconciliation:** `encore-worker` polls public Stellar RPC `getEvents` for the USDC SAC contract starting at `start_ledger`, fetches candidate transactions with `getTransaction`, unwraps `FeeBumpTransaction` envelopes, validates the single `InvokeHostFunction` `transfer` structure, and requires an **exact match** on contract, payer, recipient, amount, `nonce`, `signature_expiration_ledger`, and `auth_entry_fingerprint`. No private facilitator status endpoint is needed, and Order B (identical payer/recipient/amount, different nonce) is cryptographically prevented from unlocking on Order A's transaction.

---

## Architecture & Trust Isolation

```mermaid
flowchart LR
    UI["Web UI (/, /dashboard, /docs, /pitch)"] -->|"HTTP + SIWS / Bearer API Key"| Seller["encore-seller (:4020)"]
    Seller <-->|"Optional demo orchestration"| Buyer["encore-buyer (:4022, isolated Testnet signer)"]
    Buyer -->|"Signed x402 PAYMENT-SIGNATURE & Ed25519 claim"| Seller
    Seller <-->|"Encrypted escrow, tenants, API keys & atomic tx claim"| PG[("PostgreSQL 16")]
    Seller -->|"/verify & /settle"| Proxy["encore-proxy (:4021, fault-injection proxy)"]
    Proxy -->|"Forward (or drop /settle reply -> 504)"| Rail["Rail402 Testnet Facilitator"]
    Rail -->|"FeeBumpTransaction (USDC SAC transfer)"| Stellar["Stellar Testnet (Protocol 30)"]
    Worker["encore-worker (pure RPC-only, NO txHash hints)"] <-->|"Pending receipts -> PAID / ESCALATED"| PG
    Worker -->|"Public RPC getEvents + getTransaction ONLY"| Stellar
```

**Strict service isolation boundaries:**
- **`encore-buyer`** is the only service holding the ephemeral demo buyer private key; `encore-seller`, `encore-proxy`, and `encore-worker` never see buyer private keys.
- **`encore-worker`** connects only to PostgreSQL and public Stellar RPC (`getEvents` + `getTransaction`). It has zero access to the facilitator, zero `txHash` hints, and zero private keys.
- **`encore-proxy`** forwards `/supported`, `/verify`, and `/settle` to `Rail402 Testnet` with redirects disabled and bounded reads. When fault injection is enabled (`ENCORE_DROP_SETTLE_REPLY=true` or per-request `x-encore-drop-settle-reply: true` when `ENCORE_ALLOW_DEMO_FAULT_HEADER=true`), it transmits `/settle` upstream so real settlement occurs on Stellar, then discards the reply & `txHash` and returns `504 Gateway Timeout`.

### Workspace Crates (7 Rust Crates)

| Crate | Role |
| :--- | :--- |
| `encore-stellar` | Stellar Protocol 30 XDR parsing (`FeeBumpTransaction` unwrapping, `SorobanAuthorizationEntry` fingerprinting), `Rail402` client, public Stellar RPC client (`getEvents`, `getTransaction`, `getLatestLedger`), `reconcile_without_hash`, and `encore_verify` CLI. |
| `encore-receipt` | Receipt state machine (`PENDING_RECONCILE`, `PAID`, `RECOVERED`, `EXPIRED`, `ESCALATED`), AES-256-GCM payload encryption/decryption, and single-use Ed25519 recovery challenge signing/verification. |
| `encore-db` | `sqlx` PostgreSQL 16 repository, migrations (`db/migrations`), atomic tx-hash uniqueness claims (`mark_paid_atomic`), multi-tenant workspaces, hashed API key lifecycle, single-use challenge consumption, and payload retention purging. |
| `encore-proxy` | Transparent x402 facilitator proxy (`:4021`) with controlled `/settle` reply-drop fault injection and SSRF/redirect hardening. |
| `encore-seller` | x402 protected API server (`:4020`), encrypted response escrow, recovery challenge/claim endpoints, SIWS/SEP-43 + API-key tenant auth, per-IP demo rate limiting, embedded 4-page web UI (`apps/demo`), and committed evidence manifest endpoint. |
| `encore-worker` | Pure public-RPC reconciliation daemon polling pending receipts against Stellar RPC `getEvents` + `getTransaction`, plus expired payload cleanup. |
| `encore-buyer` | Isolated Testnet buyer service (`:4022`) that auto-generates and auto-funds an ephemeral Stellar Testnet keypair (Friendbot + DEX USDC swap), signs x402 `PAYMENT-SIGNATURE` payloads, and signs Ed25519 recovery claims. |

### Repository Structure

```text
encore402/
├── apps/
│   └── demo/                        # Embedded 4-page web UI served by encore-seller
│       ├── index.html               # Overview, 4-step cursor walkthrough, Order A/B stage, 3D telemetry & Evidence Card
│       ├── dashboard.html           # Public XDR Inspector (?view=inspector), Live Simulator, Tenant Receipts & API Keys
│       ├── docs.html                # Quickstart, SDK/MCP/A2A integration, HTTP API reference & security boundaries
│       ├── pitch.html               # 8-slide interactive hackathon pitch deck
│       ├── app.js                   # Client state, WebCrypto SHA-256 verification, SIWS auth & XDR Inspector wiring
│       ├── landing-motion.js        # Three.js r170 orbital vault + 3D 20-trial telemetry deck & Motion choreography
│       ├── styles.css               # Dark editorial design system, responsive desktop & mobile bottom-nav layout
│       └── encore402-icon.svg       # Vector brand mark
├── crates/                          # 7-crate Rust Edition 2024 workspace
│   ├── encore-stellar/              # Protocol 30 XDR parser, FeeBump unwrap, Soroban RPC reconciler & encore_verify CLI
│   ├── encore-receipt/              # Receipt state machine, AES-256-GCM AAD escrow & Ed25519 ownership challenges
│   ├── encore-db/                   # sqlx PostgreSQL 16 repository, atomic tx claims, tenant & API key storage + tests
│   ├── encore-proxy/                # Transparent x402 facilitator proxy (:4021) with controlled /settle reply-drop
│   ├── encore-seller/               # Protected API server (:4020), /mcp, /a2a, /.well-known/agent.json, /sdk & tenant auth
│   ├── encore-worker/               # Pure public-RPC reconciliation daemon & expired payload retention sweeper
│   └── encore-buyer/                # Isolated Testnet demo buyer (:4022) & 20-trial regression runner
├── sdk/
│   └── js/                          # Zero-dependency ESM client SDK (also served live at /sdk/encore402.mjs)
│       ├── encore402.mjs            # encoreFetch(), EncoreTenantClient, computeSha256Hex() & EncoreRecoveryError
│       ├── encore402.d.ts           # TypeScript declarations
│       ├── encore402.test.mjs       # Node test suite (8/8 unit & security guard tests)
│       └── package.json             # Package metadata
├── db/
│   └── migrations/                  # PostgreSQL 16 schema migrations (0001_init.sql, 0002_tenants.sql)
├── evidence/
│   ├── manifest.json                # Committed Stellar Testnet Order A vs Twin Order B proof (Ledger 6303643)
│   ├── regression_20x.json          # Committed 20/20 GET dropped-reply regression log
│   └── post_jobs.json               # Separate 5/5 paid POST /api/jobs evidence (422, recovery, single settlement)
├── docs/
│   └── screenshots/                 # Verified UI & cover banner captures embedded in README
├── scripts/
│   ├── up.sh                        # One-command local Docker Compose bootstrap with generated encryption key
│   └── protect-main.sh              # Idempotent GitHub Branch Protection setup script for main
├── .github/
│   ├── workflows/                   # CI (Rust fmt/clippy/Postgres tests, Gitleaks, Docker), Evidence Verifier & AI Review
│   └── dependabot.yml               # Grouped Actions & pinned crypto crate dependency policy
├── Cargo.toml / Cargo.lock          # Rust workspace manifest and locked dependencies
├── Dockerfile / compose.yaml        # Multi-stage Rust build & 5-service stack (postgres, proxy, seller, worker, buyer)
├── SECURITY.md                      # Threat model, implemented controls, pinned crypto deps & disclosure process
├── AGENTS.md                        # Judge/contributor run, verify, test, and safety instructions
└── README.md                        # Project overview, How to run, evidence, API, SDK & roadmap
```

---

## HTTP API Reference (`encore-seller` `:4020`)

### 1. Public x402 Paid API & Recovery Endpoints (CORS-Enabled)

| Method & Path | Description |
| :--- | :--- |
| `GET /healthz` | Service liveness & database connectivity health check. |
| `GET /api/fee-stats` | x402-gated Stellar Testnet Soroban fee statistics (`0.01 USDC`, execution mode `compute_before_settle`). Returns `402 Payment Required` without valid `PAYMENT-SIGNATURE`; escrows AES-256-GCM bytes and returns `202 Accepted` (`unknown_do_not_repay`) with recovery receipt on dropped `/settle`. |
| `GET /api/ledger-head` | x402-gated latest Stellar Testnet ledger snapshot (`0.01 USDC`, `compute_before_settle`). |
| `POST /api/jobs` | x402-gated deterministic JSON job (`0.01 USDC`, execution mode `settle_before_compute`): bounded body (default 128 KiB, `413` over limit), `Content-Type: application/json` required. Settlement is confirmed **before** compute; replays with the same `X-Payment-Id`/`Idempotency-Key` + byte-identical body return the stored response (`compute_count: 1`); same key with a different body/content-type/query returns `422 idempotency_key_reuse`; a concurrent in-flight duplicate returns `409`; settled-but-failed compute returns `502 paid_upstream_failed` and replaying the identical request retries execution without repaying. |
| `GET /api/receipts/{payment_id}` | Read current receipt status (incl. `paid_pending_execution` / `paid_upstream_failed`), execution mode, compute units, reconciliation metadata, matched `settled_tx_hash`, `settled_ledger`, `compute_count`, and `recovery_count`. |
| `POST /api/recovery/challenge` | Mint a short-lived, single-use Ed25519 ownership challenge bound to `payment_id`, domain, and payer address. |
| `POST /api/recovery/claim` | Verify the payer's Ed25519 signature over the challenge and return the exact original paid response bytes (or `409 Conflict` if unpaid, or `410 Gone` with settlement proof after payload retention expiry). |
| `GET /sdk/encore402.mjs` | Serves the zero-dependency drop-in ESM SDK (`encoreFetch`, `EncoreTenantClient`, `computeSha256Hex`). |
| `POST /mcp` | Live Streamable HTTP Model Context Protocol (JSON-RPC 2.0) server exposing 6 tools with full human-UI parity: `encore_x402_offer`, `encore_get_receipt`, `encore_list_tenant_receipts`, `encore_get_verified_evidence`, plus authenticated live execution tools `encore_run_testnet_recovery` and `encore_recover_payment`. |
| `GET /.well-known/agent.json` | Google A2A discovery Agent Card publishing Encore402's paid endpoints, MCP server, SDK URL, and live execution/recovery/audit skills. |
| `POST /a2a` | Google A2A v0.2.0 JSON-RPC endpoint supporting x402 offer quotes (`message/send`) and authenticated live Testnet recovery execution & Ed25519 claim verification (`tasks/send` with `action: "run_testnet_recovery"` or `"recover_payment"`). |
| `GET /api/evidence/manifest` | Serve the committed [`evidence/manifest.json`](evidence/manifest.json) on-chain proof bundle. |

### 2. Multi-Tenant Authentication (SIWS / SEP-43 & Guest Sandbox — Same-Origin)

| Method & Path | Description |
| :--- | :--- |
| `POST /api/auth/challenge` | Issue a domain-bound, single-use **Sign-In With Stellar (SIWS / SEP-43)** challenge for a Stellar `G...` public key (Freighter v6 SDK, Albedo, xBull, LOBSTR). |
| `POST /api/auth/verify` | Verify the wallet's Ed25519 signature over the SIWS challenge, provision/load the tenant's isolated PostgreSQL 16 workspace, and set an `HttpOnly` HMAC-signed session cookie. |
| `POST /api/auth/guest` | 1-Click **Demo User** (`guest_testnet`) sign-in. Provisions an ephemeral isolated Stellar Testnet tenant workspace with zero wallet extension required (rate-limited to **1 active API key**). |
| `GET /api/auth/me` | Return the authenticated tenant profile, wallet provider, `is_demo_user`, `max_active_api_keys`, and isolated workspace statistics. |
| `POST /api/auth/logout` | Clear the active session cookie (`Set-Cookie` expiry). |

### 3. Tenant Workspace & API Key Endpoints (Session Cookie or `enc_live_...` API Key)

`/api/tenant/receipts` and `/api/tenant/settings` accept either an authenticated browser session cookie **or** programmatic API-key authentication via:
- `Authorization: Bearer enc_live_<hex>`
- `X-API-Key: enc_live_<hex>`

For least privilege, API key management routes (`/api/tenant/api-keys*`) require an authenticated **session cookie only** — an `enc_live_...` key cannot list, mint, or revoke other keys.

| Method & Path | Description |
| :--- | :--- |
| `GET /api/tenant/receipts` | List receipts strictly scoped to the authenticated tenant's isolated PostgreSQL ledger (never leaks cross-tenant receipts). |
| `PATCH /api/tenant/settings` | Update tenant display name, webhook/recovery preferences, and workspace settings. |
| `GET /api/tenant/api-keys` | List the tenant's API keys (prefix + metadata only — plaintext secrets are never stored), along with `active_api_keys` and `max_active_api_keys`. |
| `POST /api/tenant/api-keys` | Mint a new `enc_live_...` key (`201 Created`, plaintext returned **once**; SHA-256 hash persisted in PostgreSQL). **Demo User (`guest_testnet`) quota:** strictly capped at **1 active key** — requesting a second active key returns **`HTTP 429 Too Many Requests`** (`demo_api_key_limit_reached`). SIWS wallet-authenticated tenants unlock up to **20 active keys** (`HTTP 409 Conflict` when full). |
| `DELETE /api/tenant/api-keys/{key_id}` | Revoke an active API key immediately (revoked keys are rejected on subsequent Bearer / `X-API-Key` requests). |

### 4. Interactive Demo Orchestration & Rate Limiting (Same-Origin)

| Method & Path | Description |
| :--- | :--- |
| `GET /api/demo/status` | Report live Testnet demo buyer readiness, USDC SAC address, pricing (`0.01 USDC`), and service health. |
| `POST /api/demo/run` | Start a real Stellar Testnet paid call as an async job (returns `202` with an idempotent client `run_id`; poll `GET /api/demo/run/{run_id}`, and poll the same id instead of re-running if the POST transport drops): (normal or dropped `/settle` Order A + twin unpaid negative control Order B), attaching receipts to the caller's tenant if signed in. **Per-IP rate limited (`HTTP 429 Too Many Requests`)** to protect the shared Testnet demo buyer's USDC balance. |
| `POST /api/demo/recover` | Trigger Ed25519 challenge-response claim for a reconciled demo receipt without initiating any second on-chain transfer. Subject to per-IP rate limiting (`HTTP 429`). |

Example programmatic tenant query with an `enc_live_...` key:

```bash
curl -sS https://encore402.sieralabs.com/api/tenant/receipts \
  -H "Authorization: Bearer enc_live_your_key_here"
# Also accepted via: -H "X-API-Key: enc_live_your_key_here"
```

---

## Drop-In SDK, Live MCP & A2A Integration

Encore402 ships a zero-dependency ESM SDK (`sdk/js/encore402.mjs` + TypeScript declarations `sdk/js/encore402.d.ts`), a live Streamable HTTP **MCP** server (`POST /mcp`), and a Google **A2A Agent Card** (`GET /.well-known/agent.json`) so agents and apps can integrate with zero npm install.

### 1. Zero-Install HTTPS ESM SDK (`encoreFetch`, `encorePaidPost` & `EncoreTenantClient`)

`encoreFetch` guarantees `pay()` is called **at most once**. If `/settle` drops (`202 Accepted` or `502`/`503`/`504`), it automatically polls `/api/receipts/{paymentId}`, signs the single-use Ed25519 challenge, claims the exact bytes, and verifies SHA-256 via Web Crypto:

```js
import {
  encoreFetch,
  encorePaidPost,
  EncoreTenantClient,
} from "https://encore402.sieralabs.com/sdk/encore402.mjs";

const res = await encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
  pay: async (requirements, { paymentId }) => signX402Payment(requirements, paymentId),
  signChallenge: async (canonicalMessage) => signStellarMessage(canonicalMessage),
});

// Paid POST /api/jobs (settle-before-compute): the exact body bytes are replayed on
// every retry so the v2 request fingerprint (sha256 over body bytes) matches.
const job = await encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
  json: { input: "hello encore", limit: 3 },
  pay: async (requirements, { paymentId }) => signX402Payment(requirements, paymentId),
  signChallenge: async (canonicalMessage) => signStellarMessage(canonicalMessage),
});

// Programmatic tenant ledger, A2A discovery, and MCP JSON-RPC 2.0 client
const client = new EncoreTenantClient({
  baseUrl: "https://encore402.sieralabs.com",
  apiKey: process.env.ENCORE402_API_KEY, // Mint in /dashboard (enc_live_...)
});
const { receipts } = await client.listReceipts();
const tools = await client.mcpListTools();
```

Run the zero-dependency SDK unit test suite locally (`Node 20+`):

```bash
node --test sdk/js/encore402.test.mjs
```

### 2. Live MCP Server (`POST /mcp`) & A2A Agent Card (`GET /.well-known/agent.json`)

```bash
# Discover all 6 MCP tools (read + authenticated live execution)
curl -sS -X POST https://encore402.sieralabs.com/mcp \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | jq .

# Query tenant-scoped receipts over MCP with a Bearer API key
curl -sS -X POST https://encore402.sieralabs.com/mcp \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer enc_live_your_key_here" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"encore_list_tenant_receipts","arguments":{"limit":10}}}' | jq .

# Fetch Google A2A Agent Card discovery document
curl -sS https://encore402.sieralabs.com/.well-known/agent.json | jq .
```

---

## What Was Built During Stellar Hacks: Full Orbit

Everything in this repository was engineered from scratch during **Stellar Hacks: Full Orbit** into a reproducible, live-deployed Stellar Testnet reference middleware:

- **Zero-`txHash` Soroban Reconciliation Engine (`encore-stellar` + `encore-worker`):** Protocol 30 XDR parser that unwraps `FeeBumpTransaction` envelopes, validates single-op `InvokeHostFunction` (`transfer`) USDC SAC calls, and matches exact `SorobanAuthorizationEntry` SHA-256 fingerprints & 64-bit nonces via public Stellar RPC (`getEvents` + `getTransaction`) with zero facilitator status APIs.
- **Encrypted Escrow & Payer-Bound Claim Protocol (`encore-receipt` + `encore-seller` + `encore-db`):** Pre-settlement AES-256-GCM response vault in PostgreSQL 16, atomic 1-to-1 `(network, tx_hash)` uniqueness enforcement, single-use domain-bound Ed25519 recovery challenges, and `410 Gone` retention proofs.
- **Multi-Tenant Stellar Wallet Portal & Programmatic API Keys:** Full SIWS / SEP-43 sign-in supporting **Freighter v6 SDK**, **Albedo**, **xBull**, and **LOBSTR**, plus a zero-friction **1-Click Demo User** sandbox with strict PostgreSQL tenant isolation, `enc_live_...` Bearer / `X-API-Key` authentication, Demo User 1-active-key `HTTP 429` enforcement, and per-IP demo rate limiting.
- **4-Page Interactive Web Application (`apps/demo`):** `/` (3D Stellar Orbital Vault, Before/After strip, 1-click live Testnet Magic Stage, interactive 3D 20-Trial Telemetry Deck), `/dashboard` (side-by-side Order A/B simulator with WebCrypto SHA-256 verification, My Receipts, API Keys, Live Wire Trace, 20× Evidence), `/docs`, and `/pitch` (8-slide deck).
- **End-to-End Verification & Chaos Harness (`encore-proxy`, `encore-buyer`, `encore_verify`):** Controlled `/settle` reply-drop proxy, isolated auto-funding Testnet buyer, independent RPC verification CLI, and committed **20/20** live Testnet regression proof (`evidence/regression_20x.json`), live on HTTPS at **[https://encore402.sieralabs.com](https://encore402.sieralabs.com)**.

---

## Business Model & Post-Hackathon Roadmap

Encore402 is currently an **unaudited Stellar Testnet reference implementation with zero customers, zero mainnet deployments, and zero revenue**. The Stellar x402 market is still very small today — pricing is designed for when agent API volume arrives, staying natively aligned with x402's zero-account, pay-per-call economics (**pay-per-recovery first, optional SaaS second**):

1. **Headline Monetization — Pay-Per-Recovery via x402 (Planned, Post-Audit · `$0.001 USDC` per successful recovery):** Pinned launch fee (1/10th of a `$0.01` API call), settled directly over Stellar x402 with no accounts and no subscriptions. Sellers pay **only when Encore402 successfully recovers a dropped-reply response** — **no recovery, no fee**.
   - *Unit-economics example:* On **100,000 paid calls/month** at `$0.01` (`$1,000` volume) with the documented `4.3%` non-delivery rate (`x402#4367`), **4,300 replies drop**. Buyers avoid **`$43.00`** in double-charge risk while the seller pays **`$4.30`** total (`0.43%` effective cost; `$0` on the 95,700 clean calls) — or **`$0`** when self-hosting the MIT middleware.
2. **Open-Source Middleware Core (Available Today · `$0` · MIT License):** Self-hosted Rust crates, Docker Compose stack, PostgreSQL 16 migrations, JS/TS SDK, MCP/A2A endpoints, and the `encore_verify` RPC auditor CLI remain permanently free to self-host.
3. **Optional Layer 2 — Team Reliability Cloud (Planned, Post-Audit · `$29–$99 / team / month`):** Secondary optional managed layer for teams that want hosted fleet dashboards, a facilitator failure atlas, reconciliation SLA monitoring (`<30s`), and alerting on top of the pay-per-recovery core (offered only after an independent security audit and KMS-backed envelope encryption).

### Post-Hackathon Distribution Milestones
1. Ship drop-in middleware adapters alongside the Rust/Axum reference server (TypeScript/Node x402 middleware + reverse-proxy sidecar mode so *any* language stack gets Encore402 recovery without rewriting handlers).
2. Integrate into **Stellar x402** starter templates, facilitator partner docs (e.g., `Rail402` and Soroban agentic payment guides), and Stellar Developer Discord / Soroban hackathons.
3. Complete an independent third-party cryptography/security audit and KMS-backed envelope encryption before any **Stellar Mainnet** release.

---

## Security Invariants & Honest Limitations (Non-Goals)

### Enforced Security Invariants
- **Paid GET (`compute_before_settle`) + paid POST (`settle_before_compute`):** Cheap GET endpoints (`/api/fee-stats`, `/api/ledger-head`) compute before settlement with single-flight reservations. The settle-first guaranteed payload route is `POST /api/jobs` (bounded JSON ≤ 128 KiB, deterministic result, body-bound idempotency). Arbitrary side-effecting upstream `POST`/`PUT`/`DELETE` mutations are not proxied.
- **Fail-closed preflight (zero compute on rejection):** facilitator `/verify`, strict RPC `simulateTransaction(authMode=enforce)` on the exact envelope, authorization expiry margin vs latest ledger (default 4), explicit payer balance + recipient trustline check, atomic PostgreSQL reservation (unique `payment_id`, `auth_entry_fingerprint`, `(payer, nonce)`; per-payer active cap default 1), and per-endpoint/per-payment compute budget (default 64 units). Residual risk remains: chain state can change between simulation and settle — see [`docs/IDEMPOTENCY_PROFILE.md`](docs/IDEMPOTENCY_PROFILE.md).
- **Idempotency profile v1:** `X-Payment-Id` / `Idempotency-Key` alias, domain-separated v2 fingerprint (method, path, sorted query, normalized content-type, SHA-256 of exact body bytes), legacy v1 GET replay preserved, `422 idempotency_key_reuse` with mismatch proof, `409` in-flight, `413` body limit, `202 unknown_do_not_repay` / `502 paid_upstream_failed` no-repay semantics.
- **Zero-trust reconciliation:** `encore-worker` never trusts client-supplied `txHash` values and never polls private facilitator status endpoints; every unlock requires a verified on-chain `FeeBumpTransaction` / `InvokeHostFunction` `transfer` matching the exact `SorobanAuthorizationEntry` XDR SHA-256 fingerprint and nonce.
- **Atomic 1-to-1 settlement binding:** PostgreSQL enforces a unique constraint on `(network, tx_hash)` so a single on-chain transaction can never unlock two receipts.
- **Payer-authenticated claim:** Claiming escrowed bytes requires signing a single-use, domain-bound challenge with the payer's Stellar Ed25519 key (`ed25519-dalek 2.2`).
- **Tenant & API key isolation:** Tenant receipts are strictly partitioned by `tenant_id` in PostgreSQL; `enc_live_...` API keys are stored only as SHA-256 hashes (never plaintext), demo workspaces are capped at 1 active key (`HTTP 429`), and public demo simulation endpoints enforce per-IP rate limiting.
- **Bounded encrypted payload retention:** Escrowed response bodies are encrypted at rest with AES-256-GCM and purged after `PAYLOAD_RETENTION_SECONDS` (default **10 minutes / `600s`**). Claims after purge return **`410 Gone`** along with the verifiable on-chain settlement proof (`tx_hash`, ledger).
- **Secret hygiene:** `PAYMENT-SIGNATURE`, `ENCORE_ENCRYPTION_KEY`, `DEMO_BUYER_SECRET`, and `enc_live_...` credentials are never written to logs, and `.gitleaks.toml` guards CI against accidental secret commits.

### Honest Limitations (Non-Goals)
- **Testnet only & unaudited (zero mainnet users):** Built and verified exclusively for **Stellar Testnet** during this hackathon; do not deploy with Mainnet USDC without an independent third-party security audit. Full threat model, pinned cryptographic dependencies, and vulnerability disclosure instructions are documented in [`SECURITY.md`](SECURITY.md).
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
| **Wallet Authentication** | SIWS / SEP-43 (Freighter v6 SDK, Albedo, xBull, LOBSTR + Guest Sandbox) |
| **x402 Facilitator** | `Rail402 Testnet` (`https://testnet.rail402.dev`) |
| **Settlement Asset** | Testnet USDC SAC — `CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA` |
| **License** | [MIT License](LICENSE) |
