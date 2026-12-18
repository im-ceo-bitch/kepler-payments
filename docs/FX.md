# Block 08 — Multi-Currency Financial Engine

## Scope and architecture

The FX module extends the existing Rust service and PostgreSQL ledger. It does not execute
an exchange, place a currency order, hold funds or offer regulated FX services.

- **Rate publication:** verified directional major-unit rate, external source/reference,
  observation time, immutable revision and expiration. Configuration is owner-only.
- **Quote:** exact, immutable target amount and sub-minor rounding remainder for a source
  amount and explicit direction, with a short validity window. It is an internal quotation,
  not a bank quote reservation.
- **Conversion accounting:** dedicated finance credential records independently verified
  external conversion evidence and actual amounts. The original quote and both journals
  are bound to one accounting event. A quote can be recorded once.
- **Correction:** exact paired compensating journals; no recalculation, new rate, refund,
  external transfer reversal or deletion of the original evidence.

The Payment Core amounts and Kepler provider wire scaling are unchanged. No FX amount is
silently substituted into a payment: a trusted backend may obtain a quote and use it only
after business authorization. Bookings and supplier pricing remain kepler-backend's domain.
The existing currency set (USD, UZS, SAR, EUR, GBP, AED, KZT, TRY, IDR, MYR, BDT, JPY, KWD)
uses the existing accounting exponents: JPY=0, KWD=3, all other listed currencies=2.
Provider-specific wire units remain the responsibility of the Payment Protocol adapter.
No other currency is accepted without adding reviewed metadata and compatible migrations.

## Exact calculation

The directional rate is a reduced positive rational `N/D`: target **major** units per
one source major unit. Numerator and denominator are canonical decimal strings each in
1..=10^12, with gcd=1. No floats, automatic inverses, triangulation, assumed 1:1 rates or
default real-world bank rates. For source minor units A and source/target exponents S/T:

```text
exact_target_minor = (A * N * 10^T) / (D * 10^S)
whole = floor(exact_target_minor)
rounded = selected rule applied to exact quotient and remainder
residual = exact_target_minor - rounded
```

Rust uses bounded i128 intermediates; PostgreSQL independently validates every persisted
quote with exact NUMERIC integer division and modulo. Final monetary values are positive
i64 canonical decimal strings. Zero-rounded or overflowing results fail closed. Rounding
is explicit and immutable per quote: half_even (ties to even), down (toward zero for
nonnegative amounts), up (toward positive infinity). The residual numerator is signed,
denominator positive; both strings are exact target-minor-unit rational components.
For example a **synthetic** rate of 15/4 USD→SAR applied to USD 100.01 gives exactly
37503.75 SAR minor units, half-even rounds to 37504 with residual -100/400 = -0.25 minor
units. This is a test arithmetic example, not a current market quote.
Residual is retained for audit, not posted as a fraction of a currency's smallest unit.
The module does not invent FX profit, bank fees, spread, functional-currency valuation
or aggregate gains/losses; those require actual evidence and the accounting policy.

## Publish directional rates and register clearing accounts

Only a protected database-owner operator can publish a rate or register a clearing account.
The runtime account cannot insert, modify or delete either table. Publication appends a
revision for the exact tenant/source/target pair. Same source system/reference with the
same terms replays the prior revision; changed content conflicts. Older observations and
future/expired rates are rejected. A newer observation wins; when it expires no older
rate is silently reused. TTL is 30..=86400 seconds from source observation time. Date-times
are UTC or offset-qualified with at most microsecond precision; PostgreSQL is the time
authority. Source fields are opaque references, not secrets or unverified provider claims.

```json
{
  "source_currency": "USD",
  "target_currency": "SAR",
  "rate": {"numerator":"15","denominator":"4"},
  "observed_at": "2026-01-01T00:00:00Z",
  "ttl_seconds": 120,
  "source_system":"approved-rate-feed",
  "source_ref":"immutable-source-revision"
}
```

This example is deliberately historical and will be rejected today. Supply freshly
observed, independently verified rates and contract terms from an authorized partner or
reviewed market-data source. Do not publish the illustrative values as real rates.

```bash
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- \
  fx-rate-publish "$TENANT_UUID" rate.json
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- \
  fx-clearing-register "$TENANT_UUID" USD "$USD_CLEARING_ACCOUNT_UUID"
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- \
  fx-clearing-register "$TENANT_UUID" SAR "$SAR_CLEARING_ACCOUNT_UUID"
```

The clearing accounts are existing ledger asset accounts of their declared currency
without counterparties. Use dedicated internal FX clearing accounts. One immutable
mapping per tenant/currency; an identical registration is idempotent. This is accounting
configuration, not a partner bank account or balance. General ledger writers retain their
existing ability to perform separately authorized ledger adjustments; do not use manual
journals to impersonate FX operations. The `kepler.fx.v1` namespace is reserved for the
paired engine only. Rates and clearing configuration are immutable; a protected owner
operational process (and its external audit log) is required for individual approval of
configuration. Automated market-feed polling or commercial feeds are not configured.

## API / RBAC

All endpoints remain private via the shared Cloudflare Access ingress and independent
origin Bearer credentials. Use the existing X-Correlation-ID and Idempotency-Key headers.
Use distinct service identities:

| Role | Permissions |
|---|---|
| fx_reader | Read current/historical rate, quote, conversion and correction by identifier |
| fx_quoter | Read and create an internal quote; cannot post or reverse |
| fx_poster | Read and record or compensate FX accounting; cannot issue quotes or write arbitrary journals |
| ledger_writer / ledger_reader | Existing generic ledger duties; no FX endpoint permission |
| DB owner (offline CLI) | Review rate and clearing configuration; never share with runtime or client |

```text
GET  /v1/fx/rates?source_currency=USD&target_currency=SAR
GET  /v1/fx/rates/{rate_id}
POST /v1/fx/quotes
GET  /v1/fx/quotes/{quote_id}
POST /v1/fx/conversions
GET  /v1/fx/conversions/{conversion_id}
POST /v1/fx/conversions/{conversion_id}/reversal
GET  /v1/fx/conversions/{conversion_id}/reversal
```

A GET of a historical ID remains available even when expired. Unknown pair is 404,
stale latest current rate is 409, no active rate for new quote is 409. All writes
return 201 or 200 for exact idempotent replay (same original resource);
changed payload for the same key or duplicate business identity returns 409.
The SDK exposes all eight operations with role preflight, response contract checks,
bounded payload, correlation/request headers and quote recomputation.

Quote request (source amount and reference must be authenticated by the trusted backend;
nothing here validates a booking price):

```json
{
  "source": {"currency":"USD","amount_minor":"10001"},
  "target_currency":"SAR",
  "rounding":"half_even",
  "ttl_seconds":60,
  "reference_id":"12345678-1234-4234-8234-123456789abc"
}
```

An internal quote lasts at most 300 seconds and never outlives its published rate.
Same-key replay still returns the original rate, result and expiry after a rate change.
A new key requests a new quote. Quote issuance/publishing use a pair advisory lock.
The quote never calls a bank and reserves no funds.

## Record an independently confirmed FX event

Use only the finance integration credential. First verify an authentic external
statement or signed provider event outside this module (no such external connector is
implemented in this block). Record the verified actual amounts, exact occurrence time,
immutable evidence source/ref and asset account IDs. Amounts/currencies must exactly
match the quote; the external occurrence time must be within [quote.created_at,
quote.expires_at) and not in the future. Delayed evidence can be recorded after the
quote expires if the trusted occurrence time was inside the original window. A later
rate publication does not rewrite an existing quote. If actual external amounts differ
or occur outside the window, hold for reconciliation/manual accounting rather than
making up a match. Caller must persist original source evidence in the protected finance
evidence store; the FX record contains only the opaque reference, not sensitive raw data.

```json
{
  "quote_id":"12345678-1234-4234-8234-123456789abc",
  "source_account_id":"22345678-1234-4234-8234-123456789abc",
  "target_account_id":"32345678-1234-4234-8234-123456789abc",
  "actual_source":{"currency":"USD","amount_minor":"10001"},
  "actual_target":{"currency":"SAR","amount_minor":"37504"},
  "evidence_source":"approved-bank-statement",
  "evidence_ref":"verified-external-event-id",
  "occurred_at":"2026-01-01T00:00:10Z"
}
```

The request is an illustrative shape, not an authorization or executable current quote.
Each event generates two independently balanced, same-transaction journals:
- Source currency: debit configured FX clearing asset, credit source asset, exact source amount.
- Target currency: debit target asset, credit configured FX clearing asset, exact target amount.

The source/target asset accounts must belong to the tenant and relevant currencies and must
not be their respective clearing accounts. Clearing positions, ledger assets and obligations
remain distinct from available actual bank cash. No synthetic bank account balance, FX
liquidity check, funds hold, margin position or overdraft promise is created. The ledger may
represent negative book balances; this is bookkeeping, not a withdrawal.

A single transaction records the conversion and both journals, guarded by unique quote ID,
unique external evidence source/ref, unique idempotency key, RLS, composite currency/tenant
FKs, exact time/amount checks and deferred pair constraints. The latter verify required sides,
amounts, references, actor/correlation/request identity, reserved namespace and same transaction.
No intermediate half-post is visible. Concurrent same key returns the same receipt. A reused
quote or external evidence with a different key cannot post again. The generic ledger endpoint
cannot write the reserved namespace or reverse just one linked FX journal.

## Compensating correction

POST to the conversion reversal endpoint with a new idempotency key and
`{"reason_ref":"approved-accounting-correction"}`. The stored source/target journals
are reversed exactly, in one transaction. A unique conversion reference prevents a second
correction. This is a bookkeeping correction only; it neither cancels external evidence nor
reverses the original external exchange. Quote consumption is not released by correction.
To see original and correction, query both immutable resources and the existing ledger.

## Upgrade, verification, boundaries

Stop old writers/executors; retain a protected backup; apply migration 0008 through
kepler-payments-admin migrate, then reapply infra/grant-runtime.sql. The migration
preflights the new reserved journal namespace: if any historical journal already uses
kepler.fx.v1, stop for an accounting review rather than reinterpret it. Five new RLS
tables and additive guards leave all existing journals and other migrations unchanged.
Readiness requires enabled FX guards. Run infra/fx-integrity.sql and all earlier
read-only audit scripts using a protected auditor/owner account. Check per-currency
trial balances independently; never sum different currencies as a single amount.

Deploy service/SDK together, provision new least-privilege credentials, and configure
verified directional rate feeds and clearing accounts in the intended environment.
Do not downgrade to an executable that does not enforce the FX pair boundary; stop
writes and roll forward with a reviewed fix, preserving audit history. No payment
lifecycle, bank integration, booking, Cloudflare D1, external confirmation source or
production environment is changed by the module. Real FX quote execution/guarantees,
automatic evidence verification, rate revocation, partial FX execution, spread/fees,
realized/unrealized gain/loss reporting, functional-currency valuation and FX settlement
automation are not implemented here. Later blocks must integrate reviewed accounting
and operational policies. No live FX trading or regulated service is enabled.
