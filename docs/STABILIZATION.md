# Block 16 — Engineering Stabilization & Integration Verification

Incremental update against the exact reconstructed Block 15 source. No changes to
API routes, money arithmetic, adapter contracts, dependencies or the 14 existing
migration files. No real payment execution or deployment enabled.

## Compatibility fence

The binary compares all applied SQLx migration versions, success flags and embedded
checksums with the database at startup and each readiness check. Missing, extra,
dirty or different migration metadata returns not ready (HTTP 503); liveness is
independent. This checks migration *history*, not cryptographic attestation of all
live schema objects. Existing startup trigger, RLS and privilege checks remain.
The runtime role may read migration metadata, never mutate it. Reapply the grant
script as the owner **before** starting the new image. The service must not own
or have CREATE rights on the database or protected/public schemas. This deliberately
rejects old installations that overgrant the runtime role; repair grants, not tests.
Stop writers before migrating; an old binary will reject a newer schema.

## Upgrade rehearsal

CI provisions a second isolated `kepler_upgrade_test` database. The ignored upgrade
integration test is explicitly invoked by CI: apply through version 12 using SQLx,
create a synthetic draft, capture its event identity, confirm old schema is rejected,
apply remaining migrations twice, replay the exact key and compare the original
intent, one outbox identity, one audit record and zero journals. Then simulate
checksum mismatch and dirty history on this disposable database and verify recovery
of readiness after restoring metadata. No production metadata edits are permitted.
Runtime grants and the complete SQL integrity suite run afterward. Existing checkout,
risk and capture reconciliation integration tests are repeated against the upgraded
schema. The ordinary test suite and all Block 15 gates remain mandatory.

## Staging edge verification (manual, read only)

Configure protected GitHub environment `payments-staging` with reviewers and trusted
branch restrictions. Set variables `KEPLER_PAYMENTS_STAGING_URL` (approved, dedicated
HTTPS hostname) and `KEPLER_PAYMENTS_STAGING_TENANT_ID` (synthetic tenant UUID). Set
secrets `CF_ACCESS_CLIENT_ID`, `CF_ACCESS_CLIENT_SECRET`, `KEPLER_PAYMENTS_READ_TOKEN`
for that staging hostname only. Issue the latter as `intent_reader`, not a write or
financial executor credential. Verify the hostname and Access policy before providing
secrets. Run **Payments Staging Edge Verification (read only)** manually. It builds
with no external credentials, then verifies strict tenant/API/role context and denial
when either authorization layer is absent. It does not submit payments, read booking
contents, modify Cloudflare or test public reachability. Do not use production tokens.

## Release gate and remaining external work

1. Apply this overlay to Block 15 and run formatting; if CI returns the existing
   rustfmt correction artifact, review/apply it and run again. Never waive format,
   lint, security or financial gates. Resolve compile or SQL failures against logs.
2. Require passing full CI including upgrade, restore, container restart and bounded
   concurrency checks. Do not interpret static checks as completed CI.
3. On staging, provision isolated PostgreSQL and Cloudflare, then run edge check.
4. Integrate actual Kepler Backend using the established private REST/outbox contracts.
   Verify booking ownership, durable intent keys, inbox deduplication, revision order,
   ACK after durable commit and restart/redelivery. The actual backend is not patched.
5. Run external sandbox contracts with authorized test credentials; independently
   validate tokenization, provider status, returns and reconciliation. No live funds.
6. Complete independent audit, production infrastructure drills and legal/partner
   prerequisites. No certification or launch authorization is represented by this ZIP.

## Toolchain and validation

SQLx 0.9.1 `Migrator::iter`, `Migration.checksum`, and `Migrator::run_to` verified
against upstream API/source (https://docs.rs/crate/sqlx-core/0.9.1/source/src/migrate/migrator.rs
and https://docs.rs/crate/sqlx-core/0.9.1/source/src/migrate/migration.rs).
The current environment has no cargo/rustc/rustfmt, PostgreSQL or Docker. Rust download
DNS resolution failed. New runtime, upgrade, release, security audit and external
checks are **not run** here. Prior test results are historical only. See verification
report for actual static checks.
