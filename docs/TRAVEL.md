# Travel Payment Engine — Block 10

## Boundary and invariants

Kepler Payments is not a booking, inventory, ticketing or journey engine. It holds a
tenant-scoped immutable financial contract for an existing booking, including a stable
UUID (`booking_id`), external booking reference, package, optional journey, agency,
group, corporate and invoice references, traveler count, authoritative price reference,
and priced components (supplier services, operator commission, processor fee, platform
margin, contractual refund reserve). No names, passport data or payment card data are needed.

Component budgets are declared as nonnegative integer strings in currency minor units.
Every contract, component, installment and attempt has one currency. Cross-currency
conversion is a separately authorized Block 08 accounting operation; never sum
different currencies or automatically apply an FX quote. Each component has a dedicated
Block 09 liability account (including margin clearing) and supplier/partner reference
where applicable. Collection account is a separate unassigned asset account. Account
mapping is validated in PostgreSQL. Dates are UTC with microsecond precision.

A single payment uses one `full` installment; staged contracts use `deposit`, zero or
more intermediate `installment` entries, and `final`. Distinct increasing deadlines
and explicitly priced shares conserve each component budget and total contract amount.
Supports 2–32 components, 1–16 installments, 1–10000 travelers. Family and group
require at least two people; group requires its group reference, corporate requires
corporate and invoice references. Reports describe fulfillment/cancellation quantities,
not payment, settlement eligibility or booking confirmation. No duplicate booking
engine, checkout frontend, actual payout, automatic contract extension or external claims.

## Workflow

1. Backend persists mapping from its external booking ID to a stable UUID, binds tenant,
   validates ownership, authoritative quote, traveler scope, deadline and all component
   amounts. Provision appropriate ledger accounts and a `travel_operator` credential.
2. `POST /v1/travel/contracts`: register canonical contract once, before any payment
   intent for that booking. Store original idempotency key across retries. Existing
   generic intent bookings remain untouched; migrate historical bookings only after a
   separately designed and reconciled import. Do not remap a registered booking.
3. `POST /v1/travel/bookings/{id}/attempts` with `{"installment_id":"..."}`.
   The engine derives remaining amount and fixed split from stored positions (including
   zero-valued components); client cannot submit an amount. One active intent per
   installment; receipt contains draft intent and exact frozen `settlement_plan`.
   A draft alone is never evidence of money.
4. Using separate `settlement_operator`, create Block 09 plan at
   `POST /v1/payment-intents/{intent_id}/settlement-plan` with the exact returned
   `settlement_plan`. Database rejects modified rules, references, accounts or amounts.
   Plan must exist before any authorize/capture command. No bank request at issue time.
5. Separate `payment_operator` submits lifecycle command and routes; an authorized
   executor performs only supported provider operations. Existing Block 06 recovery
   handles unknown outcomes. No new authorize command after deadline; previously
   accepted commands, capture/cancellation and reconciliation may finish safely after
   deadline. A draft expired by deadline can be canceled through lifecycle. A new
   schedule amendment/extension is not yet implemented.
6. Using Block 09 funding, allocate each confirmed capture to frozen plan. Until all
   confirmed captures are allocated, new travel attempts for that booking are blocked.
   Once earlier attempt is definitively terminal and fully allocated, a different key
   can create a fresh attempt for remaining amount before deadline; unknown, requires
   action, in-flight and partially captured open authorizations are not final. A
   different installment can be active concurrently if no unallocated capture or credit.
7. Read `GET /v1/travel/bookings/{id}` for component schedules and actual allocations.
   `GET .../events?limit=5&after=UUID` gives immutable record pages by UUID, not a
   chronological or reliable change feed. Inspect audit timestamp for history; use
   transactional outbox for incremental notification (UUID cursor may miss concurrent
   inserts behind cursor; rescan for a complete snapshot).
8. After all attempts terminal and fully allocated, record authoritative evidenced
   reductions `POST .../reductions` by installment/component. No reduction exceeds
   original less prior reductions. Unpaid cancellation reduces future payable amount.
   Paid cancellation creates `credit_required_minor`, blocks further attempts, does
   not move money or post an invented refund. Block 11 records independently
   verified successful refunds against that credit; see [REFUNDS.md](REFUNDS.md).
9. Report `POST .../service-reports`: cumulative fulfilled and canceled quantities
   cannot decrease or exceed contract units. No automatic price multiplication,
   cancellation amount, payout eligibility or fulfillment from a provider charge.
   Settlement release and actual obligation adjustments remain under Block 09 roles;
   no travel settlement adjustment while capture remains open/unallocated.

Position formula per installment and component (Block 11):
`net = original - reduced`, `net_captured = captured_allocated - refunded`,
`due = max(0, net - net_captured)`,
`credit_required = max(0, net_captured - net)`. `refunded_minor` is optional and omitted when zero. Confirmed but not yet allocated
is presented separately by installment. Historical captured allocation uses original
immutable funding lines, not later settlement reclassifications. None of these fields
represents available cash, bank balance, confirmed supplier service or refund completion.

## Reliability and access

New roles `travel_reader` (read only) and `travel_operator` (register, issue, reduce,
report/read). Separate roles required for accounting, actual provider operations and
outbox delivery. Each mutation allocates an ID, idempotency key, SHA-256 request hash,
audit actor, correlation/request ID and DB timestamp. Same operation/key and canonical
request returns original immutable response, changed request returns conflict. Evidence
references unique per booking and record kind. RLS, FK, immutable triggers and
booking-scoped advisory lock protect data and concurrent admissions. The lock is
shared with generic intent insert, lifecycle and settlement plan/funding/adjustment
guards, preventing races without globally serializing bookings. Direct managed
intent creation fails even with a normal intent writer credential.

`travel.changed.v1` uses existing leased transactional outbox: resource_id = booking
UUID (not an intent), payload = `{kind,record_id,booking_id,intent_id}` (intent nullable).
Consumer must discriminate event_type, deduplicate by event ID, process durably and
ACK using existing leasing contract. Original draft, lifecycle and settlement events
remain unchanged. No PII in event.

## kepler-backend compatibility

Reviewed supplied snapshot `01-kepler-backend-main.zip` (dc072ca8c5b9faf96a3f27e4293dfaf82ae93e13).
The booking fixture uses TEXT IDs, `plan_id`, `total_cents INTEGER`, traveler count
and payload JSON. Journey/booking identity code uses TEXT references and pricing
snapshots. Persist a stable backend-owned mapping from these IDs to payment UUIDs;
never coerce arbitrary strings to UUID or create a fresh UUID for every attempt.
Use opaque refs matching `[A-Za-z0-9_.:-]{1,128}` (encode or map other IDs server side).
Store backend approved quote, component prices and currency transactionally before
calling Payments. Existing fixture package HTTP preview prices are not a sealed
quote authority; do not accept mobile-supplied price or compute cents from float.
For current verified USD cents, map exact integer cents directly. Other currencies
require verified minor unit semantics and currency-tagged quote before activation.
No changes made to backend or mobile repos, no assumption about their live schemas.
The SDK exposes typed travel_* methods, or use OpenAPI REST. No live service test,
Cloudflare changes, provider agreement, legal approval or provider credentials.

## Upgrade, rollback, operational checks

Apply only the stage-10 overlay to existing stage 09 working tree, preserve unchanged
migration files and lockfile. Stop writers/drain workers, backup + test restore,
apply migration 0010 as migration owner, reapply runtime grants, deploy matching
binary after CI. Migration adds travel record/view/guard schema and extends the
existing outbox (generated column and FK; table rewrite/lock can take time on large
databases, benchmark on production-sized staging). After deployment run
`psql "$ADMIN_DATABASE_URL" -f infra/travel-integrity.sql` plus previous audits.
Never roll back by dropping records or rewriting migration; if rollback required,
disable travel admission and deploy a corrected compatible build, or restore
only under an approved reconciliation/incident recovery procedure. Prior binaries
do not understand travel events and cannot be assumed safe with managed bookings.
No production data accessed.
