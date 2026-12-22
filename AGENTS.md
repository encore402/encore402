# Encore402 — judge and contributor instructions

Encore402 is a Stellar **Testnet** reference implementation of idempotency-key
recovery for x402 paid GET and POST APIs. It is unaudited and must never be
pointed at mainnet funds without an external security audit.

## How to run

Prerequisites: Git, `openssl` or `python3` (one-time local key generation),
Docker with Compose v2, free ports `4020`/`4021`, and
outbound HTTPS to Stellar Testnet RPC/Horizon, Friendbot, and the Rail402
Testnet facilitator. A local Rust toolchain is optional (verifier/tests only).

```bash
git clone https://github.com/encore402/encore402.git
cd encore402
./scripts/up.sh
```

Expected: `[encore402] Demo UI will be live at: http://localhost:4020`, then
seller/proxy/buyer listening logs and `encore-worker started`. Verify with:

```bash
curl -fsS http://localhost:4020/healthz
# {"service":"encore-seller","status":"ok"}
```

Demo: `http://localhost:4020/` (dashboard `/dashboard`, docs `/docs`, pitch
`/pitch`). Hosted demo: <https://encore402.sieralabs.com/>.

Stop with `Ctrl+C`, then `docker compose down` (keeps the database volume) or
`docker compose down -v` plus `rm .env` for a clean reset.

Configuration is documented in `.env.example` (safe Testnet defaults, no real
secrets). `scripts/up.sh` generates `ENCORE_ENCRYPTION_KEY` into a mode-600
`.env`; never commit `.env` or any secret, and never use a mainnet key.

## Verify the committed evidence

```bash
cargo run --release --locked --bin encore_verify -- \
  --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json
```

Keep the runs separate and honest: `evidence/regression_20x.json` is the 20/20
GET dropped-reply regression; `evidence/post_jobs.json` is a separate 5/5 paid
`POST /api/jobs` run (402 probe, paid replay, 422 body mismatch, dropped-reply
recovery, concurrent single settlement). Do not merge the two into one claim,
and do not edit evidence files to make a claim pass — regenerate them with the
regression runner or leave them untouched.

## Test

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
node --test sdk/js/encore402.test.mjs
docker compose config --quiet
```

Some database tests need a reachable PostgreSQL via `DATABASE_URL`; the
Compose stack provides one. Live Testnet evidence runs spend small amounts of
Testnet USDC from the isolated demo buyer — run them deliberately, not in a
loop, and record the result honestly.

## Architecture boundaries (do not break)

- `encore-buyer` is the only service holding the demo buyer secret.
- `encore-worker` talks only to PostgreSQL and public Stellar RPC
  (`getEvents`/`getTransaction`); no facilitator access, no `txHash` hints, no
  private keys.
- Cheap GET routes use `compute_before_settle`; expensive paid POST routes use
  `settle_before_compute` with `PAID_PENDING_EXECUTION` /
  `PAID_UPSTREAM_FAILED` states. Same idempotency key + different request
  fingerprint must stay `422 idempotency_key_reuse` with zero recompute; unpaid
  twin orders must stay locked (`409`).
- Preflight is fail-closed: facilitator verify, strict RPC simulation,
  balance/trustline and expiry checks, atomic reservation, compute budget —
  zero upstream compute on rejection.

## Changing code

- Keep changes small and focused; update README/docs/UI copy in the same change
  when behavior, defaults, or evidence claims change.
- Public copy must match the code and committed evidence exactly (defaults,
  counts, ledgers, tx hashes). Label unfinished or mocked behavior honestly.
- English for code, comments, docs, commits, and pull requests.
- Never add secrets, mainnet credentials, or prompt-injection/hidden content.
