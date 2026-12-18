# Changes — Block 06: Webhook & Transaction Reliability

Base: Block 05, unchanged original financial migrations.

## Decisions

- One PostgreSQL outbox queue and tenant-bound consumer role; pull/lease/ACK rather than unverified push destination.
- Durable read-only recovery jobs tied to registered claims; no automated dispatch or banking fallback.
- Sandbox-specific signature verifier and isolated process; generic adapter contract retained.
- No raw webhook body or secrets in the financial database; no change to the Ledger or booking engine.
- Backend source inspected, but separate Worker receiver not modified or deployed.
- GitHub Actions-compatible root-level cumulative archive; protected workflows/toolchain unchanged.

## Added (8)

- `crates/service/src/reliability.rs`
- `crates/service/src/reliability_http.rs`
- `crates/stripe/src/webhook.rs`
- `docs/CHANGES_BLOCK_06.md`
- `docs/RELIABILITY.md`
- `infra/reliability-integrity.sql`
- `migrations/0006_transaction_reliability.sql`
- `openapi/stripe-sandbox-webhook.yaml`

## Modified (25)

- `.env.example`
- `Cargo.lock`
- `FILES.txt`
- `README.md`
- `crates/client/src/lib.rs`
- `crates/domain/src/lib.rs`
- `crates/protocol/src/lib.rs`
- `crates/service/src/bin/admin.rs`
- `crates/service/src/bin/stripe_sandbox.rs`
- `crates/service/src/db.rs`
- `crates/service/src/http.rs`
- `crates/service/src/lib.rs`
- `crates/service/tests/foundation.rs`
- `crates/stripe/Cargo.toml`
- `crates/stripe/src/lib.rs`
- `docs/ARCHITECTURE.md`
- `docs/INTEGRATION.md`
- `docs/LIFECYCLE.md`
- `docs/OPERATIONS.md`
- `docs/PROTOCOL.md`
- `docs/STRIPE_SANDBOX.md`
- `docs/VERIFICATION.md`
- `infra/cloudflare/README.md`
- `infra/grant-runtime.sql`
- `openapi/v1.yaml`

## Removed

None. Total 76 source/config/documentation files. See FILES.txt for the complete inventory.
