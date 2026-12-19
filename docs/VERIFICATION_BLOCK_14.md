# Block 14 verification

Executed in current environment:
- Reconstructed Block 13 by overlaying stored stages 09–13.
- TOML and YAML parse checks passed.
- 1170 local OpenAPI references resolve; 133 schema definitions pass JSON Schema metaschema validation.
- 71 routes, 79 operations; all previous 66 routes and 73 operations unchanged except new 429 response.
- 32 service roles consistent across Rust, SQL constraint and OpenAPI.
- All 13 historical migrations and Cargo.lock byte-identical.
- No removed files, 8 new, 14 changed; full repo 135 files.

NOT RUN: cargo fmt, compilation, unit/integration tests, Clippy, SQL migration, independent SQL audit, release build, dependency audit, Docker build, live provider checks. Toolchain and PostgreSQL unavailable, DNS installation attempt failed. Do not treat this as a tested production release. New Rust tests and migration must pass CI before deployment.

## New files
- `crates/protocol/src/risk.rs`
- `crates/service/src/risk.rs`
- `crates/service/src/risk_http.rs`
- `docs/CHANGES_BLOCK_14.md`
- `docs/SECURITY_RISK_RECONCILIATION.md`
- `docs/VERIFICATION_BLOCK_14.md`
- `infra/risk-integrity.sql`
- `migrations/0014_security_risk_reconciliation.sql`

## Changed files
- `.github/workflows/ci.yml`
- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/protocol/src/lib.rs`
- `crates/service/src/auth.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/tests/foundation.rs`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`
