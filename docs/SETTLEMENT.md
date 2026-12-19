# Block 09 — Partner Settlement & Split Engine

This module calculates obligations and records verified financial events. It is not a
bank account, wallet, escrow service, payment instruction API, or payout executor.
It does not initiate real money movement. Activation requires the contractual operating
model, partner onboarding, provider agreements, approved chart of accounts, independently
verified source evidence and operational reconciliation. No actual iumrah cloud database
or kepler-backend integration is changed.

## Contract and accounting model

- One immutable split plan per existing payment intent; linked to existing booking_id.
  Components reference opaque external supplier/package IDs. The Package/Journey
  Engine owns price, service and cancellation data; no second booking engine.
- Create the plan before the first successful capture. Amount/currency come from the
  immutable intent, never from the plan or capture-allocation request. Historical
  captured intents are not silently backfilled: review a separate reconciliation plan.
- Each plan has 2–32 unique components and distinct liability accounts in the intent
  currency. Payable components (supplier, operator commission, processor fee) require
  the corresponding partner ID, due date and matching ledger counterparty. Platform
  margin and refund reserve are internal liability/clearing positions, not withdrawable
  partner balances. Margin here is a deferred allocation, not recognized revenue.
  Actual accounting policy and income/expense recognition require finance approval.
- Rules: fixed minor units; percentage of immutable total in basis points (0–10000),
  rounded down; at most one designated internal remainder. No implicit residual or
  conversion. Budgets sum to the intent total. Amounts are canonical decimal strings
  over JSON; i64 with i128 intermediates in Rust; SQL aggregate NUMERIC, no floats.
- Funding references an immutable successful capture provider-evidence event from
  a registered route with a recovery job. Authorization, unknown/pending/failed
  operations or unbound history cannot create funding. Multiple captures allocate in
  evidence order; the same event cannot fund twice, regardless of key.
- Allocate each capture proportionally to remaining budgets, using integer largest
  remainder (descending fractional remainder, UUID asc tie-break). Historic allocation
  never decreases because of a later deposit; full capture exhausts budgets exactly.
  Adjustment first transfers unaccrued budget, then accrued unpaid/unreserved
  liability via compensating journal. Total conserved; not a refund or payment reduction.
- Allocation ledger: debit configured collection processor receivable/clearing asset,
  credit component liability accounts. This measures an internal allocation and
  processor obligation, NOT funds received into a bank. Reclassifying accrued
  obligations debits old liability and credits target liability. Confirmed external
  payout debits matching partner liability and credits disbursement asset.
  No journal for hold/release, preparation, approval, unknown or unexecuted cancellation.
  Configure distinct receivable and bank assets. Do not also recognize the same
  capture through a generic ledger writer.

### Example for USD 1,500.00

| Component | Rule | Budget minor | First capture 60000 | Second capture 90000 |
|---|---|---:|---:|---:|
| Supplier services | fixed 100000 | 100000 | 40000 | 60000 |
| Operator commission | 1000 bps | 15000 | 6000 | 9000 |
| Processor fee | fixed 3000 | 3000 | 1200 | 1800 |
| Platform margin | remainder | 32000 | 12800 | 19200 |
| Refund reserve | fixed 0 | 0 | 0 | 0 |

The first capture accrues 60000 in obligations; the second accrues 90000.
A room cancellation worth 10000 may move that amount from supplier to refund reserve
if not reserved or paid. This changes liability allocation, not a completed refund.
Refund execution and dispute accounting are Block 11.

Positions distinguish four things:
- budget — commercial split earmark; can be unaccrued;
- accrued — recognized allocation of confirmed captures net of reclassification;
- reserved — amount in prepared/approved/unknown payable batches;
- paid — amount recorded after independently verified external payout.

Free accrued liability = accrued - reserved - paid - refund_reserved - returned_liability (Block 11), NOT liquid bank cash. The two return fields are optional and omitted when zero. See [REFUNDS.md](REFUNDS.md). Require
service release, due date, approved payment policy and reconciliation of actual funds
before undertaking any payout outside this service.

One plan has one currency. Deposits or staged payments can reference one booking with
separate intents/plans; backend must ensure each represents the correct deposit, not
duplicate the full price. Components from multiple plans in the same currency and for
one partner can be collected into a batch (1–32 lines). Different currencies have
separate plans/batches, never net cross-currency amounts. Block 08 records verified FX
in two currencies, not automatic partner conversion. The backend/finance workflow
must explicitly determine the payable currency and conversion accounting. Cross-currency
obligation transformation is not supported in this block.

## Permissions and workflow

Separate service credentials and independent actors; settlement roles do not have
general ledger-posting authority. Never expose credentials to mobile apps or partners.

| Role | Operations |
|---|---|
| settlement_reader | read tenant-scoped settlement resources |
| settlement_operator | create plan, allocate verified capture, adjust, prepare batch |
| settlement_approver | release or hold components, approve batch, cancel verified unexecuted batch |
| settlement_recorder | mark approved batch unknown, record independently verified execution evidence |

Create accounts using existing ledger_writer. Provision roles with kepler-payments-admin
credential-issue TENANT_UUID ROLE DAYS. Use separate identities, not multiple tokens
belonging to one human. Credential separation is enforced; human identities and
beneficiary approval require separate governance and are not verified here.

1. kepler-backend validates quote and ownership, creates draft intent. Trusted
   settlement operator calls POST /v1/payment-intents/{id}/settlement-plan.
2. Actual authorization/capture goes through the prior provider adapter boundary
   in the proper environment. Observe confirmed lifecycle history. Persist capture
   event ID and idempotency key. POST /v1/settlement/plans/{id}/funding with
   {"capture_event_id":"UUID"}. No caller amount or currency is accepted.
3. On contract/service change use /adjustments with from/to component, amount and
   opaque reference. Use /releases with component, eligible boolean and fulfilment
   or contractual evidence reference. Only checker may release.
4. For eligible, due, free accrued amount create POST /v1/settlement/batches.
   Include partner_id, currency, disbursement_account_id and lines
   (plan_id, component_id, amount_minor). Repeated lines rejected. Merely reserves
   amounts; prepare/approve is not an assertion of liquidity.
5. Checker uses POST /v1/settlement/batches/{id}/commands with
   {"kind":"approve","evidence_ref":"review-reference"}. Prepare/approve require
   eligibility and due date; hold before approval blocks approval. Hold after
   approval is a stop/incident signal to external finance workflow, not an undo
   of an already submitted transfer.
6. If an authorized licensed partner executes outside the engine, recorder may
   mark an approved batch mark_unknown when outcome is unresolved. Unknown retains
   reservations forever until verified disposition; no automatic release or fallback.
   Only independently verified nonexecution justifies checker cancel_unexecuted.
   Never cancel after timeout simply to retry. Confirm verified exact amount and
   currency, canonical trusted evidence source/ref, occurred_at (UTC microsecond
   precision, after approval, not in future). Source/ref pair unique per tenant.
   Finance must govern canonical evidence namespace; arbitrary aliases for one bank
   are not allowed. Confirmation atomically posts journal and converts reservation to
   paid. Partial/mismatched external payout cannot be confirmed as full; remain unknown
   and reconcile manually rather than split/retry it.
7. Get plan/by-intent, get funding/adjustment/release by immutable record ID, batch
   with event history and batch list by partner/currency with UUID ascending cursor.
   Plan history records are retrievable by outbox IDs; full finance SQL audit is
   available. All writes require Idempotency-Key and support X-Correlation-ID.
   201 new commit; 200 original replay; 409 conflicting key/state. On ambiguous
   transport, retry exact original key/request. 400 invalid input; 403 role; 404
   missing tenant resource. Keys scoped per tenant/operation with path IDs in hash.
   Replay returns original record, not refreshed positions.

Batch states: prepared → approved → unknown → settled/canceled;
approved → settled/canceled; prepared → canceled. Terminal records immutable.
Settled means finance recorded trusted evidence, not that Kepler transferred money.
No automatic execution, payout retries, provider status polling, or actual partner
bank adapter is implemented here.

## Reliability and integration

Nine append-only tables with RLS, immutable headers/children, foreign keys and
deferred journal/position checks. Per-tenant advisory transaction lock serializes
settlement writes, including batches spanning plans. Plan creation additionally
locks lifecycle intent. Different tenants operate concurrently; busy tenant
throughput needs measurement and can later be improved with ordered component locks.
PostgreSQL remains financial truth; no in-memory balances or Cloudflare D1 duplication.

Deferred triggers publish settlement.changed.v1 transactional outbox event per
affected intent for every successful new header (not on replay). The transport
preserves resource_id=payment intent ID, payload kind, record_id, intent_id,
plan_id, batch_id (one of latter may be null). Batch notifications reference batch
and related intent. No provider secrets or evidence references are copied. Consumer
deduplicates by (tenant_id,event ID), durably persists before ACK, fetches latest
settlement state using separate reader token instead of trusting notification
order. Upgrade strict consumers BEFORE enabling settlement writes. SDK methods in
crates/client, OpenAPI documents all 13 new operations; actual backend unverified.

## Deployment and audit

Stop previous writers, verify backup, apply 0009 using owner CLI. Migration rejects
pre-existing reserved journal namespace. Reapply infra/grant-runtime.sql, verify
readiness as non-owner, run infra/settlement-integrity.sql and prior audits. All
violation queries must return zero rows. Monitor confirmed capture events with
configured plans but missing funding; alert if expected allocation does not occur.
Explicit allocation after reliable lifecycle event prevents unreviewed recognition
for unconfigured plans. Stop writes and forward-fix if issues, no destructive down
migration or downgrade to a service unaware of settlement guards/outbox type.

External prerequisites: financial and merchant contracts, approved chart of accounts,
actual independently sourced bank evidence, liquidity reconciliation, compliance and
access-control review, external sandbox credentials, production load/recovery tests.
KYB/KYC, full travel context, refund execution, payout connector and bank reconciliation
are later blocks. Real provider connectivity and production approval are not claimed.

## Block 12 — pinned merchant contract

For managed tenants, new settlement plans require active merchant review, active registered payable partners, due date no earlier than configured delay from plan creation, and immutable margin cap. Subsequent adjustments cannot exceed pinned margin cap. Existing plans retain terms; suspension does not erase existing obligations. Partner report only describes own exact obligations. See [MERCHANTS.md](MERCHANTS.md).

## Block 18 — capture evidence discovery

GET /v1/settlement/plans/{id}/funding-evidence exposes successful capture observations and their immutable funding/journal association, paged by lifecycle sequence. Role/tenant scoped. Unallocated does not mean paid or settled cash; revalidate via the existing explicit funding command. See [banking activation](BANKING_ACTIVATION_18.md).
