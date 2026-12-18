# Block 07 change report

Cumulative repository over verified Block 06. No original files removed.

## Added (7)

- `crates/protocol/src/routing.rs`
- `crates/service/src/routing.rs`
- `crates/service/src/routing_http.rs`
- `docs/CHANGES_BLOCK_07.md`
- `docs/ROUTING.md`
- `infra/routing-integrity.sql`
- `migrations/0007_smart_routing.sql`

## Updated (23)

- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/protocol/src/lib.rs`
- `crates/service/src/adapter_engine.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/bin/stripe_sandbox.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/src/lifecycle.rs`
- `crates/service/src/providers.rs`
- `crates/service/src/reliability.rs`
- `crates/service/tests/foundation.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
- `docs/OPERATIONS.md`
- `docs/PROTOCOL.md`
- `docs/STRIPE_SANDBOX.md`
- `docs/VERIFICATION.md`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`

## Decisions and boundaries

- One existing Rust service and PostgreSQL schema, no separate routing microservice.
- Deterministic integer scoring and hard eligibility gates; no fabricated fee schedules or provider APIs.
- Immutable versioned policy, health and plans; original unique dispatch claim remains the only execution boundary.
- Separate trusted owner configuration, tenant/RBAC API and SDK.
- Fallback before claim only; existing provider binding and recovery retained.
- Existing workflows and Cargo.lock unchanged; no actual cloud deployment.

See ROUTING.md and VERIFICATION.md for configuration, integration, upgrade and real test results.
