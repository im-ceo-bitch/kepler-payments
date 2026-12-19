# Refund & Dispute Engine — Block 11

## Boundary

The service maintains an immutable, tenant-scoped return case and its revisioned
events, separately from the original Payment Core capture lifecycle. A payment
capture remains historical gross capture; it is not rewritten. A refund request,
approval, claim or pending event is not money movement. Stripe and other adapters
are not wired to execute refunds in this release. Only a trusted recorder may
post independently verified partner evidence. A case cannot create a bank refund,
chargeback, reserve account, consumer wallet or supplier clawback.

## Admission and accounting

A case requires a terminal captured/partially captured payment with all confirmed
captures allocated to its immutable settlement plan and an original bound route
and provider payment reference. Use the original funded component IDs and exact
minor-unit decimal strings. Shares are unique, positive and sum exactly to the
requested amount. Currency must match the original capture. Use the capacity
endpoint before creating a case; the database revalidates all capacity under a
tenant settlement lock and, when associated with travel, the booking lock.

Per component:
- gross captured = sum of original funding shares;
- available for return = gross captured minus held cases minus debited/returned cases;
- free liability = accrued minus reserved settlement payout minus paid minus
  liability held for returns minus liability already returned.
- Held: requested, approved, claimed, unknown, pending, opened.
- Debited: succeeded, debited, lost.

Allocate against free liability first. A previously paid/reclassified component
can have less free liability than its original funded amount. An uncovered amount
requires an explicit same-currency, non-counterparty expense account. Finance
must review reclassification and contractual recovery outside the engine before
accepting a loss. A successful refund/debit posts **debit component liability
and/or loss expense, credit the original collection/clearing asset**. When an
already debited dispute is won or recovered, the engine posts its exact inverse,
never edits the prior journal. The journal shares the transaction with case event
and outbox. No independent generic journal may use the reserved
`kepler.returns.v1` source or reverse a return-owned journal. Direct DB writes
are fenced by constraints, immutable records, RLS, and deferred balance checks.

For travel, first record an authoritative booking reduction. A voluntary refund
may not exceed the resulting component credit, less already held voluntary returns.
A confirmed voluntary refund reduces that credit and contributes to the separately
reported `refunded_minor` without changing gross capture. Unresolved refund or
dispute (including lost dispute pending recovery) fences travel admission and
new authorization/capture. A dispute is not a voluntary booking reduction or refund.
Settlement payout/adjustment capacity is automatically fenced where applicable.

## Roles and state machine

Separate service credentials:
- `refund_reader`: read capacities, case, history and lists.
- `refund_operator`: create refund, uniquely claim approved refund, read.
- `refund_approver`: approve/cancel an unclaimed refund, read.
- `refund_recorder`: record external evidence, mark unknown, open/advance disputes, read.

Provision via the admin CLI using dedicated service identities. Never expose any
return case mutation to mobile clients or assign these roles to a general booking
service. The approver must be a separate actor. A claim is a durable fence, not
permission to resend on retries. Require additional operational authorization and
provider-specific controls before any external execution.

Refund: requested → approved → claimed → pending / unknown → succeeded / failed.
Approve then claim, never claim twice or cancel after claim. requested/approved
may transition to canceled. Pending/unknown observations may repeat with distinct
verified evidence. Failed must mean authoritative definite no money movement;
timeouts and transport errors must remain unknown. Only succeeded creates the
refund posting. For split execution/partial outcome, reconcile the original
operation, do not force a full terminal state.

Dispute: opened → debited → lost / won; opened → lost / won is also allowed.
Lost → recovered on authoritative full financial recovery. A debit or loss
without previous debit posts once; loss after debit posts nothing new.
Winning before debit releases held capacity. Winning after debit requires
verified financial restoration and posts the inverse; do not equate a legal
decision with money returned. A lost dispute remains accounted as a debit.
Recovery posts the inverse once.

## API v1

| Method | Path | Purpose |
|---|---|---|
| POST | /v1/refunds | Create immutable refund |
| POST | /v1/disputes | Open case with external evidence |
| POST | /v1/returns/{id}/commands | Advance state |
| GET | /v1/returns/{id} | Current case view |
| GET | /v1/returns/{id}/events | Revision-ordered immutable history |
| GET | /v1/payment-intents/{id}/return-capacity | Component-level available capacity |
| GET | /v1/payment-intents/{id}/returns | Case list |

See `openapi/v1.yaml` for all JSON fields, limits, errors and status codes.
Use Bearer credential, X-Correlation-ID and a durable Idempotency-Key for POST.
Same key and canonical payload return the original immutable response with
Idempotency-Replayed: true (200); new case/event 201. Changed payload conflicts.
Return creation keys are scoped to tenant+kind, command keys to tenant across
cases. Read current state after replay; the create response is the immutable
case, not a mutable state snapshot. Events use after=revision (default 0,
limit 1–32); case list after=UUID (limit 1–10; rescan to include concurrent
inserts behind the cursor).

Example request (replace symbolic UUIDs with actual IDs):
```json
{
  "intent_id": "11111111-1111-4111-8111-111111111111",
  "money": {"amount_minor": "10000", "currency": "USD"},
  "shares": [{"component_id": "22222222-2222-4222-8222-222222222222", "amount_minor": "10000"}],
  "loss_account_id": null,
  "reason_ref": "booking-reduction-123",
  "opening_evidence": null
}
```
Approve with {"kind":"approve"}, then claim with {"kind":"claim"} using different
roles and keys. A recorder can mark unknown with {"kind":"mark_unknown"}.
All provider evidence commands require an evidence object containing route_id,
payment_ref (original authorization reference), external_ref (stable provider
refund/dispute identifier), evidence_ref (unique provider observation identifier),
money (exact original case amount and currency), observed_at (UTC timestamp with
microsecond precision). For dispute opening attach the same model as
opening_evidence. Do not put raw sensitive documents into references.

The engine pins evidence to the original route and payment, verifies exact amount
and currency, rejects cross-case reference reuse, duplicate distinct submissions,
out-of-order observed timestamps and illegal state changes. These are consistency
checks, not cryptographic proof that the bank generated the evidence. Recorder
must independently query or verify authentic statements before calling this API.

## Operational integration

The authorized financial operator must persist the case ID and claim result
before considering external submission. A retried claim response is never a new
dispatch; even if a crash occurs before network send, treat an ambiguous
submission as unknown until the original provider can establish the result.
Use a provider idempotency mechanism only if documented and available; do not
invent endpoints, retry rules or switch banks. Provider execution is not enabled
by this block. A loss/late debit that overlaps committed/held return capacity,
an unsupported currency, or unallocated captures must be escalated to a controlled
reconciliation incident rather than forced into a false success.

The Rust SDK exposes return_create, return_command, return_case, return_events,
return_list, return_capacity. Update strict consumers together with service:
new outbox event types refund.changed.v1 and dispute.changed.v1 carry case_id,
intent_id, event_id (null on opening), status, revision; resource_id is intent_id.
Read current state using a read credential, deduplicate by outbox ID, and
ignore older revisions after a newer state was applied. A notification is not
bank evidence. Settlement and Travel read models add optional zero-omitted exact
minor-unit fields; older strict decoders need the updated SDK.

## Upgrade and limits

Overlay stage 11 only onto exact stage 10. Pause writers and delivery workers,
take and verify backup, apply migration 0011 via admin migrate, reapply runtime
grants, deploy matching SDK/service/consumers only after CI, audit with
`psql "$ADMIN_DATABASE_URL" -f infra/refund-integrity.sql` plus earlier audits.
Do not rewrite or remove existing migrations. Namespace collision is a migration
blocker; reconcile before proceeding. Do not roll back by deleting journals or
cases; disable admission and repair forward under incident controls.

No actual provider refund initiation, signed refund/chargeback webhook mapping,
provider-specific recovery lookup worker, dispute submission/evidence appeal,
fee/FX handling for disputes, partial recovery of a single case or unmatched
chargeback ingestion is implemented here. Multiple separate cases support
partial refunds against the original capacity. Fully allocated terminal
captures only; unsupported external outcomes require reconciliation. No bank
credentials, real money, production deployment, security certification or legal
authorization. Storage remains PostgreSQL behind the existing Cloudflare gateway.
