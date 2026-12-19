# Block 15 incremental update over Block 14

The final planned block adds production-readiness **engineering gates**, not authorization for financial production. See `PRODUCTION_READINESS.md` and `VERIFICATION_BLOCK_15.md`.

- Existing 14 migrations are unchanged; no new migration required for this block.
- Existing API and SDK contract unchanged: 71 routes / 79 operations.
- Effective privilege, view and core-trigger startup checks; isolated admin container and local Rust readiness probe.
- Hard-fail SQL assertions, mandatory all-module audit, synthetic concurrency scenario, CI backup/restore and container restart/replay tests, tested-image-only candidate release.
- Independent formatting gate and correction artifact on failure; strict lint, tests, security audit and build remain required.
- Deployment and operational checklist, unresolved external dependencies and limitations.

## File inventory

8 new, 14 changed, 143 total.

### New

- `crates/service/src/bin/kepler-payments-health.rs`
- `docs/CHANGES_BLOCK_15.md`
- `docs/PRODUCTION_READINESS.md`
- `docs/VERIFICATION_BLOCK_15.md`
- `infra/ci/container-smoke.sh`
- `infra/ci/restore-drill.sh`
- `infra/ci/snapshot.sql`
- `infra/verify-integrity.sql`

### Changed

- `.github/workflows/ci.yml`
- `Dockerfile`
- `FILES.txt`
- `README.md`
- `crates/service/src/db.rs`
- `crates/service/tests/foundation.rs`
- `docs/OPERATIONS.md`
- `infra/fx-integrity.sql`
- `infra/ledger-integrity.sql`
- `infra/lifecycle-integrity.sql`
- `infra/provider-integrity.sql`
- `infra/reliability-integrity.sql`
- `infra/routing-integrity.sql`
- `infra/settlement-integrity.sql`
