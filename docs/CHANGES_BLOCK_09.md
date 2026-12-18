# Block 09 change report

Cumulative repository over verified Block 08. No original file removed.
Previous migrations 0001–0008, dependency lockfile, Stripe sandbox workflow and
deployment configuration are byte-identical. CI test-case scheduling is bounded
to keep the disposable PostgreSQL service within its default connection limit.

## Added (7)

- crates/domain/src/settlement.rs
- crates/service/src/settlement.rs
- crates/service/src/settlement_http.rs
- docs/CHANGES_BLOCK_09.md
- docs/SETTLEMENT.md
- infra/settlement-integrity.sql
- migrations/0009_partner_settlement.sql

## Updated (18)

- .github/workflows/ci.yml
- FILES.txt
- README.md
- crates/client/src/lib.rs
- crates/domain/src/lib.rs
- crates/service/src/bin/admin.rs
- crates/service/src/db.rs
- crates/service/src/http.rs
- crates/service/src/ledger.rs
- crates/service/src/lib.rs
- crates/service/tests/foundation.rs
- docs/ARCHITECTURE.md
- docs/INTEGRATION.md
- docs/OPERATIONS.md
- docs/RELIABILITY.md
- docs/VERIFICATION.md
- infra/grant-runtime.sql
- openapi/v1.yaml

## Decisions and boundaries

- Plan attached to existing intent before first capture, commercial component references
  preserved. Exact fixed, basis-point and explicit residual budgets.
- Confirmed capture allocation in sequence, immutable reclassifications, strict
  liability and partner/currency account binding. Liability positions are not cash.
- Internal same-currency payable batches may span multiple plans for one partner.
  Hold/release and distinct maker/checker/recorder credentials. An unknown batch
  never releases reservation automatically. Actual externally verified execution
  evidence is recorded, not a bank instruction.
- Database per-tenant lock, nine RLS tables, immutable history, deferred exact journal
  and invariant checks, protected ledger namespace, one outbox notification per
  affected intent and committed settlement record.
- Rust SDK and additive REST API; audit queries independent of service. No new
  dependencies, live provider, merchant onboarding, automatic FX, refund, direct
  bank transfer, deployment or external security certification.
- Naming and root layout preserved for the previously selected payments-stage-*.zip
  unpacker convention. Its actual remote workflow execution is not tested here.

See SETTLEMENT.md and VERIFICATION.md for implementation, upgrade and actual tests.
