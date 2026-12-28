# Encore402 Operations Runbook

Deployment, rollback and evidence verification for the paid POST /api/jobs
preflight + settle-before-compute idempotency release.

## Topology

| Service | Compose entrypoint | Host port | Role |
| --- | --- | --- | --- |
| postgres | postgres:16-alpine | 5432 | Receipts, reservations, payloads (migrations 0001-0005) |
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
# back up the deploy copy (including its local compose.override.yaml) before syncing
cp -a /root/encore402 "/root/encore402-backup-$(date -u +%Y%m%dT%H%M%SZ)"
cd /root/encore402
# keep the pre-upgrade image for reference; it embeds only migrations 0001-0004
# and cannot boot once migration 0005 is applied (see Rollback)
docker tag encore402:local encore402:pre-0005 || true
docker build -t encore402:local .
docker compose up -d
```

Migration 0004 adds `receipts.status_history JSONB NOT NULL DEFAULT '[]'`
(append-only `{status, at}` transitions). Migration 0005 backfills
`status_history` for receipts created before 0004 from their current status
and row timestamps (`pending_settle` at `created_at`, then the recorded
transitions ending in the current status at `updated_at`). Both are applied by
the seller on boot. The column is additive for queries — the previous code's
explicit column lists ignore it — but not for startup: an image built before
0004 embeds only migrations 0001-0003, and SQLx 0.8 rejects an applied
migration missing from its embedded set with `VersionMissing(4)` in
`EncoreDb::migrate` (propagated by both seller and worker at startup); an image
that embeds 0004 but not 0005 fails the same way with `VersionMissing(5)`. A
rollback image must therefore keep the previous application code but include
migrations 0004 and 0005 in its embedded set.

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

1. Build a migration-compatible rollback image: the previous application code
   plus migrations 0004 and 0005 in its embedded migration set. The migration
   files must be byte-identical so the SQLx checksums match the already-applied
   rows:

   ```bash
   git worktree add /tmp/encore402-rollback <previous-release-commit>
   cp db/migrations/0004_receipt_status_history.sql db/migrations/0005_backfill_receipt_status_history.sql /tmp/encore402-rollback/db/migrations/
   docker build -t encore402:rollback /tmp/encore402-rollback
   ```

   Do not roll back to an image built before 0004 (such as `encore402:pre-0005`):
   after migration 0004 is applied it fails at startup with `VersionMissing(4)`,
   and an image embedding only 0004 fails with `VersionMissing(5)` once 0005 is
   applied.
2. Re-tag and restart: `docker tag encore402:rollback encore402:local && docker compose up -d seller worker proxy`.
3. No DB downgrade is needed: migrations 0003, 0004 and 0005 are additive, the
   rollback image embeds 0004 and 0005 so its startup migration check passes, and
   the previous code's explicit column lists ignore `receipts.status_history`.
4. Receipts parked in `unknown_do_not_repay` are reconciled by the worker once
   the previous build is back; do not hand-edit receipts or reservations.
5. Recovery is safe to retry: `POST /api/recovery/claim` is idempotent and never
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

Fresh live POST-only evidence run (writes `evidence/post_jobs.json`; does not
overwrite the historical 20/20 file):

```bash
set -a; source /root/encore402/.env; set +a
export SELLER_URL=http://127.0.0.1:4020
export POST_ONLY=1 POST_EVIDENCE_OUT=evidence/post_jobs.json
./target/release/encore_regression
```

The dropped-settle POST case polls `GET /api/receipts/<id>` every 50 ms while
the worker recovers and records the `status_history` persisted by migration
0004 (`pending_settle -> unknown_do_not_repay -> paid_pending_execution -> paid`);
the paid case records `pending_settle -> paid_pending_execution -> paid`. The
`paid_pending_execution` transition is milliseconds long in the worker, so the
receipt's stored status history — not polling — is the authoritative proof.

Verify committed evidence against the live public Stellar Testnet RPC
(fail-closed; manifest-only invocation still works):

```bash
cargo run --locked --bin encore_verify -- --manifest evidence/manifest.json
cargo run --locked --bin encore_verify -- \
  --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json
```

The POST verifier checks both settled txs on-chain (SUCCESS, fee-bump x402
exact transfer, contract/payer/recipient/amount match, Soroban auth entry
fingerprint + nonce + intent fingerprint match), the recovery and paid status
transitions, `compute_count: 1`, and that the 422 `idempotency_key_reuse`
receipt kept the original settled tx, ledger and payload SHA-256.

## Assumptions

- PostgreSQL is provided by the compose service or an external server reachable
  from the host; `scripts/up.sh` bootstraps `.env` with a generated encryption
  key on first run.
- The release image is built from the repository Dockerfile
  (`rust:1-bookworm` -> `debian:bookworm-slim`, non-root `encore` user).

## Milestones

- 2026-12-22 10:24 WIB — [start] — POST evidence + README sync started on `feat/post-jobs-evidence` (base 551b6a4).
- 2026-12-22 10:50 WIB — [code] — migration 0004 `receipts.status_history`, regression 50ms status polling + on-chain fee-bump observation + evidence writer, `encore_verify --post-evidence` — code done, workspace fmt/clippy/test pass.
- 2026-12-22 11:02 WIB — [tests+e2e] — fresh live Testnet POST evidence 5/5 (`evidence/post_jobs.json`) and `encore_verify --manifest evidence/manifest.json --post-evidence evidence/post_jobs.json` PASSED against live public Stellar Testnet RPC — pass.
- 2026-12-22 — [code] — migration 0005 backfills legacy `receipts.status_history`; `encore_verify` pins the public Testnet RPC endpoint and anchors the concurrent-duplicate fallback to the paid/recovery expectations; regression rejects unsafe evidence output paths, malformed `status_history` entries and non-SAC settlement contracts — code done, fmt/clippy/test pass.

- 2026-12-22 13:01 WIB — [start] — UI POST parity (15 QA findings) started on feat/ui-post-parity from origin/main ae112c7 — in progress.
- 2026-12-22 13:20 WIB — [code] — UI POST parity: buyer POST /api/jobs + body_mismatch 422 scenario, seller post_evidence in manifest/MCP, landing/dashboard/docs/pitch two-mode + POST 5/5 + SPEC — code done.
- 2026-12-22 13:28 WIB — [tests+e2e] — fmt/clippy clean, workspace tests 85 passed, encore_verify manifest+post-evidence PASSED (5/5) — pass.
- 2026-12-22 13:32 WIB — [pr] — PR #20 opened ready (feat/ui-post-parity 9552921), CodeRabbit review triggered — waiting CI/review.
- 2026-12-22 13:40 WIB — [code] — review fixes: reuse ownership gate (tenant IDOR), payment_id_not_held 409 no silent recharge, retain 202 POST authorization, identity in 502s, dashboard evidence renderer scope — code done.
- 2026-12-22 14:05 WIB — [fix] — worker missing ENCORE_ENCRYPTION_KEY in compose.yaml left paid POST drop-recovery stuck at PAID_PENDING_EXECUTION (execution_enabled=false); pass same key as seller — fix ready.
- 2026-12-22 14:12 WIB — [fix] — demo 45s timeout root cause: Order A signed before twin B, 12-ledger auth window vs 10-ledger seller expiry margin left ~2 ledgers slack; A rejected 402 expires-too-soon with no receipt and UI polled 45s. Fix: sign A after B on fresh ledger + one re-sign retry, margin 10->4, UI fails fast on non-200/202 — code done.
- 2026-12-22 14:20 WIB — [chore] — rename code-review workflow to MergeVet Code Review (mergevet-review.yml, @mergevet/cli@0.2.1, MERGEVET_BASE_URL=https://mergevet.com); repo-wide grep shows no other public old-name mentions — ready.
- 2026-12-25 14:20 WIB — [evidence] — daily Stellar Evidence Verifier failed on committed manifest (ledger 6303643 tx NOT_FOUND on public Testnet RPC, retention expired); regenerated manifest (ledger 6431849) + POST evidence 5/5 (ledgers 6431869-6431874) with spike EVIDENCE_RECIPIENT pinned to live seller, encore_verify manifest+post PASSED — pass.
- 2026-12-28 15:01 WIB — [evidence] — refreshed Testnet evidence ahead of the 29 Dec deadline: regenerated manifest (ledger 6484213, tx a6db7e55da098a201a303403658aa9519ae8e2308cdc6ceae08a9871d3472513) + POST evidence 5/5 (settled ledgers 6484227-6484232) with spike EVIDENCE_RECIPIENT pinned to live seller, encore_verify manifest+post PASSED against public Testnet RPC (protocol 30) — pass.
