# Block 10 — Travel Payment Engine (incremental update)

Base: `payments-stage-09-settlement.zip` SHA-256
`86d68aaeb5e436a9bf55b261b058ac1ff1f18288ababd2642ef853643212aeed`.
This archive is an overlay, not a standalone repository: extract directly over
the root of the already installed Block 09. Preserve hidden files and relative paths.
No file deletions. Do not overwrite local custom modifications without review.
Do not delete the previous migrations. No changes to kepler-backend or mobile apps.
Source files use Rust, exact integer amounts, PostgreSQL transactional constraints
and immutable history. New dependency count: zero, Cargo.lock unchanged.

## Added (7)
- `crates/domain/src/travel.rs`: typed quote and schedule contracts, exact validation, frozen split and unit/property tests.
- `crates/service/src/travel.rs`: transaction boundary and temporal financial views.
- `crates/service/src/travel_http.rs`: six authenticated versioned endpoints.
- `migrations/0010_travel_payment.sql`: immutable records, tenant isolation, guards, financial positions and outbox delivery.
- `infra/travel-integrity.sql`: independent SQL audit.
- `docs/TRAVEL.md`: domain/integration/rollout specification.
- `docs/CHANGES_BLOCK_10.md`: present change report.

## Modified (16)
- `.github/workflows/ci.yml`: travel integrity check in CI.
- `README.md`, `FILES.txt`: current scope and full tree inventory (inventory is not ZIP contents).
- `crates/client/src/lib.rs`: typed client, role and response checks, bounded travel response parsing.
- `crates/domain/src/lib.rs`: domain module, travel roles and capabilities.
- `crates/service/src/bin/admin.rs`: CLI role help.
- `crates/service/src/db.rs`: reusable draft insert and runtime guard verification.
- `crates/service/src/http.rs`, `crates/service/src/lib.rs`: HTTP route and module registration.
- `crates/service/src/lifecycle.rs`: report database-enforced state conflicts as HTTP 409.
- `crates/service/tests/foundation.rs`: end-to-end DB-backed travel contract test and concurrency, paid cancellation, isolation, deadline checks.
- `infra/grant-runtime.sql`: minimal travel runtime permissions.
- `openapi/v1.yaml`: six operations, strict models, role declarations, outbox payload type.
- `docs/INTEGRATION.md`, `docs/OPERATIONS.md`, `docs/VERIFICATION.md`: workflow, migration and actual verification.

After extraction, follow docs/TRAVEL.md, then run CI and migrate only in an authorized
environment. No live bank integration, actual refunds, payout execution, provider
credentials, production deployment or compliance certification. Block 11 is not
started. Refund credits intentionally block reissuance until independently confirmed
refund and accounting compensation are implemented.
