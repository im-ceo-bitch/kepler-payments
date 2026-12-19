# Block 13 — Checkout & Financial Intelligence

## Boundaries and integration

This is a private server-to-server checkout session API, not a hosted payment
page, payment form or bank adapter. `kepler-backend` remains responsible for
end-user authentication, booking ownership, pricing and access to the session
ID. Never ship Kepler/Cloudflare credentials to iOS, Business or browsers.

1. Create an intent using the existing backend-approved quote, or issue an
   attempt using Travel Engine for a registered booking. Prepare the existing
   settlement plan where required. Never create a second intent to renew a session.
2. With `checkout_operator`, POST `/v1/checkout-sessions` with a stable
   Idempotency-Key, correlation UUID and `{"intent_id":"...","country":"UZ",
   "require_partial_capture":false,"max_risk_bps":1000}`. Country and risk
   constraints must be supplied by the trusted backend, not arbitrary app input.
3. Money is taken from the immutable intent. A session is valid for 15 minutes
   according to PostgreSQL time. Repeating the same key and identical request
   returns the immutable original session (even if expired/started). A different
   payload for the same key conflicts. A new key may renew an expired session
   only while the original intent has never progressed. There is no new booking,
   charge or financial posting. One open session per intent is enforced under
   the existing lifecycle lock by Rust and a DB trigger. Session rows include
   actor, request and correlation IDs; no card data or provider credentials.
4. GET `/v1/checkout-sessions/{id}` returns open/expired/payment_started plus
   actual lifecycle status. Payment_started includes canceled/declined/unknown;
   it does NOT imply payment success. Expiry never expires or cancels a bank
   authorization. The UUID alone grants no access.
5. GET `/v1/checkout-sessions/{id}/payment-methods` returns a snapshot of eligible
   configured methods only, using the same routing policy/capability/risk/health
   evaluator as the existing routing engine. A suspended managed merchant, or
   closed session, cannot request a preview. An empty list is legitimate.
   The preview does not reserve a route or check every payment admission gate;
   it is not a token or permission to dispatch. Backend must use the same trusted
   country and risk context for the subsequent payment command and routing plan.
6. For execution, retain the existing `payment_operator` / executor separation,
   routing decision, provider-issued tokenization and unique dispatch claim.
   Existing payment command API remains independent; checkout expiry does not
   cancel queued/in-flight operations. All original limits and settlement plan
   checks apply at command and dispatch. Unknown operations are reconciled, never
   reissued merely because a session expired. No new public execution endpoint.
7. Backend consumes existing lifecycle Outbox events. No new event is emitted
   for a nonfinancial checkout session; it is a recoverable API read model.

## Financial Intelligence

`GET /v1/financial-intelligence/summary?from=2026-12-01&until=2027-01-01`
requires a separate `financial_analyst` credential. UTC half-open interval,
1–366 days, flows clipped to statement time. Each currency is independent.
No aggregation across currencies, conversion, or floating-point arithmetic.
The source is PostgreSQL; a single SQL statement gives one consistent snapshot.
All amounts are exact decimal strings in minor units. Zero-data tenants return
an empty array. No booking identifiers, PII or external bank references are returned.

| Field | Definition |
|---|---|
| drafted_minor | Intent nominal amounts created during period, not revenue |
| captured_minor | Successful provider-evidence capture amounts during period |
| refunded_minor | Evidence-recorded refunds with compensating journal |
| dispute_debited_minor | Recorded chargeback debit with journal |
| dispute_recovered_minor | Recorded dispute recovery with journal |
| partner_paid_minor | Evidence-recorded settled payout amounts |
| gross_processor_fee_allocated_minor | Original processor-fee funding-line allocations in period, not actual bank fees or net fees |
| gross_platform_margin_allocated_minor | Original platform-margin funding-line allocations in period, not profit or net revenue |
| current_partner_liability_minor | All-time accrued partner allocations less paid and returned liabilities |
| current_partner_reserved_minor | All-time reserved payout portion of current liability |
| current_partner_refund_held_minor | All-time liability held against open refund/dispute |
| current_partner_unreserved_minor | Remaining accounting liability after both holds, not bank funds or executable payout eligibility |

Current obligations are measured at `as_of`, NOT at the requested period end.
Historical net margin, actual bank balance, verified processor fees, aging,
external statement reconciliation and multi-tenant consolidated analytics are
not implemented here. Never present these metrics as regulatory statements.

## Migration and release

Apply migration 0013 with migration owner, then reapply `infra/grant-runtime.sql`.
The migration adds one append-only RLS table and five period indexes. No existing
migration is edited. Building indexes may briefly lock writes on large tables;
plan an approved maintenance window. No rollout was performed. Runtime startup
checks the new table and its three triggers. Update service and strict SDK
context together, then issue distinct checkout_reader, checkout_operator and
financial_analyst credentials using the existing admin CLI.

Before merge/deploy, run `cargo fmt --all`, review the diff, and run the original
CI gates including locked build, strict clippy, all tests and actual migrations.
The checkout integrity SQL is now included in CI. The execution environment for
this update had no Rust toolchain, PostgreSQL, Docker or accessible toolchain
registry. Formatting, compilation and migration execution remain unverified.
