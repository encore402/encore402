# Encore402 Operations Runbook

Deployment, rollback and evidence verification for the paid POST /api/jobs
preflight + settle-before-compute idempotency release.

## Topology

| Service | Compose entrypoint | Host port | Role |
| --- | --- | --- | --- |
| postgres | postgres:16-alpine | 5432 | Receipts, reservations, payloads (migrations 0001-0003) |
| seller | `encore-seller` | 4020 | Axum API: /api/jobs, /api/receipts, /api/recovery/*; applies migrations on boot |
| worker | `encore-worker` | - | Reconciles unknown receipts without settlement hash; executes settle-before-compute payloads |
| proxy | `encore-proxy` | 4021 | Facilitator fault-injection proxy in front of `UPSTREAM_FACILITATOR_URL` |
| buyer | `encore-buyer` | 4022 (internal) | Demo buyer UI/service |

The seller talks to the **proxy** (`FACILITATOR_URL=http://proxy:4021`), never
directly to the upstream facilitator: the proxy is what honors the demo fault
headers (`x-encore-drop-settle-reply: 1 | skip-upstream`) when
`ENCORE_ALLOW_DEMO_FAULT_HEADER=true` (default in compose). Pointing the seller
straight at the upstream silently disables the fault path.

## Deploy

```bash
cd /root/encore402
# keep the previous image for rollback before rebuilding
docker tag encore402:local encore402:rollback || true
docker build -t encore402:local .
docker compose up -d
```

Configuration comes from `/root/encore402/.env` (never bake secrets into the
image). Relevant knobs: `DATABASE_URL`, `ENCORE_ENCRYPTION_KEY`,
`FACILITATOR_URL`, `UPSTREAM_FACILITATOR_URL`, `SELLER_PAY_TO`,
`STELLAR_RPC_URL`, `PRICE_STROOPS`, `RECONCILE_INTERVAL_MS`,
`RECONCILE_MAX_PAGES`, `ENCORE_ALLOW_DEMO_FAULT_HEADER`.

Verify after deploy:

```bash
docker compose ps
curl -fsS http://localhost:4020/healthz
curl -s -o /dev/null -w '%{http_code}\n' -X GET http://localhost:4020/api/jobs   # expect 405
curl -s http://localhost:4020/api/receipts/<payment_id> | jq '{status, compute_count, recovery_count}'
docker compose logs --tail=50 seller worker proxy
```

## Rollback

1. Re-tag and restart: `docker tag encore402:rollback encore402:local && docker compose up -d seller worker proxy`.
2. Migrations are additive (0003 adds idempotency columns/tables); the previous
   image keeps working against the migrated schema, so no DB downgrade is needed.
3. Receipts parked in `unknown_do_not_repay` are reconciled by the worker once
   the previous build is back; do not hand-edit receipts or reservations.
4. Recovery is safe to retry: `POST /api/recovery/claim` is idempotent and never
   returns plaintext for unpaid receipts (409).

## Worker reconciliation

The worker polls receipts in `pending_settle` / `unknown_do_not_repay` ordered
by `updated_at ASC` and scans ledgers from `start_ledger` to head, bounded by
`RECONCILE_MAX_PAGES` (default 10). A receipt parked with an old `start_ledger`
can exhaust the per-receipt page budget every cycle and starve fresh receipts;
the fix is either to give the worker enough pages to catch up once
(`RECONCILE_MAX_PAGES=500` lets it reach head and escalate expired
authorizations), or to run against a clean database. Third-party settlement
lookups also fall back to Horizon when available.

## Verification gate

Run before promoting an image:

```bash
cargo test --workspace            # unit + Postgres integration (needs DATABASE_URL)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
(cd sdk/js && npm test)
```

Live Testnet evidence (requires a funded demo buyer and the fault proxy):

```bash
set -a; source /root/encore402/.env; set +a
export SELLER_URL=http://127.0.0.1:4020 TRIALS=20 POST_EVIDENCE=1
./target/release/encore_regression        # writes evidence/regression_20x.json
```

Gate on `evidence/regression_20x.json`:

```bash
jq '{schema_version, all_passed: .summary.all_passed,
     trials: "\(.summary.trials_passed)/\(.summary.trials_total)",
     neg: "\(.summary.negative_controls_locked)/\(.summary.negative_controls_total)",
     post: "\(.post_evidence.passed_cases)/\(.post_evidence.total_cases)",
     post_all: .post_evidence.all_passed}' evidence/regression_20x.json
```

Expected: `all_passed=true`, `trials=20/20`, `neg=20/20`, `post_all=true`.
Schema version 2 adds the `post_evidence` section covering: endpoint extension
probe (402 advertises `stellar-x402-idempotency-v1`), paid POST deterministic
byte-identical replay, 422 `idempotency_key_reuse` on body mismatch with zero
recompute, Order A dropped settle reply (202 -> worker recovery -> claims ->
paid replay) paired with Order B `skip-upstream` staying locked (409), and
concurrent duplicate POSTs (one 200, the duplicate answered with 409
`reservation_in_flight` or, when the receipt row already exists, 202
`pending_settle`/`unknown_do_not_repay`; always a single settle and a single
compute).

## Assumptions

- PostgreSQL is provided by the compose service or an external server reachable
  from the host; `scripts/up.sh` bootstraps `.env` with a generated encryption
  key on first run.
- The release image is built from the repository Dockerfile
  (`rust:1-bookworm` -> `debian:bookworm-slim`, non-root `encore` user).
