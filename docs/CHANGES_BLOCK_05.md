# Changes — Block 05 Banking & Provider Integration

Base: kepler-payments-block-04-protocol.zip (all files retained).

## Architecture decisions

- Separate vendor adapter crate and feature-gated sandbox operator: no new HTTP execution endpoint or microservice.
- Real Stripe PaymentIntent API, manual authorization/full capture/cancellation with positive read-only recovery and exact metadata/amount checks.
- Migration 0005 guarantees one account per immutable sandbox route across organizations. Runtime fails closed if the isolation guard is absent.
- Validate route-bound follow-up capabilities before queueing; Stripe partial capture is deliberately unsupported.
- Rust 1.94 and SQLx 0.9.1 with tracked Cargo.lock resolve audit findings; fixed SQL literals preserve the existing query semantics.
- Previous Rust sources formatted with rustfmt for reproducible formatting checks; old migrations are unchanged.
- Dedicated manual sandbox workflow. Default CI includes all-feature compilation/tests; default release binary excludes sandbox operator.

## Added

- `.github/workflows/stripe-sandbox.yml`
- `Cargo.lock`
- `crates/service/src/bin/stripe_sandbox.rs`
- `crates/stripe/Cargo.toml`
- `crates/stripe/src/lib.rs`
- `crates/stripe/src/tests.rs`
- `docs/CHANGES_BLOCK_05.md`
- `docs/STRIPE_SANDBOX.md`
- `migrations/0005_stripe_sandbox_isolation.sql`

## Modified

- `.env.example`
- `.github/workflows/ci.yml`
- `Cargo.toml`
- `Dockerfile`
- `FILES.txt`
- `README.md`
- `crates/client/src/bin/kepler-edge-check.rs`
- `crates/client/src/lib.rs`
- `crates/domain/src/ledger.rs`
- `crates/domain/src/lib.rs`
- `crates/domain/src/lifecycle.rs`
- `crates/protocol/src/lib.rs`
- `crates/protocol/tests/contract.rs`
- `crates/service/Cargo.toml`
- `crates/service/src/adapter_engine.rs`
- `crates/service/src/auth.rs`
- `crates/service/src/config.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/ledger.rs`
- `crates/service/src/ledger_http.rs`
- `crates/service/src/lib.rs`
- `crates/service/src/lifecycle.rs`
- `crates/service/src/lifecycle_http.rs`
- `crates/service/src/main.rs`
- `crates/service/src/providers.rs`
- `crates/service/src/providers_http.rs`
- `crates/service/tests/foundation.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
- `docs/LIFECYCLE.md`
- `docs/OPERATIONS.md`
- `docs/PROTOCOL.md`
- `docs/VERIFICATION.md`
- `infra/lifecycle-integrity.sql`
- `infra/provider-integrity.sql`
- `openapi/v1.yaml`
- `rust-toolchain.toml`

## Unchanged

- `.cargo/config.toml`
- `.dockerignore`
- `.gitignore`
- `compose.cloudflare.yaml`
- `compose.yaml`
- `crates/client/Cargo.toml`
- `crates/domain/Cargo.toml`
- `crates/protocol/Cargo.toml`
- `crates/service/src/bin/admin.rs`
- `docs/CHANGES_BLOCK_02.md`
- `docs/CHANGES_BLOCK_03.md`
- `docs/CHANGES_BLOCK_04.md`
- `docs/LEDGER.md`
- `infra/cloudflare/README.md`
- `infra/cloudflare/edge.env.example`
- `infra/grant-runtime.sql`
- `infra/ledger-integrity.sql`
- `migrations/0001_foundation.sql`
- `migrations/0002_ledger.sql`
- `migrations/0003_payment_lifecycle.sql`
- `migrations/0004_provider_registry.sql`

No removed files. Rust files outside the explicit provider, lifecycle, database guard, Ledger SQL and test changes have rustfmt-only changes. See STRIPE_SANDBOX.md, VERIFICATION.md, and OpenAPI for architecture, integration and actual test outcomes.
