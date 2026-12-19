# Block 12 — Merchant & Partner API (incremental overlay)

Base: installed Blocks 01–11, exact preceding overlay
`payments-stage-11-refunds.zip` SHA-256
`b638953c3f5e9403cc16adb393a067fbddb2b12fce7227bbffb6fc34024d1597`.
Verified the existing 111-file baseline against the previous archive/inventory.
Extract the new root-relative archive directly over the installed repository.
No files deleted; migrations 0001–0011 preserved byte-for-byte. Cargo.lock adds
existing resolved ring and hex to the client dependency list only; no crate
versions changed or new transitive packages introduced. No actual GitHub,
backend, mobile or production database changes.

## Added (8)

- `crates/domain/src/merchant.rs`: organizations, policies, compliance evidence,
  transitions, reports and partner notification contracts with tests.
- `crates/service/src/merchant.rs`: scoped transactional organization API,
  exact financial report queries and partner feed.
- `crates/service/src/merchant_http.rs`: authenticated merchant and partner routes.
- `crates/client/src/partner_webhook.rs`: partner-bound HMAC-SHA256 webhook
  signing/verification helper and tamper/scope/time tests.
- `migrations/0012_merchant_partner.sql`: append-only organization records,
  credential scope, transaction admission, plan terms, notification projection
  and tenant/partner RLS guards.
- `infra/merchant-integrity.sql`: historical admission, identity, policy, and
  exact partner recipient/sequence cross-check.
- `docs/MERCHANTS.md`: architecture, API, integration, roles and operational limits.
- `docs/CHANGES_BLOCK_12.md`: this change report.

## Modified (19)

- `.github/workflows/ci.yml`: merchant integrity audit, previous gates retained.
- `Cargo.lock`, `crates/client/Cargo.toml`: reuse ring/hex already in lockfile.
- `README.md`, `FILES.txt`: scope and complete inventory.
- `crates/domain/src/lib.rs`: register module, four roles and capabilities.
- `crates/client/src/lib.rs`: typed organization and partner methods, contract checks.
- `crates/service/src/bin/admin.rs`: dedicated scoped partner credential issuance,
  existing credential issue/revoke retained.
- `crates/service/src/db.rs`: runtime guard and restrictive RLS verification, scoped partner session.
- `crates/service/src/http.rs`, `crates/service/src/lib.rs`: module and route registration.
- `crates/service/src/ledger.rs`: map merchant financial policy violations to state conflict without altering existing ledger validations.
- `crates/service/tests/foundation.rs`: full managed merchant lifecycle, limits,
  scoped partner identity, settlement and refund projection integration.
- `docs/INTEGRATION.md`, `docs/OPERATIONS.md`, `docs/SETTLEMENT.md`, `docs/VERIFICATION.md`: operational, accounting, integration and test evidence.
- `infra/grant-runtime.sql`: least privilege access to the three new tables.
- `openapi/v1.yaml`: 12 new paths / 14 operations, strict request/response and
  gateway webhook envelope schemas; all previous path objects unchanged.

No automatic financial partner execution, external KYB/KYC connector or
outbound webhook HTTP delivery worker is included. The partner feed is durable
and the gateway signing contract is implemented; destination configuration,
delivery acknowledgement and receiver deduplication are external requirements.
Legacy tenants are kept internal; convert only after an approved migration.
Block 13 not started.
