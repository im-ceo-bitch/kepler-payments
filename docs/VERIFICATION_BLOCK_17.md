# Block 17 — executed verification

Source baseline: reconstructed exact Block 16 on top of the Block 09 archive.
Backend companion: supplied Stage 06 snapshot, not a checked-out live main
branch. See BACKEND_INTEGRATION_17.md for source hashes.

## Payments runtime

Executed Rust 1.94.0, locked dependencies, actual local PostgreSQL 16.2
in disposable test databases (kepler_test, kepler_upgrade_test,
kepler_restore_test). No real customer data or funds.

| Check | Observed result |
| --- | --- |
| cargo fmt --all -- --check | Pass |
| cargo clippy --offline --workspace --all-targets --all-features --locked -- -D warnings | Pass |
| All 14 SQLx migrations and runtime grants on fresh database | Pass |
| cargo test --offline --workspace --locked --all-targets --all-features -- --test-threads=4 | 82 passed, 0 failed, 2 ignored |
| Block 12 to current migration test (explicitly invoked ignored test) | 1 passed |
| Checkout, risk, and capture reconciliation on upgraded database | 3 passed |
| Independent infra/verify-integrity.sql | Pass: fresh, upgraded before/after extra tests, restored |
| Actual logical pg_dump/pg_restore drill, data SHA-256 equality and re-grants | Pass |
| OpenAPI v1 | 71 paths, 79 operations, 133 schemas verified, 1170 local references resolved |

One ignored test remains unexecuted: Stripe external sandbox; credentials,
account and access were not supplied. The other ignored test (migration
rehearsal) ran separately as shown. Repeated tests are not counted as new unique
tests. The previous report precision failure was diagnosed, corrected by
rejecting non-microsecond boundaries, and the full sequence rerun on fresh
test databases. Existing ledger/lifecycle/risk audit assertions were not
weakened. No migration content was modified.

## Backend companion

Rust 1.92.0; locked offline workspace build on native and WASM target.
- cargo check --target wasm32-unknown-unknown --locked --offline: pass.
- cargo test --offline --locked --workspace: 97 passed, 0 failed, 0 ignored;
  includes 12 new bridge tests with real SQLite and concurrent writers.
- Both native and WASM Clippy commands (same as existing quality gate) completed;
  existing unrelated warnings remain. Payments strict Clippy is clean.
- Existing preview/release preflight and source check: pass (121 route fixtures,
  484 static comparisons). 350 existing Python/SQLite tests passed, plus
  fixture seed verification. These scripts are test tooling only.
- Shared outbox fixture file is byte-identical across both repositories.
- New backend API: 2 paths, 2 operations, 17 inline schemas checked.
- D1 migration exercised on local SQLite with real existing bookings SQL.
  This is a local engine test, not a deployed Cloudflare D1 test.

## Release gates not executed

Docker build and live container restart smoke, dependency security advisory
scan, full Wrangler bundle and remote Cloudflare Access/D1/cron smoke, real
Stripe/bank sandbox, load test beyond local concurrency tests, external audit,
and actual GitHub CI. No production credentials or connection were used.
Do not enable a real payment path or assert regulatory compliance. The staging
bridge is disabled by default and the old preview remains non-production.
