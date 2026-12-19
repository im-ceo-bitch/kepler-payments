# Kepler Payments / iumrah Pay

**Blocks 01–18 — 0.1.0 | banking validation candidate; staging activation pending**

Private Rust financial infrastructure for iumrah. Includes transactional draft payment intents,
an immutable tenant-isolated double-entry Ledger, payment lifecycle, Kepler Payment Protocol v1,
provider registry and a real Stripe API sandbox transport through a separate, feature-gated
operator, durable webhook receipts, read-only recovery jobs and leased Transactional Outbox delivery, and explainable payment routing with safe pre-claim fallback, immutable FX rates/quotes and atomic paired multi-currency accounting, split obligations and fenced partner settlement records, and immutable travel contracts, exact staged payments and service/component reconciliation, plus immutable refund/dispute cases, return capacity and compensating journals, managed merchant admission, partner access, versioned policies, financial reporting and a durable partner event feed. No live money movement is enabled. The external sandbox credential test is
pending; Block 18 extends the local Rust/PostgreSQL test, migration, upgrade and restore suite. See [current verification](docs/VERIFICATION_BLOCK_18.md). GitHub CI, container and external staging checks remain required.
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
| `migrations/0008_multi_currency.sql` | Versioned FX rates, exact quotes, clearing configuration, paired conversion and correction records |
| `migrations/0009_partner_settlement.sql` | Immutable split plans, funding, adjustments, release, batches, audit and outbox |
| `migrations/0010_travel_payment.sql` | Travel contracts, attempts, reductions, service reports, guards and outbox |
| `migrations/0011_refund_dispute.sql` | Independent refund/dispute cases and compensation |
| `migrations/0012_merchant_partner.sql` | Organization records, credential scope, admission and partner notices |
| `docs/MERCHANTS.md` | Onboarding, policy, roles, reports, webhook integration |
| `infra/merchant-integrity.sql` | Organization and partner projection integrity audit |
| `docs/TRAVEL.md` | Travel schedule and backend integration |
| `infra/travel-integrity.sql` | Independent travel accounting verification |
| `docs/SETTLEMENT.md` | Partner settlement contract and workflow |
| `infra/settlement-integrity.sql` | Independent settlement audit |
| `docs/FX.md` | FX calculation, permissions, accounting and integration |
| `infra/fx-integrity.sql` | Independent multi-currency accounting audit |
| `migrations/0007_smart_routing.sql` | Immutable policies, health, route decisions, measurement history and decision-bound dispatch |
| `docs/ROUTING.md` | Smart routing architecture and operator/backend integration |
| `infra/routing-integrity.sql` | Independent routing audit |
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
| `openapi/v1.yaml` | Versioned contract: 72 paths, 80 operations |
| `Dockerfile`, `compose.yaml`, `compose.cloudflare.yaml` | Service image, local DB and isolated Cloudflare ingress |
| `.github/workflows/ci.yml` | Tests, dependency audit, container build, gated release candidate publication |
| `docs/LEDGER.md` | Ledger design, posting semantics, account chart, integration, migration and rollback |
| `docs/ARCHITECTURE.md` | Original Foundation design decisions with Ledger extension |
| `docs/OPERATIONS.md` | Bootstrap, credentials, release and recovery runbook |
| `docs/INTEGRATION.md` | Backend integration architecture and activation boundaries |
| `docs/VERIFICATION.md` | Historical and current verification status |
| `FILES.txt`, `docs/CHANGES_BLOCK_02.md`, `docs/CHANGES_BLOCK_03.md` | Complete inventory and change report |

Start with [Operations](docs/OPERATIONS.md) and [Ledger](docs/LEDGER.md). Import the included `Cargo.lock` into Git, run `cargo fmt --all -- --check`, then run `cargo test --workspace --locked --all-targets --all-features -- --test-threads=4` and the remaining CI checks on a disposable `*_test` PostgreSQL database with `KEPLER_ENV=test`. See [Block 18 verification](docs/VERIFICATION_BLOCK_18.md) for current actual results. Earlier verification reports are historical. Do not deploy until external integration, security and image checks succeed.

The Cloudflare client now includes lifecycle commands and reads with dedicated credentials; Ledger HTTP endpoints require separate ledger roles. See [activation guide](infra/cloudflare/README.md). No live Cloudflare account or database has been changed. Block 17 includes a separate, source-level backend update. Ledger data stays in its own PostgreSQL database. No public bank execution endpoint or simulated successful production payments exist.

## Block 04 — Universal API Mapping

Provider registry, mapping tables and the internal registered adapter bridge are implemented in source. No live adapter or dispatch worker is linked to the server. Read [Protocol](docs/PROTOCOL.md) before registering a route. The Block 04 SDK context capability must be deployed with the service. See [Block 04 changes](docs/CHANGES_BLOCK_04.md).


## Block 05 — Banking & Provider Integration

The optional Stripe sandbox operator implements manual authorization, full capture, cancellation and
read-only operation lookup against documented Stripe endpoints. It is not included in the default
production image. Read [Stripe sandbox integration](docs/STRIPE_SANDBOX.md) and
[Block 05 changes](docs/CHANGES_BLOCK_05.md). Migration 0005 must be applied before using the new
service version. Later blocks add reliability and routing.

## Block 07 — Smart Payment Routing

Read [Routing](docs/ROUTING.md) before dispatching an authorization. A new route requires an explicit policy, fresh health and a persisted current decision. Fallback is allowed only before the unique claim. No real bank fees or live connections are implied. See [Block 07 changes](docs/CHANGES_BLOCK_07.md).

## Block 08 — Multi-Currency Financial Engine

See [FX](docs/FX.md) for exact rational rates, quote expiry, rounding residuals, tenant-scoped permissions and the atomic two-currency journal contract. No actual FX execution is linked. See [Block 08 changes](docs/CHANGES_BLOCK_08.md).

## Block 09 — Partner Settlement Engine

See [Settlement](docs/SETTLEMENT.md) for split allocation from confirmed captures, liabilities, adjustments, due dates, checker release, batch reservations and evidence-based journal confirmation. No external payout execution or automatic FX is linked. Review [Block 09 changes](docs/CHANGES_BLOCK_09.md).

## Block 11 — Refund & Dispute Engine

Read [Refunds](docs/REFUNDS.md) for independent cases, maker/checker claims, exact original-capture attribution, synchronized return and settlement capacity, verified external evidence and compensating journals. This block records evidence; it does not dispatch refunds to a provider. See [Block 11 changes](docs/CHANGES_BLOCK_11.md).

## Block 12 — Merchant & Partner API

Read [Merchants](docs/MERCHANTS.md) for approved onboarding, immutable merchant policy, exact admission limits, pinned settlement terms, scoped partner keys, obligation reports, durable notifications and Rust webhook signing. No external KYB service or HTTP callback sender is connected. See [Block 12 changes](docs/CHANGES_BLOCK_12.md).

## Block 13 — Checkout & Financial Intelligence

Private checkout sessions and per-currency financial summary source are included.
See [Checkout & Intelligence](docs/CHECKOUT_INTELLIGENCE.md) and the current
[verification report](docs/VERIFICATION.md). Apply migration 0013 and runtime grants.
This update has not been compiled or executed against PostgreSQL in the available
environment. Do not deploy before all original CI gates pass. No hosted provider
checkout page, card-data collection or real bank execution is introduced.

## Block 14 — Security, Risk & Reconciliation
See [security, risk and reconciliation](docs/SECURITY_RISK_RECONCILIATION.md) for deployment, risk policies, reviews, normalized capture reconciliation and authenticated rate budgets. Apply migration 0014 and runtime grants. Incremental update over Block 13; new code requires full CI verification before deployment.

## Block 15 — Production Readiness

See [Production readiness](docs/PRODUCTION_READINESS.md) and [Block 15 verification](docs/VERIFICATION_BLOCK_15.md). The final update hardens startup, turns independent financial audits into mandatory failure gates, separates the administration image, and adds CI restore and restart drills and a bounded concurrency scenario. No new migration or API contract is required. The existing 14 migrations and 79 API operations are unchanged. **This is not production approval.** No new Rust, PostgreSQL, Docker or external banking test has been executed in the Block 15 authoring environment. Run both mandatory CI jobs and review the remaining external requirements before release.

## Block 17 — Kepler Backend Integration

Corrects the v1 typed Outbox to deliver all six already-published event families,
including settlement, travel, refund and dispute. See [Block 17 integration](docs/BACKEND_INTEGRATION_17.md) and [verification](docs/VERIFICATION_BLOCK_17.md).
Apply the independent backend companion archive only to its hash-matched
Stage 06 snapshot. No new PostgreSQL migration and no production activation.

## Block 18 — Banking Activation & End-to-End Payment Validation

Read [banking activation](docs/BANKING_ACTIVATION_18.md) and [verification](docs/VERIFICATION_BLOCK_18.md). New capture-evidence discovery and existing atomic allocation share a strict registered-capture predicate. Read-only sandbox preflight and shared local/actual provider travel scenario. External credentials and staging activation remain pending. No new PostgreSQL migration or backend source change.
