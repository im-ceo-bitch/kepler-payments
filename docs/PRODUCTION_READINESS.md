# Block 15 — Production readiness / release gate

Status: release candidate source; **NOT approved for real funds**. The final block adds executable verification infrastructure. Rust, PostgreSQL and Docker were not available during authoring; every runtime gate is pending a fresh run. Historical test counts are not evidence for this version.

## Architecture and compatibility

- The existing five Rust crates, 14 immutable migrations, OpenAPI v1, API roles, external interfaces, financial state models, and lockfile are preserved. No data migration is introduced by this block. The full schema still needs all fourteen migrations.
- Startup verifies effective database privileges (including inherited grants), enabled core accounting/lifecycle/provider triggers, RLS for financial tables, invoker-security views, and the absence of unnecessary write privileges on configuration and credential tables. An unexpected privilege is a startup error. It does not replace an independent penetration test or continuous DB configuration monitoring.
- The default container contains the non-root API and a local Rust readiness probe only. The admin executable is built in a separate target; the Stripe sandbox binary remains outside the default image. No new external dependencies.
- Earlier read-only SQL checks now raise errors on any violating row. The aggregate audit sets `row_security=off` so a restricted account cannot silently report an empty result. Run with approved full visibility on a quiescent copy, never with an ordinary API credential. Summary queries are informational. The gate also requires all 14 successful SQLx migrations. SQLx validates checksums during migrate.
- The API does not autonomously move money. Cloudflare and D1 remain separate from the isolated PostgreSQL financial store; existing API/outbox contracts are unchanged.

## Required pipeline (GitHub Actions)

After overlaying this incremental archive over Block 14, commit all files and manually run `Kepler Payments CI` on that commit (the unpacker may use `[skip ci]`). Do not tag a release until both jobs are green.

1. Independent formatting gate: `cargo fmt --all -- --check`. If it fails, download `rustfmt-correction` from that run, review and apply with `git apply rustfmt.patch`, commit, rerun both jobs. No lint exceptions or auto-commit of unreviewed changes.
2. Strict Clippy with all targets and features; locked Rust compilation; fresh PostgreSQL 16 database, owner/runtime roles, all fourteen migrations and grants; full unit/integration/property/contract/concurrency tests. The external Stripe credential test remains a separate manual workflow. Do not run it with live credentials.
3. A bounded synthetic scenario submits 128 drafts (32 independent keys with 4 repeated calls, 16 concurrent calls per batch). It requires exactly 32 drafts, idempotency records, audit records and outbox events, zero ledger postings and cross-tenant denial. This is a correctness stress test, **not** a TPS benchmark or capacity certification.
4. All 12 financial integrity audit files, with hard failures rather than only report rows. CI captures no raw payment credentials.
5. Logical backup/restore of the populated disposable database into a separately named empty disposable database. Compare SHA-256 of a deterministic logical row stream (all financial tables and migration metadata), reapply runtime grants, rerun all audits. The temporary dump is restricted to the local CI runner and removed; it must never become a public artifact. This is not a PITR or real production backup test.
6. Dependency audit, locked release build, Cloudflare Compose validation, default and separate admin image builds. Verify admin/sandbox binaries absent from runtime and UID is 10001.
7. Real container smoke test: issue a synthetic draft; kill container; restart; submit same idempotency key; compare response and exact record counts. Verify startup refuses deliberately over-granted test role and works again after revocation. Re-run all integrity gates.
8. Tag workflow can publish a **candidate image only**, requires both jobs. It transfers the exact tested runtime image via a short-lived artifact and verifies its SHA-256 and image ID before pushing; it does not rebuild a different image. Review exact digest, signed provenance and action/base-image pins; no deployment is automated.

Commands (local disposable test environment with roles and DB already prepared; not production):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- migrate
psql -X "$ADMIN_DATABASE_URL" -v runtime_role=kepler_runtime -f infra/grant-runtime.sql
cargo test --workspace --locked --all-targets --all-features -- --test-threads=4
psql -X "$ADMIN_DATABASE_URL" -v ON_ERROR_STOP=1 -f infra/verify-integrity.sql
cargo audit --file Cargo.lock
cargo build --workspace --release --locked --bins
docker build --target runtime -t kepler-payments:ci .
docker build --target admin -t kepler-payments-admin:ci .
```

Restore/restart scripts under `infra/ci` require KEPLER_ENV=test, exact loopback fixture URLs and database names. They are **not** operator scripts for production.

## Operational release checklist — blocking until independently evidenced

| Area | Required evidence |
|---|---|
| Code | Both CI jobs passed on exact commit; reviewed immutable image digest; dependency warnings assessed, third-party action and image pins approved; security review |
| Database | Migration rehearsal on sanitized prior-version copy, owner/runtime separation, TLS, tested encrypted backups/PITR, recovery time and data-loss targets measured, grants and audits verified |
| Cloudflare | Private origin and authenticated access, TLS validation, real secrets in vault, edge throttles, API/worker integration tested; protect both health and public-facing endpoints |
| Booking integration | Actual kepler-backend contract tested end-to-end, authenticated idempotent outbox consumer, event version/ordering compatibility, no direct access from iOS to financial DB |
| Banking | Official provider agreements, test and live identities isolated, real sandbox contract, tokenized hosted checkout and confirmed status recovery, verified refund/payout/reconciliation integrations |
| Compliance | Legal model and permitted activities, KYB/KYC/AML integration if required, PCI scope assessment, privacy requirements, independent authorization and certification where applicable |
| Resilience | Production-size staging dataset, peak and sustained workloads, connection/pool and query plans, failover/restore/rollback drills, documented RPO/RTO/SLO and on-call ownership |

Outstanding from Blocks 01–14: live adapters absent, Stripe sandbox contract not run without credentials, direct bank refund/payout execution absent, external FX and KYB/KYC sources not connected, automatic partner HTTP webhook delivery not connected, reconciliation currently covers captures rather than all movement types. Verify exact kepler-backend and Cloudflare deployment before any customer rollout. A release candidate image does not authorize regulated activity.

## Monitoring and response

Use structured HTTP request status/latency and request/correlation IDs, PostgreSQL capacity and query metrics, provider-specific confirmed/failure/unknown rates, outbox pending age, reconciliation backlog/age, missing or mismatched capture reports, and ledger integrity failures. Keep log and dashboard access restricted; do not log tokens, PAN, CVV, full request bodies or secrets. No metrics collector or end-to-end distributed tracing deployment is assumed. Establish thresholds from staging measurements; do not represent the CI workload as a production SLO.

If a payment result is unknown, pause affected new dispatches if necessary, preserve the original provider route and idempotency key, verify bank status and statement, and record evidence through approved roles. Never retry against another provider after a claim. If an accounting invariant fails, freeze new financial writes, retain the database and audit trail, investigate and reconcile, use authorized compensating entries only. If a credential is compromised, revoke, rotate through the secret manager, investigate logs and revalidate least-privilege access. For recovery, isolate old writers, restore into a new private database, reapply grants, verify migrations, ledger, all integrity checks and provider-side events before resuming. Never restore over active production; never replay uncertain financial requests as new payments. Roll back application image only if schema/contracts are compatible; no destructive migration rollback. Actual RTO/RPO require measured exercises.
