# Block 03 — cumulative change inventory

Base: Block 02 Ledger ZIP. 49 files: 7 new, 16 modified, 26 unchanged, 0 removed.

## Added
- `crates/domain/src/lifecycle.rs`
- `crates/service/src/lifecycle.rs`
- `crates/service/src/lifecycle_http.rs`
- `docs/CHANGES_BLOCK_03.md`
- `docs/LIFECYCLE.md`
- `infra/lifecycle-integrity.sql`
- `migrations/0003_payment_lifecycle.sql`

## Modified
- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/src/main.rs`
- `crates/service/tests/foundation.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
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
- `Cargo.toml`
- `Dockerfile`
- `compose.cloudflare.yaml`
- `compose.yaml`
- `crates/client/Cargo.toml`
- `crates/client/src/bin/kepler-edge-check.rs`
- `crates/domain/Cargo.toml`
- `crates/domain/src/ledger.rs`
- `crates/service/Cargo.toml`
- `crates/service/src/auth.rs`
- `crates/service/src/config.rs`
- `crates/service/src/ledger.rs`
- `crates/service/src/ledger_http.rs`
- `docs/CHANGES_BLOCK_02.md`
- `docs/LEDGER.md`
- `infra/cloudflare/README.md`
- `infra/cloudflare/edge.env.example`
- `infra/ledger-integrity.sql`
- `migrations/0001_foundation.sql`
- `migrations/0002_ledger.sql`
- `rust-toolchain.toml`

See LIFECYCLE.md for design and limits; VERIFICATION.md for checks actually performed.
