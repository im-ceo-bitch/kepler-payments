# Kepler Payments / iumrah Pay

**Blocks 01–06 — Foundation + Ledger + Lifecycle + Protocol + Banking Sandbox + Reliability | 0.1.0 | sandbox build candidate**

Private Rust financial infrastructure for iumrah. Includes transactional draft payment intents,
an immutable tenant-isolated double-entry Ledger, payment lifecycle, Kepler Payment Protocol v1,
provider registry and a real Stripe API sandbox transport through a separate, feature-gated
operator, durable webhook receipts, read-only recovery jobs and leased Transactional Outbox delivery. No live money movement is enabled. The external sandbox credential test is
pending; offline tests and migrations have been run on Rust 1.94 and PostgreSQL 16.13.
A ledger journal is not payment confirmation or a bank balance.

## Contents

| Path | Purpose |
|---|---|
| `crates/domain` | Exact money, draft and ledger DTOs, roles, validation, unit/property tests |
| `crates/service` | HTTP API, auth, transaction logic, ledger, operator CLI, integration tests |
| `crates/client` | Cloudflare-protected API SDK including provider discovery |
| `crates/stripe` | Documented Stripe sandbox adapter; isolated from the default API executable |
| `crates/protocol` | Kepler Payment Protocol v1, capability contracts, normalization and adapter interfaces |
| `migrations/0001_foundation.sql` | Original Foundation migration (unchanged) |
| `migrations/0002_ledger.sql` | Three new append-only ledger tables and financial constraints |
| `migrations/0003_payment_lifecycle.sql` | Append-only lifecycle history, outbox links, roles and invariant guards |
| `migrations/0004_provider_registry.sql` | Tenant-scoped immutable provider routes and payment method bindings |
| `migrations/0006_transaction_reliability.sql` | Durable outbox leases, reconciliation jobs, webhook receipts and tenant isolation |
| `docs/RELIABILITY.md` | Webhook, recovery and kepler-backend consumer integration/runbook |
| `openapi/stripe-sandbox-webhook.yaml` | Separate sandbox listener contract |
| `infra/reliability-integrity.sql` | Read-only outbox and recovery consistency audit |
| `migrations/0005_stripe_sandbox_isolation.sql` | Unique sandbox merchant account binding and environment guard |
| `docs/STRIPE_SANDBOX.md` | Official API sources, setup, mapping, operations, limitations |
| `Cargo.lock` | Resolved Rust 1.94–compatible dependency versions |
| `infra/provider-integrity.sql` | Read-only provider binding audit |
| `docs/PROTOCOL.md` | Protocol contract, registry, safe adapter bridge and upgrade guide |
| `infra/lifecycle-integrity.sql` | Independent read-only lifecycle consistency audit |
| `docs/LIFECYCLE.md` | State machine, executor boundary, migration and integration |
| `infra/grant-runtime.sql` | Separate least-privilege runtime grants |
| `infra/ledger-integrity.sql` | Independent read-only ledger consistency audit |
| `openapi/v1.yaml` | Versioned contract: 17 paths, 19 operations |
| `Dockerfile`, `compose.yaml`, `compose.cloudflare.yaml` | Service image, local DB and isolated Cloudflare ingress |
| `.github/workflows/ci.yml` | Tests, dependency audit, container build, gated release candidate publication |
| `docs/LEDGER.md` | Ledger design, posting semantics, account chart, integration, migration and rollback |
| `docs/ARCHITECTURE.md` | Original Foundation design decisions with Ledger extension |
| `docs/OPERATIONS.md` | Bootstrap, credentials, release and recovery runbook |
| `docs/INTEGRATION.md` | Proposed backend integration, pending validation |
| `docs/VERIFICATION.md` | Historical and current verification status |
| `FILES.txt`, `docs/CHANGES_BLOCK_02.md`, `docs/CHANGES_BLOCK_03.md` | Complete inventory and change report |

Start with [Operations](docs/OPERATIONS.md) and [Ledger](docs/LEDGER.md). Import the included `Cargo.lock` into Git, run `cargo fmt --all -- --check`, then run all CI checks on a disposable `*_test` PostgreSQL database with `KEPLER_ENV=test`. See the current Block 06 section in [VERIFICATION](docs/VERIFICATION.md) for actual results. Do not deploy until external integration, security and image checks succeed.

The Cloudflare client now includes lifecycle commands and reads with dedicated credentials; Ledger HTTP endpoints require separate ledger roles. See [activation guide](infra/cloudflare/README.md). No real Cloudflare account, D1 or backend changes have been made. Ledger data stays in its own PostgreSQL database. No public bank execution endpoint or simulated successful production payments exist.

## Block 04 — Universal API Mapping

Provider registry, mapping tables and the internal registered adapter bridge are implemented in source. No live adapter or dispatch worker is linked to the server. Read [Protocol](docs/PROTOCOL.md) before registering a route. The Block 04 SDK context capability must be deployed with the service. See [Block 04 changes](docs/CHANGES_BLOCK_04.md).


## Block 05 — Banking & Provider Integration

The optional Stripe sandbox operator implements manual authorization, full capture, cancellation and
read-only operation lookup against documented Stripe endpoints. It is not included in the default
production image. Read [Stripe sandbox integration](docs/STRIPE_SANDBOX.md) and
[Block 05 changes](docs/CHANGES_BLOCK_05.md). Migration 0005 must be applied before using the new
service version. Block 06 has not been started.
