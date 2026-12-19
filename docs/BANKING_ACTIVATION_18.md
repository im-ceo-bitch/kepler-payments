# Block 18 — Banking activation and end-to-end validation

Status: implementation and local integration candidate. External banking
activation is expressly **not** approved or enabled by this update.
Base: exact Block 17 source; independent PostgreSQL ledger. No new bank
capability is claimed, no live money is moved, and no real customer data
or production credentials are needed for the local tests.

## 1. Operator visibility after a capture

A travel attempt is a draft, authorization is not money received, and a
confirmed capture is not automatically allocated to the ledger. In Block 10
the travel engine emits its exact immutable settlement plan; create that plan
with the settlement operator before queueing authorization. Block 18 adds:

```http
GET /v1/settlement/plans/{id}/funding-evidence?after=0&limit=25
```

The dedicated settlement role (reader, operator, approver, or recorder) may
read its own tenant's plan only. Any other role receives 403; a plan from
another tenant is not found. Strict query fields; after>=0, limit=1–100.
Response is a typed CaptureEvidencePage (OpenAPI and Rust client
settlement_capture_evidence). Each immutable successful capture observation
includes the event UUID, operation UUID, lifecycle sequence, exact currency
and integer minor units, local observation time, and accounting state:

| State | Meaning |
|---|---|
| unallocated | Registered dispatch, binding and recovery record match exactly; no funding record exists. |
| allocated | The immutable funding and journal IDs exist, for the same plan/capture/amount/currency. |
| unregistered | Historical/local capture lacks the complete registered dispatch association; must not be funded. |

No provider payment token, raw response, instrument, external provider ID,
or secret is disclosed. Page by next_after (null means end observed in that
read). Read from after=0 again to refresh allocation statuses: the event ID
and sequence are immutable, but the accounting classification can change.
No locking/lease reservation survives the response. Listing is bounded and
takes the existing short settlement lock; it does not hold the lock across
external I/O. It is not permission to make a provider call or proof of
settled bank cash.

Inspect and allocate in lifecycle order. If allocated, read the referenced
funding record rather than writing a new one. If unregistered, stop and
escalate. If unallocated, an authorized settlement operator may explicitly
submit the existing command:

```http
POST /v1/settlement/plans/{id}/funding
Idempotency-Key: capture:CAPTURE_EVENT_UUID
Content-Type: application/json

{"capture_event_id":"CAPTURE_EVENT_UUID"}
```

Use the same key/body on retry, and query the page after an uncertain reply.
No new idempotency key, no fallback or direct journal posting. Existing
funding rules require order, capacity, the approved plan, and database
invariants; the discovery and command now share the same capture evidence
predicate (binding + dispatch claim + matching recovery record).
The write atomically posts exactly one double-entry journal; a different
key cannot allocate the same capture again. A locally observed provider
confirmation is neither a bank settlement statement nor a bank balance.

## 2. Isolated Stripe sandbox preflight

A registered, non-disabled route must point to the specifically approved
dedicated Stripe test account. Configure KEPLER_ENV=test or staging, an
isolated PostgreSQL *_test or *_sandbox database and runtime role, a
tenant-scoped payment_executor credential and test-only Stripe API key.
Never paste credentials into source, chat, shell arguments or logs.

```bash
cargo build --locked -p kepler-payments-service --features stripe-sandbox --bin kepler-stripe-sandbox
target/debug/kepler-stripe-sandbox preflight "$ROUTE_UUID"
```

This optional command shares the same sandbox/operator guards as dispatch,
lookup, recover and the isolated webhook listener. It verifies schema and
effective runtime grants, database suffix, credential role, tenant scoped
route, exact adapter manifest, test key syntax, TLS-only authenticated
GET /v1/account and account ID. It rechecks the registered route after
network I/O. It emits a structured positive report only on success.
It does not make a mutating call or establish write permissions.
The report explicitly says write_permissions_verified=false,
external_payment_test_completed=false, money_movement_enabled=false.
It must not be used as a production release gate by itself.

Provider contract remains pinned to 2025-06-30.basil. Provider capabilities
are USD card full authorize/capture/cancel and read-only lookup only.
The sandbox test uses the provider's documented pm_card_visa reference;
no live keys, funds or raw card numbers. Search is eventually consistent:
poll only, never infer absence or automatically submit a replacement.
Sources: https://docs.stripe.com/testing ,
https://docs.stripe.com/api/payment_intents/search ,
https://docs.stripe.com/api/payment_intents/capture?api-version=2025-06-30.basil ,
https://docs.stripe.com/api/accounts/retrieve .

## 3. Shared scenario and real external gate

The ordinary local test runs in a dedicated *_test PostgreSQL with an
integration-test-only provider fixture. It goes through the actual REST
router, transactional domain, recovery lease worker, accounting and outbox,
not a simulated financial database. Fixture state exists only in that test
binary. The same runner is executed by the existing **manual** Stripe
Sandbox Contract workflow when supplied an actual approved sandbox account
and test credentials: the external wrapper really invokes the Stripe
sandbox adapter, discards the reply and resolves via authenticated lookup.
No synthetic success is substituted for a bank result.

The scenario creates two separate exact 2000 USD minor-unit travel contracts
with two components (1500/500). One is fully captured and funded; the other
is authorized then canceled. It tests concurrent issue and dispatch, a lost
reply after every provider operation, read-only recovery, inability to
redispatch or create another attempt with an active unknown result, denial of
funding authorization/unknown evidence, cross-tenant and wrong-role reads,
one balanced journal for the captured booking, no journal for canceled hold,
settlement idempotency, exact travel summary, and all actual outbox events.
The test capture report compares authenticated lookup observations against
local evidence; it is not a separately imported bank settlement statement.
Existing partial-capture test checks funding evidence pagination and order.

Run ordinary local checks (test DB and grant setup as in OPERATIONS.md):
```bash
KEPLER_ENV=test cargo test --locked --workspace --all-targets --all-features -- --test-threads=4
```

Run external sandbox only on a new isolated migrated DB with no existing
tenant, verified runtime role, explicit test key and dedicated provider
account. The same existing workflow name and ignored test name are retained:

```bash
KEPLER_ENV=test cargo test --locked -p kepler-payments-service --features stripe-sandbox \
  --test foundation stripe_provider_sandbox_end_to_end -- --ignored --exact
```

The test verifies the provider account before inserting a tenant or making
mutating calls. Keep the DB/account if any part fails; inspect exact local
operation UUID and provider dashboard/lookup. Never erase unresolved claims
or rerun against the same booking to force a pass. There is no automated
retry of a mutating call. A new test run requires review of previous sandbox
state and a fresh test DB. Record actual Stripe outcomes; sandbox absence,
search propagation delay, decline and authentication-required scenarios
are not successful payments. In the external test, up to 24 five-second
read-only polls are allowed after each lost reply; absence is a failed test,
not a no-effect assertion. A sandbox test cannot establish merchant
eligibility, permitted regional acquisition or real provider settlement.

## 4. Independent backend wire check

Block 18 requires no changes to the Stage 06 + Block 17 backend.
For repeatable cross-repository verification, local-only opt-in export
writes three synthetic JSON artifacts (draft receipt, travel view and actual
leased REST outbox envelopes) outside the delivered ZIP. **Never** enable
this export for real payment data. With the previous backend overlay applied,
run in a disposable checkout:

```bash
# Payments repository, already migrated local *_test DB with runtime grants:
export KEPLER_LOCAL_B18_WIRE_DIR=/absolute/disposable/path
KEPLER_ENV=test cargo test --locked -p kepler-payments-service --features stripe-sandbox \
  --test foundation booking_to_capture_allocation_and_recovery_local -- --exact
# Copy the test only into a separate disposable backend checkout:
cp integration/backend-stage17/block18_wire.rs /path/to/kepler-backend/tests/block18_wire.rs
cd /path/to/kepler-backend
cargo test --locked --test block18_wire
# Remove only the copied test from that disposable checkout afterwards.
```

The harness uses actual backend Rust decoding, exact quote/receipt/summary
validation and the Block 17 SQLite D1 schema. Reordered and duplicated
leased envelopes must persist once, eventually associate to the correct
booking and leave the existing booking status unchanged. This rehearses the
cross-source wire boundary; no live Cloudflare Worker, Access or D1 is
invoked, and it does not assert end-to-end network transport or actual
booking paid-state transition.

## 5. Deployment and rollback

- Upload only the Block 18 Payments root-relative incremental archive after
  Block 17. No backend archive or changes to workflow configuration needed.
- No PostgreSQL migrations or runtime grants changed. All existing migrations
  and financial integrity checks remain mandatory. No new dependencies.
- Deploy only after normal CI/security/container gates; keep production money
  movement disabled. The optional new GET and sandbox CLI do not authorize
  production activity.
- Back up before release; rollback the application code if needed without
  deleting any immutable records. The new endpoint is additive; older
  clients need not use it. The Block 17 six-event decoder must not be reverted
  during normal outbox delivery.
- Actual banking activation still requires approved sandbox/account/credentials,
  successful external and live staging edge tests, actual legal/acquiring
  arrangements and separate reviewed production authorization. User-facing
  card token collection, 3DS and local acquiring rails are not implemented
  by Block 18.
