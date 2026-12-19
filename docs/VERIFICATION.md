# Verification report — cumulative Blocks 01–12

The sections below Blocks 01–04 are historical and describe the environment at those deliveries. See [Block 18 verification](VERIFICATION_BLOCK_18.md) for the latest actual runtime verification; the earlier sections retain their historical results. No production release is claimed.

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

## Block 07 — executed smart routing verification (current)

Base archive: Block 06, SHA-256
`b0843794bfa0981bb2d7bb43679ecd8fc9ba08808c61dcda3cfebc302a9f574c`.
Original migrations 0001–0006, Cargo.lock, CI workflows, toolchain, Dockerfile and Compose
files remain byte-identical. Existing OpenAPI path objects remain unchanged.
The cumulative archive is rootless and follows the payments-stage-*.zip import convention.

| Check | Actual result |
|---|---|
| Rust 1.94 / SQLx 0.9.1 locked workspace | Passed |
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| Fresh isolated PostgreSQL 16.13 database | All 7 migrations and runtime grants applied |
| Upgrade prior disposable Block 06 database | Migration 0007 and runtime grants applied; six existing bindings grandfathered, five new decision-bound bindings during test run |
| Full tests on migrated Block 06 DB | 49 passed, 0 failed, 1 ignored (explicit external Stripe test) |
| Final full tests on fresh-install Block 07 DB | 49 passed, 0 failed, 1 ignored (explicit external Stripe test) |
| Ledger, lifecycle, provider, reliability and routing SQL audits on both databases | All invariant queries returned zero violations |
| OpenAPI v1 | Parsed: 19 paths, 21 unique operations, 33 schemas checked, 245 resolved references; old path objects identical |
| Default release bins | Passed |
| Feature-gated Stripe sandbox release bin | Passed |
| Dependency audit (cached RustSec advisory DB, no network refresh) | cargo-audit 0.23.0: 268 dependencies, 1659 advisories, no known vulnerability findings in cached database, one unsuppressed Chrono 0.4.46 unmaintained warning RUSTSEC-2026-0543, no fixed upgrade at audit time |
| External banking sandbox, live provider execution, automated health probes, production load/restore, actual Cloudflare/backend integration, Docker build | Not performed in this block |

The extended adapter integration test exercises two contracted routes, missing policy,
deterministic selection, explicit pre-claim fallback, no-candidate history, same-key replay,
modified-key-body conflict, immutable context, wrong role and tenant isolation, superseded
decision rejection, mismatched route-token rejection, provider health change at claim time,
12 competing dispatches (one execute and one measurement), and attempted routing after unknown
outcome (rejected). Original webhook deduplication and read-only recovery tests remain active.
A second integration test dispatches three actual timeout-returning test adapters on separate
test intents, records measurements, opens the rolling fault gate, blocks a fourth dispatch,
and checks that a policy revision invalidates an old plan. Pure tests cover conservative fee
rounding, overflow, deterministic ties, health freshness, risk/amount/capability gates,
unknown success prior and token scoping. Synthetic fixtures are confined to tests; no real
funds or bank credentials were used.

During development a quoted SQL string in migration 0007 and a test compile error were
caught and corrected; final migration, both test runs and lint all passed. The previous
migration files and mandatory safety checks were not altered. Until live credentials,
contract terms, operational health feed, security and production checks are provided this
remains a sandbox software delivery, not an activated payment provider or production release.
Block 08 is not started.

## Block 08 — executed multi-currency verification (historical)

Base: verified Block 07 archive SHA-256
`8604c95523db1a8965fc818d41ddbfbf32b05382fa8cf6565c9b6a2ae760e5ee`.
Original migrations 0001–0007, Cargo.lock, workflows, Rust toolchain and deployment
configurations are byte-identical. Existing OpenAPI path objects are unchanged;
context roles/capabilities and the unified error enum are extended.

| Check | Actual result |
|---|---|
| Rust 1.94 / SQLx 0.9.1 locked workspace | Passed |
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| Fresh isolated PostgreSQL 16.13 | Eight migrations and runtime grants applied |
| Upgrade from prior disposable Block 07 DB with financial/test history | Migration 0008 and grants applied; pre-existing migrations and records retained |
| Final full suite on fresh-install Block 08 DB | 54 passed, 0 failed, 1 ignored |
| Final full suite on upgraded Block 07 DB | 54 passed, 0 failed, 1 ignored |
| Ledger, lifecycle, providers, reliability, routing and FX SQL audits on both databases | All violation queries returned zero rows |
| OpenAPI | 26 paths, 29 unique operations, 44 checked schemas, 357 resolved references; previous path objects identical |
| cargo build --workspace --release --locked --bins | Passed |
| Feature-gated Stripe sandbox release binary | Passed |
| Dependency audit, cached RustSec DB without network refresh | 268 dependencies, 1659 advisories, no vulnerability findings in cached data; one unsuppressed unmaintained warning Chrono 0.4.46 / RUSTSEC-2026-0543; no fixed upgrade available in cached advisory |
| Actual bank/market data feed, external FX evidence verification, live FX, cloud deployment, Docker build, production restore/load | Not executed |

Coverage includes exact USD/JPY/KWD unit scale, three rounding rules, half-even ties,
zero output, invalid rational rates, i64 boundary and overflow, property-based conservation
of rational rounding residual. The FX publication/quote integration test covers a
missing or inverse pair, source-reference replay/conflict, stale/future/expired
observations, revision replacement and preservation of prior quotes, a stale latest
rate blocking both current lookup and new quote even with an older unexpired rate,
12 concurrent identical quote requests creating one result, tenant and role fences,
injected rate rejection, immutable records, and direct SQL rejection of a tampered
rounded amount. A second test covers clearing account registration, incorrect amounts
and currency/account rejection, stale/future occurrence rejection, late recording of
evidence that occurred inside the quote window, 12 concurrent identical conversion
requests creating one conversion and two journals, duplicate quote and external event
fences, exact balances in both currencies, rejection of a generic single-leg
reversal, 12 concurrent correction requests creating one correction with two exact
inverse journals, immutable FX history, and zeroed book balances after compensation.
A balanced reserved journal without a linked FX record cannot commit. An intentionally
incomplete conversion that already inserted the first balanced journal cannot commit
either; the parent and first journal are rolled back. All evidence and rates in
automated tests are synthetic fixtures, not real provider or banking information.

The initial implementation was migrated and integration-tested in an isolated database.
Additional publication/order and journal-audit guards were added before delivery;
a new fresh database was then migrated from zero and the existing Block 07 disposable
database upgraded. Both final full test suites were repeated with the explicit
half-post failure test and passed. No validation was bypassed. No database in the
actual iumrah infrastructure was touched. No external Stripe credentials were provided:
the same opt-in network test is explicitly ignored, not counted as passed.
Block 09 was started in the next delivery.

## Block 09 — executed partner settlement verification (historical)

Base: verified Block 08 archive SHA-256
1d9d800cb764af4bc023052c05aef1f53d5acfc738955cc376cad120cae07ed3.
No prior migration, Cargo.lock or deployment configuration changed. The CI workflow
only limits concurrent test cases to four to fit PostgreSQL default connection
capacity; admin test pools are bounded to two connections. All tests and each
test's internal concurrent workers are preserved.

| Check | Actual result |
|---|---|
| Rust 1.94 / SQLx 0.9.1 locked workspace | Passed |
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| cargo build --workspace --release --locked --bins | Passed (1m 34s) |
| Explicit feature-gated Stripe sandbox release binary build | Passed (1m 20s) |
| Fresh isolated PostgreSQL 16.13 | All 9 migrations and explicit runtime grants applied |
| Upgrade from prior disposable schema version 8 with test financial history | Migration 0009 and grants applied |
| Complete final suite on fresh Block 09 database | 60 passed, 0 failed, 1 ignored |
| Complete final suite on upgraded Block 08 database | 60 passed, 0 failed, 1 ignored |
| Ledger, lifecycle, provider, reliability, routing, FX and settlement independent SQL checks on both DBs | All invariant violation queries returned zero rows |
| OpenAPI | 37 paths, 42 unique operations, 67 schemas, 554 resolved references; all preexisting path objects unchanged; 28 actual persisted settlement documents and outbox payloads matched schemas |
| Cached RustSec dependency audit, no network refresh | 268 dependencies, 1659 advisories; no vulnerability findings in cached DB; one unsuppressed Chrono 0.4.46 unmaintained warning RUSTSEC-2026-0543 |
| External banking sandbox, production payout, actual Cloudflare/backend integration, Docker/GitHub remote CI, production restore/load | Not executed |

Coverage: fixed and percentage splits, exact residual, i64 boundary and allocation
property, full funding from two partial captures, no allocation from authorization
or out-of-order capture, same-key replay under 12 concurrent workers, different-key
capture dedupe, adjustment posting and encumbered amount limit, role and tenant
isolation, release/hold and independently approved batch, eight competing batch
reservations with one winner, unknown retaining reservation, wrong external amount
rejection, eight duplicate confirmation requests with one journal, explicit cancel
of unexecuted batch, batch listing and record retrieval, reserved journal namespace
and generic reversal rejection, direct SQL commit rejection/rollback of balanced
orphan journal, append-only records, notification counts and unscoped RLS reads.
A maximum i64 amount plan validated in both Rust and PostgreSQL, using SQL's exact
integer quotient (div) for percentage floors. Tests use synthetic test-only provider
observations; no actual money or bank keys.

The first development migration caught an ambiguous PL/pgSQL alias during batch
approval and was corrected. Further review identified a potential boundary rounding
issue with NUMERIC division; corrected to div and added both unit and integration
boundary tests. A subsequent unbounded parallel test run exhausted the disposable
PostgreSQL default connection slots (PoolTimedOut/503). Bounded test-case concurrency
and admin pool size without removing tests or internal concurrency. The final suite
was repeated from a fresh database and from a database with verified schema 8 (both
passed), with all integrity checks. The previous migration and existing data were
preserved for the upgrade test. No iumrah production database was accessed.

The opt-in external Stripe sandbox test remains ignored: credentials and network
access to the test account are not provided. Settlement confirmation records a
trusted independently verified external evidence reference; no executor or external
proof verification is linked. No claim of license/certification or production readiness.
Block 10 follows below.

## Block 10 — Travel Payment Engine (historical)

Base: exact Block 09 archive. 7 added, 16 modified, 0 deleted; root-relative
overlay only. Rust 1.94.0 and PostgreSQL 16.13. No dependency changes.

| Check | Actual result |
|---|---|
| cargo fmt --all -- --check | Passed |
| cargo clippy --workspace --all-targets --all-features --locked -- -D warnings | Passed |
| cargo build --workspace --release --locked --bins | Passed (1m 41s) |
| Fresh schema | All 10 migrations and explicit grants applied to disposable kepler10_test |
| Re-run of final suite on that local schema 10 database | 63 passed, 0 failed, 1 ignored |
| Existing schema 9 database with fixture financial history | Applied 0010 and grants, prior schema version 9 confirmed |
| Final all-feature suite after schema 9 upgrade | 63 passed, 0 failed, 1 ignored |
| All eight previous/new read-only integrity SQL scripts | Executed on both DBs; no invariant violations (summary rows expected) |
| API contract | 43 paths, 48 unique operation IDs, 83 schemas, 662 resolved local references; previous 37 path objects identical; 14 persisted travel/outbox documents validated |
| Cached cargo audit (no network refresh) | 268 dependencies, 1659 advisories; no vulnerability findings, one existing unsuppressed Chrono unmaintained warning RUSTSEC-2026-0543 |
| External Stripe sandbox, live backend/Cloudflare, Docker, GitHub remote CI, production load/restore | Not executed |

Tests cover exact schedules up to i64::MAX, property-generated integer budgets,
canonicalization, traveler/group/corporate constraints, invalid splits,
idempotency, concurrent issue with one winner, generic intent bypass, cross-tenant
and role denial, unauthorized plan substitution, deadline fencing, service quantity
monotonicity, confirmed capture through test-only provider and exact allocation,
unallocated capture blocks further issuance, reduction-before-charge, draft cancellation,
paid reduction as credit required, no-tenant reads, owner-level immutability, outbox
cardinality, and historical generic booking registration rejection. Tests do not use
actual money. The first integration run caught a guard conflict reported incorrectly
as 503; lifecycle mapping was corrected to 409 and subsequent suites passed.

Existing Stripe credentialed test remains ignored (requires network and account).
No backend code changed. Real authoritative quote/mapping and consumer wiring
are required; block does not provide live refund execution or credit resolution.

## Block 11 — Refund & Dispute Engine (historical)

Base: verified Block 09 snapshot and Block 10 overlay. Rust 1.94.0,
PostgreSQL 16.13 on an isolated local test cluster; no real credentials or funds.

| Check | Actual result |
|---|---|
| cargo fmt --all -- --check | Passed |
| cargo test --workspace --locked --all-targets --all-features -- --test-threads=4 | 65 passed, 0 failed, 1 ignored (Stripe requires explicit sandbox credentials) |
| cargo clippy --workspace --locked --all-targets --all-features -- -D warnings | Passed |
| PostgreSQL migrations 0001–0011 | Applied in test DB; runtime grants verified |
| Upgrade with persisted Block 10 travel fixture | Prior Block 10 Rust fixture test passed; 0011 SQL executed in a single transaction via psql over 7 existing travel records, then grant refresh and both return/travel audits passed |
| Existing infra/*-integrity.sql audits | Passed on test DB |
| New infra/refund-integrity.sql | Passed; six cases, eighteen revisions and twenty-four outbox messages across retained test runs |
| OpenAPI | 50 paths, 55 operations; 778 local references resolved; 97 JSON Schemas validated against Draft 2020-12; previous 43 paths unchanged |
| Actual persisted response schemas | 6 cases, 18 events, 24 outbox payloads and 6 read views validated |

The integration suite includes competing return reservations, lost-response
uncertainty, distinct credentials, unauthorized access, exact evidence amounts,
success replay, immutable accounting, partial and full refunds, supplier
liability versus explicit loss on already-paid components, cancellation before
claim, payout fencing, travel credit reconciliation, dispute debit/loss/recovery,
outbox and RLS. Existing tests retained.

Upgrade test note: a shared Cargo target reused artifacts from the stage 10
workspace and caused an admin CLI retry to fail at build/cache resolution.
The actual stage 11 full workspace tests and lint had already passed before
that cache collision. The separate populated upgrade was verified directly by
transactional psql (not SQLx migration bookkeeping), then grants and audits.
Use an independent build cache per checkout in CI. No production upgrade was run.

Not run this delivery: external Stripe sandbox credential test; live refund/
chargeback submission or signed refund event ingestion; fresh dependency audit,
release optimization build, Docker/Compose runtime, actual GitHub workflow,
production backup recovery or load testing. Cargo.lock and all previous
migrations preserved; CI retains dependency audit, release/container build gates.
No external partner integration or compliance claim.

## Block 12 — Merchant & Partner API (historical)

Base: verified preceding 111-file Block 11 tree. Rust 1.94.0 and PostgreSQL
16.13, isolated disposable local test environment. Existing sources, fixtures
and test-only adapters are not evidence of live bank operation.

| Verification | Actual result |
|---|---|
| cargo fmt --all -- --check | Passed |
| cargo test --workspace --locked --all-targets --all-features -- --test-threads=4 | 70 passed, 0 failed, 1 ignored (requires explicit Stripe sandbox credentials) |
| cargo clippy --workspace --locked --all-targets --all-features -- -D warnings | Passed |
| SQLx migration upgrade, 0012 on populated stage-11 DB clone | Passed via actual admin migrate; minimum runtime grants reapplied |
| Independent SQL integrity audits infra/*-integrity.sql | All executed successfully, including the new organization/partner audit |
| OpenAPI contract | 62 paths, 69 operations, 961 local references resolved, 116 checked JSON Schemas; 50 previous paths identical |
| Stored organization and event responses | 24 organization records and 18 projected notices validated against their strict schemas |
| Existing crypto dependency | Only client dependency references to already-resolved ring and hex added; no version changes |

New end-to-end DB/HTTP test uses two tenants and two partners within one managed
tenant. It verifies initial pending admission denial, KYC requirement, separate
reviewer, stale revisions, registration replay, cross-tenant access denial,
credential issuance before/after approval, immutable partner binding and
revocation, concurrent daily draft limit, independent authorization headroom,
missing-plan rejection, pinned margin policy including over-cap adjustment,
test adapter capture, confirmed settlement allocation, partner-specific
notifications and financial reports, successful evidence-recorded refund,
return notice isolation, suspension and stable same-key draft replay.
Additional domain tests verify exact maximum margin computation at i64 bounds,
duplicate currency rejection, date bound and review expiry/KYC. SDK test
authenticates the exact raw webhook payload, expected partner/key, timestamp
and tampering; another partner feed is rejected. Earlier tests retained.
The database was upgraded from an actual Block 11 SQLx-migrated populated test
database, not an empty schema simulation. During development one over-cap
settlement case returned 400 rather than expected state conflict; corrected
specific merchant policy mapping, then repeated migration and tests on a
separate clone, final suite passed. All generated output and test database data
are excluded from ZIP.

Not performed: real KYB/KYC or external bank credential integration, live
signed webhook delivery and receiver persistence, dependency advisory audit
refresh, optimized release/container build, GitHub Actions run, production
load/backup/restore/deployment and independent security or compliance review.
The existing CI gates are retained including dependency audit and release build.
No provider live access, real funds or certifications. Existing legacy tenant
behavior is preserved intentionally; no legacy merchant migration was attempted.

## Block 13 — Checkout & Financial Intelligence (current)

Base reconstructed from the cumulative Block 09 and incremental Blocks 10–12.
Actual static checks: TOML and YAML parse; 66 OpenAPI paths and 73 operations;
all 62 previous paths unchanged; 1012 local references resolved; 123 JSON Schema
definitions checked; 28 credential roles match the new migration; all 12 earlier
migration files byte-identical. See incremental manifest and ZIP integrity check.

Written but NOT executed: checkout expiry and period domain unit tests, HTTP/DB
integration test (tenant isolation, idempotency, disabled routes, role gates,
immutability, lifecycle status), and extra analytics assertions in existing
merchant integration scenario. No tests are claimed passed for Block 13.
Rust/Cargo/rustfmt, PostgreSQL and Docker are absent; toolchain host DNS resolution
failed. Compiler, formatting, Clippy, actual migration and runtime security
checks, dependency audit, release/container build and external sandbox were not
run. The earlier Block 12 test report is historical and not proof for this code.
The original CI gates are retained, with an additional checkout SQL audit.
Run `cargo fmt --all` and all CI checks before merging or deploying.
