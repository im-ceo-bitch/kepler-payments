# Block 13 incremental update

Base: reconstruct the Block 12 source tree by overlaying the Block 10, 11 and 12
incremental archives onto the cumulative Block 09 archive. Apply this ZIP at
repository root after those updates. Files absent from this archive are unchanged.
No file deletion, dependency update or change to existing migrations is intended.

Implemented source: immutable checkout sessions, role-separated private REST and
SDK contracts, live configuration-based method preview through existing routing
logic, tenant-scoped exact financial summary, SQL guards and audit, and tests.
This is the internal checkout control plane; real provider checkout forms,
production tokenization, externally confirmed execution and backend integration
remain separate. See CHECKOUT_INTELLIGENCE.md and VERIFICATION.md.

## New files

- `crates/protocol/src/checkout.rs`
- `crates/service/src/checkout.rs`
- `crates/service/src/checkout_http.rs`
- `crates/service/src/intelligence.rs`
- `docs/CHANGES_BLOCK_13.md`
- `docs/CHECKOUT_INTELLIGENCE.md`
- `infra/checkout-integrity.sql`
- `migrations/0013_checkout_intelligence.sql`

## Modified files

- `.github/workflows/ci.yml`
- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/protocol/src/lib.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/src/routing.rs`
- `crates/service/tests/foundation.rs`
- `docs/INTEGRATION.md`
- `docs/VERIFICATION.md`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`
