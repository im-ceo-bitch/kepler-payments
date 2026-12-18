# Block 02 change inventory

Base: exact contents of kepler-payments-block-01-cloudflare.zip. No source files removed. Original migration 0001 SHA-256: `e6d5f7e6d0a6a245d3170aeefbb017c623f5989dbe0816b16758ad67e95e955f`.

## Added (7)
- `crates/domain/src/ledger.rs`
- `crates/service/src/ledger.rs`
- `crates/service/src/ledger_http.rs`
- `docs/CHANGES_BLOCK_02.md`
- `docs/LEDGER.md`
- `infra/ledger-integrity.sql`
- `migrations/0002_ledger.sql`

## Modified (16)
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

## Unchanged (19)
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
- `crates/service/Cargo.toml`
- `crates/service/src/auth.rs`
- `crates/service/src/config.rs`
- `infra/cloudflare/README.md`
- `infra/cloudflare/edge.env.example`
- `migrations/0001_foundation.sql`
- `rust-toolchain.toml`
