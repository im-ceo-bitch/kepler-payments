# Block 11 — Refund & Dispute Engine (incremental overlay)

Base: installed Blocks 01–10; exact preceding incremental archive
`payments-stage-10-travel.zip` SHA-256
`c1bc90274d0d75a5d2bae820d96afa520224d8489972db77d604993247d79dc2`.
Baseline reconstructed from verified Block 09 snapshot and this Block 10 overlay.
The ZIP is root-relative and not a standalone repository. Extract directly over
the payment repository root, preserving hidden paths; review any local changes.
No deletions. Migrations 0001–0010 and Cargo.lock are byte-identical. No new dependencies.
No modifications to the user's remote GitHub repository, kepler-backend or mobile apps.

## Added (7)

- `crates/domain/src/refund.rs`: typed independent state machines, exact money, evidence and allocation.
- `crates/service/src/refund.rs`: transactional case creation, command history and return ledger posting.
- `crates/service/src/refund_http.rs`: seven authenticated REST paths.
- `migrations/0011_refund_dispute.sql`: immutable tenant-scoped cases/events, capacity, evidence/transition/ledger guards, outbox, travel integration.
- `infra/refund-integrity.sql`: independent read-only accounting and history audit.
- `docs/REFUNDS.md`: API, accounting, operational roles, external-evidence and deployment boundary.
- `docs/CHANGES_BLOCK_11.md`: this change report.

## Modified (23)

- `.github/workflows/ci.yml`: new refund integrity audit; all prior checks retained.
- `README.md`, `FILES.txt`: current scope and complete repository inventory.
- `crates/client/src/lib.rs`: typed return API calls, role and response validation.
- `crates/domain/src/lib.rs`: roles, capabilities and module registration.
- `crates/domain/src/settlement.rs`, `crates/domain/src/travel.rs`: additive return position fields.
- `crates/service/src/bin/admin.rs`: CLI role help.
- `crates/service/src/db.rs`: runtime RLS/trigger verification.
- `crates/service/src/http.rs`, `crates/service/src/lib.rs`: routes and module registration.
- `crates/service/src/ledger.rs`: dedicated return journal writer.
- `crates/service/src/settlement.rs`, `crates/service/src/travel.rs`: reserved/returned obligations and net booking credit.
- `crates/service/tests/foundation.rs`: extended settlement and travel end-to-end scenarios.
- `docs/INTEGRATION.md`, `docs/OPERATIONS.md`, `docs/SETTLEMENT.md`, `docs/TRAVEL.md`, `docs/VERIFICATION.md`: integration, upgrade, accounting, verification.
- `infra/grant-runtime.sql`, `infra/travel-integrity.sql`: minimum permissions and travel net position audit.
- `openapi/v1.yaml`: seven paths and strict return contract, roles, additive fields, outbox.

See REFUNDS.md for restrictions. Actual provider refund/chargeback execution and
provider event mapping are not enabled; independent verified evidence is required.
No production certification or deployment. Block 12 is not started.
