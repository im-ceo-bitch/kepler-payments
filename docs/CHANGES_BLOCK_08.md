# Block 08 change report

Cumulative repository over verified Block 07. No original files removed.

## Added (7)

- `crates/domain/src/fx.rs`
- `crates/service/src/fx.rs`
- `crates/service/src/fx_http.rs`
- `docs/CHANGES_BLOCK_08.md`
- `docs/FX.md`
- `infra/fx-integrity.sql`
- `migrations/0008_multi_currency.sql`

## Updated (18)

- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/ledger.rs`
- `crates/service/src/lib.rs`
- `crates/service/tests/foundation.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
- `docs/LEDGER.md`
- `docs/OPERATIONS.md`
- `docs/PROTOCOL.md`
- `docs/VERIFICATION.md`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`

## Decisions and boundaries

- Exact reduced rational rates and bounded i128 conversion; independent PostgreSQL exact rounding and residual checks.
- One existing Rust service and PostgreSQL schema; immutable scoped rate/clearing configuration and quote snapshots.
- Explicit FX roles and trusted verified-evidence recording, no currency order, external execution, bank balance or invented market rate.
- Two balanced journals per accounting event plus exact paired compensation, deferred pair guards and reserved namespace.
- Current currency metadata preserved; no automatic inverse, cross-rate or expired fallback.
- Existing CI workflows and Cargo.lock unchanged; no actual Cloudflare or bank deployment.

See FX.md and VERIFICATION.md for configuration, integration, upgrade and actual test results.
