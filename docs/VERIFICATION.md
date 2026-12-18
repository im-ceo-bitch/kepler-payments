# Verification report — cumulative Blocks 01–05

The sections below Blocks 01–04 are historical and describe the environment at those deliveries. See the final Block 05 section for the current runtime verification. No production release is claimed.

## Actually executed in authoring environment
- Parsed all 5 TOML manifests/configurations successfully.
- Parsed 3 YAML configurations successfully (Compose, CI, OpenAPI). This is syntax parsing, not a GitHub Actions/Compose semantic validation.
- Resolved all local OpenAPI `$ref` references; checked 6 JSON Schema definitions using Draft 2020-12 validator.
- Validated one positive and 10 negative CreateIntent JSON Schema cases (invalid numeric/zero/leading-zero/decimal/negative/empty/exponent amount, unsupported currency, nil booking UUID, extra field). These are static schema tests, not API tests. The i64 upper bound is additionally enforced in Rust, not by the schema regex.
- Confirmed 5 route paths match OpenAPI and 13 currency codes match across Rust, SQL and OpenAPI.
- Checked SQL textual structure (6 tables, search_path reset). No PostgreSQL parser/server used. An attempted SQL parser import failed because sqlparse was absent; the textual check was rerun without it.
- Confirmed workspace member paths exist.
- Packaged repository into a single ZIP and tested ZIP CRC integrity.

## Not executed
`cargo`, `rustc`, Docker and PostgreSQL binaries were not present; attempt to access Rust distribution host failed DNS resolution. No compilation, Rust formatting/clippy, cargo test, database migration, security dependency audit, container build, load test, or recovery test was run. No Cargo.lock could be generated. It must be generated, reviewed and committed before release. CI is configured to generate it on first non-tagged import and retain it; tagged releases require a committed lockfile. The code may need build fixes after actual CI. No real funds or provider credentials were used.

## Tests included (not run)
- Domain: canonical minor units, overflow, currency mismatch, idempotency syntax; property roundtrip and checked integer addition.
- Auth: random token encode/decode and malformed credentials.
- HTTP/PostgreSQL: strict role boundaries, missing/invalid input, 12 concurrent requests using one key, exactly one draft/audit/outbox/idempotency record, changed-payload conflict, independent tenants, tenant RLS and no-context isolation, denied deletes, router restart persistence, credential revocation, correlation rejection, unsupported endpoint, health and capability checks.

## Source inventory
All files are newly created; no existing repository files were available to modify. See FILES.txt for complete inventory. The proposed API is not yet validated against kepler-backend. No production deployment target, database credentials, or licensed payment partner access were supplied. At the time of the original Block 01 delivery, Block 02 had not been started.

## Block 01 — Cloudflare extension

Actually executed: parsed all 6 TOML and 4 YAML files; verified all 3 workspace paths exist; compared SHA-equivalent bytes for original migration, database, HTTP, auth and domain source; verified all 5 OpenAPI paths are unchanged; statically verified no published ports, private origin network, separate egress networks and disjoint secret mounts; verified edge environment guard is configured. ZIP CRC checked after packaging. These are static checks, not a runtime or security certification.

Added tests (not run): unsafe URL rejection, separate sensitive credential headers, invalid/duplicate/nil response identifiers; existing workspace tests unchanged. Added read-only `kepler-edge-check` for live positive and negative authentication scenarios; not run, no deployment credentials. CI adds Compose configuration validation and builds/tests the client workspace crate. No Rust compiler, Cargo, PostgreSQL or Docker present. The new reqwest dependency is not resolved into a Cargo.lock; full CI and dependency audit required. No live Cloudflare settings or actual backend repository available. No new migration or financial operation. Outbox dispatch, bank integrations, ledger and D1 schema changes are out of scope.

## Block 02 — historical delivery

Base: exact contents of `kepler-payments-block-01-cloudflare.zip`. No files removed. Added 7 files and modified 16; 19 unchanged (42 files total). See `CHANGES_BLOCK_02.md`.

Executed in the authoring container:
- Parsed all 6 TOML and 4 YAML documents (duplicate YAML keys checked).
- Resolved 134 local OpenAPI references; checked 13 JSON Schema definitions with Draft 2020-12 validator, 11 route paths matched Rust source literals, and 13 distinct operation IDs.
- Validated example ledger account, account response, journal request/response, and balance including totals above i64; rejected six invalid amount representations using JSON Schema. This is contract validation, not a test of running Rust or SQL.
- Cross-checked 13 currency codes in OpenAPI and both migration texts.
- Verified original migration 0001, Dockerfile, Cloudflare Compose and activation guide, and CI workflow byte-for-byte identical to baseline. No existing API path removed.
- Checked complete 42-file inventory and final archive integrity.

Written but NOT executed: Rust unit/property tests, HTTP contract and PostgreSQL integration tests, 12-way same-source concurrency, cross-tenant/cross-currency rejection, idempotency conflicts, full reversal and duplicate/reversal-of-reversal rejection, balances exceeding i64, direct SQL attempt to commit an unbalanced journal, post-commit line append, owner-level mutation trigger checks, no-tenant RLS and restart persistence. Original tests retained.

Unavailable tools: Cargo/rustc/rustfmt, PostgreSQL server/psql and Docker. Therefore compilation, clippy, actual migration, all Rust/DB tests, dependency security audit, container build and staging deployment remain unverified. No Cargo.lock has been generated; CI will generate a candidate lockfile for initial import; a committed lockfile is required for release. Do not treat static checks as verification of database constraints or successful production deployment. No actual funds are processed. Block 03 not started. Existing Cloudflare and backend integration still require real credentials and source verification.


## Block 03 — current delivery

Base: exact contents of `kepler-payments-block-02-ledger.zip`. Original 0001/0002 migrations, Ledger engine, Cloudflare configuration, Dockerfile and CI were verified byte-identical. No prior routes removed. See `CHANGES_BLOCK_03.md` for full diff inventory.

Actually executed in the authoring environment (static checks):
- Parsed 6 TOML and 4 YAML files, including duplicate-key detection. All 3 workspace member paths exist.
- Resolved 173 local OpenAPI references and checked 18 JSON Schema definitions against Draft 2020-12 metaschema.
- Matched 14 HTTP route literals to OpenAPI paths and counted 16 unique operation IDs.
- Validated 3 command examples, rejected 7 malformed command examples; validated 3 lifecycle snapshot examples and 1 history event.
- Compared 13 lifecycle statuses, 6 operation phases, 3 operation types, 7 service roles between Rust, OpenAPI and SQL.
- Verified exact file preservation as described above and compared the final ZIP inventory and CRC.

Written, NOT executed: unit tests for uncertainty, terminal states, exact money, partial capture, remainder cancellation, challenge/expiry, rejection, strict command JSON and property-based integer conservation. PostgreSQL/HTTP integration test includes 12 concurrent duplicate commands and 12 concurrent dispatch claims, replay after restart, cross-tenant/role denial, conflicting evidence, wrong amount/currency/route, competing captures, immutable history, outbox cardinality and absence of outcome HTTP route. Earlier Foundation and Ledger tests retained. `infra/lifecycle-integrity.sql` is a read-only audit query set; not executed.

Unavailable binaries: Cargo, rustc, rustfmt, PostgreSQL/psql and Docker. No compile, clippy, Rust tests, migration execution, SQL trigger verification, dependency audit, image build, staging deployment, live Cloudflare or real provider integration performed. No generated Cargo.lock. Existing CI must resolve and retain the candidate lockfile at first import; a committed reviewed lockfile is required for release. These limitations prevent calling Block 03 runtime-verified or production-ready. No actual money movement and no verified bank-evidence adapter yet. No automatic worker, webhook delivery, automatic Ledger posting, refund/dispute engine, cross-intent booking deduplication or actual kepler-backend integration. Do not enable live dispatch. Block 04 not started.


## Block 04 verification (actual authoring results)

Executed Python static checks: TOML parse (7 files), YAML parse (4 files), 183 OpenAPI local references resolved, 21 JSON Schema definitions checked against Draft 2020-12 meta-schema, exact route-path set matched (15 paths / 17 operations), existing 14 path objects identical, provider enums/currency schema checked, workspace members and path dependencies resolved. All original SQL migration bytes, ledger modules, Docker, CI and Cloudflare configuration compared unchanged against Block 03. Source scan confirms main does not start adapter engine, no PaymentAdapter implementation in application source, money movement remains disabled. These checks do not compile Rust, validate PostgreSQL statements against a server, prove security, or verify OpenAPI operation semantics in execution.

New tests written, **not run**: protocol contract cases for exact capability combinations, mismatch/unknown outcomes, exact scaling/overflow, scaling property test and explicit status/error mapping; registry RBAC/tenant isolation/immutable route and disable integration test; concurrent dispatch/timeout/lookup fixture integration test. Existing tests retained. Cargo, rustc, psql and Docker are absent. No cargo test, clippy, compilation, PostgreSQL migration, dependency audit, Docker build or bank sandbox test executed. Cargo.lock still absent; existing CI initial-import rule retained, release requires committed lockfile. Do not deploy before executing all gates and reviewing the results.

## Block 05 — current executed verification (supersedes historical environment limits)

The cumulative source was recovered from the Block 04 archive and checked against it. Installed
Rust 1.88.0 and built PostgreSQL 16.13 from its official source tarball (SHA-256 checked); then
upgraded the final candidate to Rust **1.94.0** and SQLx **0.9.1** to resolve dependency findings.
The database was an isolated loopback-only PostgreSQL cluster with fresh owner and least-privilege
runtime roles. No user/cloud database or external production service was accessed.

| Check | Actual result |
|---|---|
| Cargo.lock resolution on final toolchain | Passed; exact dependency lockfile included |
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| Database migration on fresh PostgreSQL 16.13 | Five successful migrations |
| SQLx migration compatibility on earlier 0.8.6-migrated disposable database | Passed; migrations reapplied, grants verified |
| Original migrations 0001–0004 | Byte-for-byte identical to Block 04 |
| cargo test --workspace --all-targets --all-features --locked | Passed on both earlier migrated and fresh database: **42 passed, 0 failed, 1 explicitly opt-in external sandbox test not run** per run |
| Independent Ledger/Lifecycle/Provider integrity SQL | No invariant violations; Ledger debit and credit totals equal |
| OpenAPI static validation | 15 paths, 17 unique operation IDs, 21 JSON Schemas, 183 valid local references; YAML parsed |
| GitHub Actions YAML | Parsed; hosted workflow not executed |
| cargo audit --file Cargo.lock (cargo-audit 0.23.0) | Exit 0; 268 locked crate dependencies, 0 known vulnerability findings, 1 unmaintained warning (Chrono) |
| cargo build --workspace --bins --release --locked | Passed on final Rust 1.94.0 / SQLx 0.9.1; default service/admin/client CLI built |
| cargo build --locked -p kepler-payments-service --release --features stripe-sandbox --bin kepler-stripe-sandbox | Passed; separate sandbox executable built |
| External Stripe sandbox end-to-end | Not executed: dedicated test account and key not supplied |
| Docker image build / real Cloudflare / kepler-backend / bank integration | Not executed; Docker or actual deployment/access unavailable |

Test totals per final run: client 3, domain 14, protocol 5, service unit 1, service integration 9,
Stripe adapter unit 10. Property tests and concurrent multi-connection PostgreSQL tests are part of
this suite. The optional sandbox E2E is intentionally excluded from ordinary CI because it consumes
external sandbox access. Manual GitHub Actions workflow or explicit local command runs it and does
not report a pass if credentials are missing. No real funds were used.

### Dependency remediation and known warnings

Initial cargo-audit with the first resolved SQLx 0.8.6 lockfile reported
RUSTSEC-2026-0459 (libsqlite3-sys) and RUSTSEC-2023-0071 (rsa). Both were in the optional
SQLite/MySQL lock entries, absent from the active PostgreSQL dependency tree. No advisory ignore,
security suppression or test removal was added. SQLx 0.9.1 with Rust 1.94 removed the vulnerable
resolution; PostgreSQL compatibility was tested again. SQLx 0.9 requires statically safe SQL;
four existing Ledger read queries and the test table-count queries now use compile-time literals.
Chrono 0.4.46 has an unmaintained warning (RUSTSEC-2026-0543), no fixed release listed by the
advisory. It remains visible, and replacing its timestamp types needs a careful compatibility
migration. Audit results are date-specific, not a general security certification.

During setup an early attempt to restart the local background database resulted in PoolTimedOut
because the previous shell's server process had already stopped. Keeping the cluster and tests in
the same command session corrected this environmental issue; both final full runs succeeded.
The historical lifecycle-integrity.sql contained a psql command without its backslash; corrected and
executed. This did not alter any financial schema or transition. No negative security test was disabled.

The Stripe adapter is documented in STRIPE_SANDBOX.md; source and offline test evidence, not
external merchant connectivity, are delivered here. Its account ID, test token and actual sandbox
result must be verified before representing a connected provider. Block 06 remains out of scope.

## Block 06 — executed reliability verification (current)

Base: original Block 05 archive, SHA-256
`82f3e0e9e5499e353ce4634d65a4b5efccba178f1d991a0fd625398dd453f611`.
All original migrations 0001–0005, GitHub Actions workflows, Rust toolchain, Dockerfile and Compose configurations are byte-identical. No original API path object was removed or modified. The new archive is cumulative and uses the rootless, GitHub Actions-compatible stage naming/layout.

| Check | Actual result |
|---|---|
| Rust 1.94.0 / SQLx 0.9.1 | Build and locked dependency resolution succeeded |
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| SQLx migrations on fresh isolated PostgreSQL 16.13 | All six applied; runtime grants applied |
| Upgrade clone of Block 05 migrated database | Passed; 26 historical outbox events (23 existing + 3 test fixture events) and 1 intentionally unresolved registered operation backfilled |
| Full workspace tests, fresh-install database and upgraded disposable database | **45 passed, 0 failed, 1 opt-in external Stripe sandbox test ignored** per run |
| Final full suite, extended typed lifecycle delivery assertion | 45 passed, 0 failed, 1 external test ignored |
| Independent Ledger, Lifecycle, Provider and Reliability SQL audits | All invariant queries returned zero violations; ledger debit/credit totals equal |
| OpenAPI v1 | 17 paths, 19 distinct operation IDs, 25 schemas checked, 213 references resolved; original paths unchanged |
| Separate sandbox OpenAPI | One path, one operation; YAML parsed |
| Outbox schema instances | Two valid delivery envelopes accepted; seven invalid examples rejected |
| cargo build --workspace --release --locked --bins | Passed |
| cargo build --locked -p kepler-payments-service --release --features stripe-sandbox --bin kepler-stripe-sandbox | Passed |
| Dependency audit | cargo-audit 0.23.0 exit 0; 268 locked dependencies, 1659 advisories loaded, no vulnerability findings, one unsuppressed unmaintained warning for Chrono 0.4.46 (RUSTSEC-2026-0543; no fixed upgrade) |
| Actual external webhook reception, real bank sandbox, Cloudflare and backend deployment, Docker and production restore/load testing | Not performed; no credentials or real deployment access used |

Integration coverage: 12 concurrent outbox claims for one event (one lease),
actor and tenant fencing, expired lease recovery, stale ACK rejection, explicit backoff
and idempotent ACK, immutable event records and RLS. Registered adapter fixture:
one execute despite concurrent dispatch attempts; twelve concurrent callback deliveries
deduplicated; conflicting duplicate and untrusted event rejected; unmatched and out-of-order
event retained; provider API outage leaves unknown, a simulated expired recovery lease
is recoverable with 12 competing workers and only one lookup, and the authenticated
lookup resolves the original operation without a second execute. Every lifecycle revision
and the draft pass through typed outbox delivery. Separate Stripe tests validate real
HMAC raw-byte signature rules, key rotation, timestamp/replay boundary, altered payload,
duplicate header/timestamp, sandbox and route mismatch. These tests use only synthetic
fixtures; no actual money is moved. Database clock manipulation in tests is confined to an
isolated disposable owner connection to avoid sleeps. No assertion was disabled.

A first attempt to start PostgreSQL on a Unix socket failed because sandbox permissions did not
permit socket creation; disabling Unix sockets and binding only loopback TCP corrected the
local startup. The historical upgrade clone was made from the prior disposable PostgreSQL
cluster, not any user/cloud database. The initial compile caught an edit typo in a byte comparison;
it was fixed and the final full suite and clippy passed. No security checks were disabled.

See RELIABILITY.md for boundaries: one logical backend subscriber, at-least-once transport,
receiver-side durable deduplication required, sandbox-only provider listener, no real external
test or production deployment. Block 07 has not started.
