# Changes — Block 04 Universal API Mapping

Base: kepler-payments-block-03-lifecycle.zip. All prior files retained.

## Added

- `crates/protocol/Cargo.toml`
- `crates/protocol/src/lib.rs`
- `crates/protocol/tests/contract.rs`
- `crates/service/src/adapter_engine.rs`
- `crates/service/src/providers.rs`
- `crates/service/src/providers_http.rs`
- `docs/CHANGES_BLOCK_04.md`
- `docs/PROTOCOL.md`
- `infra/provider-integrity.sql`
- `migrations/0004_provider_registry.sql`

## Modified

- `Cargo.toml`
- `FILES.txt`
- `README.md`
- `crates/client/Cargo.toml`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/service/Cargo.toml`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/src/lifecycle.rs`
- `crates/service/tests/foundation.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
- `docs/LIFECYCLE.md`
- `docs/OPERATIONS.md`
- `docs/VERIFICATION.md`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`

## Unchanged

- `.cargo/config.toml`
- `.dockerignore`
- `.env.example`
- `.github/workflows/ci.yml`
- `.gitignore`
- `Dockerfile`
- `compose.cloudflare.yaml`
- `compose.yaml`
- `crates/client/src/bin/kepler-edge-check.rs`
- `crates/domain/Cargo.toml`
- `crates/domain/src/ledger.rs`
- `crates/domain/src/lifecycle.rs`
- `crates/service/src/auth.rs`
- `crates/service/src/config.rs`
- `crates/service/src/ledger.rs`
- `crates/service/src/ledger_http.rs`
- `crates/service/src/lifecycle_http.rs`
- `crates/service/src/main.rs`
- `docs/CHANGES_BLOCK_02.md`
- `docs/CHANGES_BLOCK_03.md`
- `docs/LEDGER.md`
- `infra/cloudflare/README.md`
- `infra/cloudflare/edge.env.example`
- `infra/ledger-integrity.sql`
- `infra/lifecycle-integrity.sql`
- `migrations/0001_foundation.sql`
- `migrations/0002_ledger.sql`
- `migrations/0003_payment_lifecycle.sql`
- `rust-toolchain.toml`

See PROTOCOL.md and VERIFICATION.md for integration, design and limitations.
