# Block 17 — incremental file inventory

No deletions. Existing PostgreSQL migrations and Cargo.lock unchanged.
The source files formatted from earlier stages retain their logic except
for the explicit Outbox and reconciliation corrections and tests.
See BACKEND_INTEGRATION_17.md and VERIFICATION_BLOCK_17.md.

| Path | Status |
| --- | --- |
| `FILES.txt` | Modified |
| `README.md` | Modified |
| `crates/client/src/lib.rs` | Modified |
| `crates/protocol/src/checkout.rs` | Modified |
| `crates/protocol/src/lib.rs` | Modified |
| `crates/protocol/src/risk.rs` | Modified |
| `crates/protocol/tests/fixtures/outbox-v1.json` | Added |
| `crates/protocol/tests/outbox_v1.rs` | Added |
| `crates/service/src/auth.rs` | Modified |
| `crates/service/src/bin/kepler-payments-health.rs` | Modified |
| `crates/service/src/checkout.rs` | Modified |
| `crates/service/src/checkout_http.rs` | Modified |
| `crates/service/src/db.rs` | Modified |
| `crates/service/src/http.rs` | Modified |
| `crates/service/src/intelligence.rs` | Modified |
| `crates/service/src/risk.rs` | Modified |
| `crates/service/src/risk_http.rs` | Modified |
| `crates/service/src/routing.rs` | Modified |
| `crates/service/tests/foundation.rs` | Modified |
| `crates/service/tests/upgrade.rs` | Modified |
| `docs/BACKEND_INTEGRATION_17.md` | Added |
| `docs/CHANGES_BLOCK_17.md` | Added |
| `docs/INTEGRATION.md` | Modified |
| `docs/RELIABILITY.md` | Modified |
| `docs/SECURITY_RISK_RECONCILIATION.md` | Modified |
| `docs/VERIFICATION.md` | Modified |
| `docs/VERIFICATION_BLOCK_17.md` | Added |
| `openapi/v1.yaml` | Modified |
