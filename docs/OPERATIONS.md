# Local and deployment runbook

## Bootstrap
Install Rust 1.94.0, PostgreSQL client 16+, and Docker with Compose if using local DB. Block 05 includes a generated Cargo.lock. Commit it as supplied; review the dependency audit, and use `--locked` for all builds and releases. CI requires the tracked lockfile and checks source formatting without rewriting files. Do not deploy until CI is green.

```sh
cargo generate-lockfile
cargo fmt --all
export KEPLER_ENV=local
export LOCAL_POSTGRES_PASSWORD="$(openssl rand -hex 24)"
docker compose up -d --wait
PGPASSWORD="$LOCAL_POSTGRES_PASSWORD" psql -h 127.0.0.1 -U postgres -d kepler
```

In psql (choose different high-entropy passwords; do not save them in source):

```sql
CREATE ROLE kepler_owner LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
CREATE ROLE kepler_runtime LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
\password kepler_owner
\password kepler_runtime
ALTER DATABASE kepler OWNER TO kepler_owner;
REVOKE CONNECT ON DATABASE kepler FROM PUBLIC;
GRANT CONNECT ON DATABASE kepler TO kepler_owner, kepler_runtime;
\q
```

Set `ADMIN_DATABASE_URL` and `DATABASE_URL` privately, or set their `_FILE` variants instead. URLs must contain properly escaped passwords. Owner URL is never supplied to the API process. For local examples, the database is `kepler` on `127.0.0.1:5432`. In production use a secrets manager / mounted file and distinct roles, separate DB, TLS CA and private network. No production passwords in GitHub workflows.

```sh
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- migrate
psql "$ADMIN_DATABASE_URL" -v runtime_role=kepler_runtime -f infra/grant-runtime.sql
# Use the actual stable organization identifier from backend, not a random ID in production.
TENANT=11111111-1111-4111-8111-111111111111
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- tenant-create "$TENANT"
# Secret printed once to stdout. Save directly to secret manager; do not expose stdout in CI.
TOKEN=$(cargo run --quiet --locked -p kepler-payments-service --bin kepler-payments-admin -- credential-issue "$TENANT" intent_writer 30)
# In a separate shell with DATABASE_URL only, run API:
cargo run --locked -p kepler-payments-service --bin kepler-payments
```

With the API running, local test request (not a payment):

```sh
curl -fsS http://127.0.0.1:8080/health/ready
curl -fsS http://127.0.0.1:8080/v1/payment-intents \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: local-draft-001' \
  -d '{"booking_id":"22222222-2222-4222-8222-222222222222","money":{"amount_minor":"150000","currency":"USD"}}'
```

Repeat identical request to verify same ID and 200 replay. Do not use a test credential in production. Rotate by issuing a new credential, swapping the backend secret, verifying, and revoking old credential by its UUID (`credential-revoke UUID`). Use `cargo test --workspace --locked --all-targets --all-features -- --test-threads=4` against a dedicated disposable database named with suffix `_test`, with `KEPLER_ENV=test` and the same roles/grants. Tests persist fixtures; never point tests at a live DB. Test and local environment databases must not be reachable from production.

## Release gate
- CI: Rust compile/lint, migrations, PostgreSQL integration tests, dependency audit, release build, Docker build. CI checks committed formatting independently; on failure it offers a correction patch but still blocks release. Tag `v...` only after reviewing and committing lockfile and verifying checks. Tag workflow publishes a GHCR release candidate, not a production deployment. Pin third-party action SHAs and base-image digests in the target repository before production.
- Deploy exact reviewed digest, not mutable tag. Set `KEPLER_ENV=production` or `staging`; set TLS CA for internal database if applicable. Bind private network only and expose via authenticated HTTPS reverse proxy with rate limits, connection/body/time limits. Runtime container non-root; use read-only filesystem, drop capabilities, set resource limits. Keep admin binary offline and isolated; no migration credentials on API.
- Apply migrations with a separate job/identity before rolling update. Reapply explicit grants for new tables only after review. Verify backup, restore in isolated environment, role/RLS checks, migration dry-run, readiness, and staged smoke tests. A successful image build is not authorization to move money.
- PostgreSQL backup via authorized operations `pg_dump --format=custom` and restore via `pg_restore` into isolated instance; preserve database roles/grants separately; encrypt backups and restrict access. Validate record counts, FK constraints, audit/outbox consistency and restore runtime grants. No recovery test has been executed in the authoring environment. Configure PITR and retention with managed DB; RPO/RTO depend on infrastructure.
- Roll back application by previous verified image digest only when schema is backwards compatible; avoid destructive down migrations. If schema incompatible, stop writes, reconcile and restore/forward-fix according to incident runbook. Never restore over active production without reconciliation.

## Block 02 upgrade

Follow the additive migration and rollout checklist in [LEDGER.md](LEDGER.md). `grant-runtime.sql` now assumes migrations 0001 and 0002 are applied. Keep ledger_writer credentials separate and restrict them to trusted accounting services. Run independent `infra/ledger-integrity.sql` after restored database verification; never remove accounting history for a rollback.

## Block 03 migration and operation

Apply all migrations with the owner CLI, rerun the runtime grants and run `infra/lifecycle-integrity.sql` after testing. No worker or real bank adapter is configured. Do not treat payment command acceptance as financial success. See [LIFECYCLE.md](LIFECYCLE.md) for rollback and role separation.


## Block 04 update

Apply 0004 and rerun runtime grants before deploying Block 04. Use the offline admin CLI for provider register/disable; no routes are seeded. See [PROTOCOL.md](PROTOCOL.md).


## Block 05 update

Apply 0005 before starting the new service, then reapply the runtime grants. The migration adds
a unique account index and sandbox-route identity check; startup verifies their presence.
No additional database access is granted. If migration detects duplicate existing account
bindings, stop and investigate; do not erase financial history. Use separate sandbox
database, credentials and deployment. See [Stripe sandbox operations](STRIPE_SANDBOX.md).

## Upgrade to Block 06

See [RELIABILITY.md](RELIABILITY.md) for migration 0006, outbox consumer provisioning, sandbox listener isolation, recovery and monitoring. Stop old writers, migrate as owner, reapply runtime grants and verify runtime guard. Do not run destructive rollback or repeat financial commands.

## Upgrade to Block 07

Stop old writers, migrate through 0007, reapply least-privilege grants, check readiness and run routing-integrity.sql. Publish scoped policies and verified health; no policy or stale health means no authorization dispatch. Do not downgrade executors to bypass routing. See [ROUTING.md](ROUTING.md).

## Upgrade to Block 08

Back up the financial schema; stop old writers; preflight reserved journal namespace; apply 0008 and runtime grants; run all integrity audits including fx-integrity.sql. Configure dedicated clearing accounts and actual verified directional rates before using quotes. Issue distinct fx_reader, fx_quoter and fx_poster roles, never use owner credentials in backend. No destructive rollback of paired journals. See [FX.md](FX.md).

## Upgrade to Block 09

Stop writers, verify backup, ensure existing consumers accept the new settlement
outbox type, apply 0009 with owner and reapply runtime grants. Run previous and new
integrity checks, verify readiness, provision narrowly scoped roles and configure
reviewed receivable/liability/disbursement accounts. No historical backfill or
bank payout executor. See [SETTLEMENT.md](SETTLEMENT.md).

## Block 10 travel activation

See [TRAVEL.md](TRAVEL.md). Apply migration 0010 and runtime grants, issue separate travel_reader/travel_operator credentials, and verify travel-integrity.sql on a staging copy before enabling managed bookings. Existing booking intents must not be imported using fresh IDs. Pause writers for outbox migration and benchmark lock duration; do not roll back by dropping history.

## Block 11 — return activation

Pause writers and workers, verify backup/restore, apply 0011 as migration owner, refresh runtime grants, run infra/refund-integrity.sql and all existing financial audits. Update SDK and outbox consumers before enabling admission. See [REFUNDS.md](REFUNDS.md); no provider refund execution is linked.

## Block 12 — controlled merchant rollout

Pause writers, backup/restore, migrate 0012, refresh runtime grants, run merchant-integrity.sql and prior audits. Use the separate partner-credential-issue command after verified approval; rotate by issuing then revoking. Existing tenants are legacy/internal. No automatic external sender is enabled.

## Block 15 — release candidate operations

No new migration. Preserve the 14 historical migrations and apply any missing migrations through the owner CLI. Run `psql -X "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -f infra/verify-integrity.sql` on a quiescent, approved full-visibility staging copy. The older SELECT-only audit scripts now fail on invariant violations; summary counts are not failure conditions. The API runtime image no longer contains the admin binary. Build the separately controlled administrative target via `docker build --target admin -t kepler-payments-admin:reviewed .`; do not make it a public service. The default runtime image contains a local readiness probe and the non-root API only. See [Production readiness](PRODUCTION_READINESS.md) for exact gates and incident procedure. No automatic deployment or real money movement is enabled.


## Block 16 startup compatibility gate

Before replacing a runtime image, stop the old writers, run the reviewed owner
migration procedure and reapply `infra/grant-runtime.sql`. The runtime must have
SELECT only on `public._sqlx_migrations`; no database/schema ownership or CREATE
privilege on the database or public/finance schemas is permitted. Startup rejects
wrong, missing, extra, dirty or altered migration checksums. Readiness checks
migration metadata at each probe (liveness remains a process check). A readiness
failure is not an automatic financial write fence for an already running process:
remove it from service and stop writers, then investigate using the recovery plan.
Never edit production migration history to force startup. See STABILIZATION.md.
