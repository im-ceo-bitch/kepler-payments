# Block 02 — Financial Ledger Engine

## Boundary and financial semantics

This is an internal accrual/accounting subledger, not a bank account, wallet, payment processor, custody service or bank reconciliation. Only explicitly authorized accounting services may post entries based on verified source events. A draft booking or payment intent never posts automatically. `ledger_writer` is a privileged internal role, not a merchant credential and not a booking-service credential. The Foundation service principal must retain its intent-only role. In production provision separate Cloudflare Access service identity and Kepler credential for accounting operations, do not expose journal writes to clients or arbitrary partner requests. Neither a journal nor a balance authorizes a payout or proves the provider has received cash.

## Data model and invariants

- `ledger_accounts`: immutable chart-of-accounts definitions, scoped to tenant, code and currency, optional opaque counterparty ID. Asset and expense accounts have debit normal side; liability, equity and revenue have credit normal side. No mutable cached balance.
- `ledger_journals`: immutable posting header, external source identity (`source_system`, `source_event_id`), optional opaque booking/payment/settlement reference, actor and correlation/request IDs, server timestamp, request digest, permanent idempotency key. Unique source event per tenant and source system. One full reversal per original. No reversal of reversal.
- `ledger_lines`: 2–64 distinct account lines per journal, positive i64 minor units; same tenant and currency enforced by composite foreign keys. Rust uses i128 for per-journal sums, PostgreSQL numeric for exact aggregation. Lifetime balance is serialized as signed decimal string; totals may exceed i64.
- Journal and lines are inserted in a single PostgreSQL transaction. Deferred constraint triggers validate final state at COMMIT, even when HTTP is bypassed. Line insertion is allowed only in the transaction that creates its journal, using the database-generated full transaction ID (`xid8`); post-commit append, update, delete and truncate are rejected. Runtime has no update/delete/truncate rights. Owners/superusers can disable triggers, so independent backups/audit, restricted ownership and infrastructure controls remain mandatory.
- `ON CONFLICT DO NOTHING` reserves unique journal identity. A concurrent retry waits for commit or rollback. Replay requires same key and canonical validated payload, including business identifier; order of lines is normalized. Different key for same source is rejected (409), not silently posted again. Same policy for account code + currency. If request result is unknown, retry same key, payload and source; never replace the key to bypass a conflict. SQL timeouts surface as retryable 503.
- No balance debit limit is enforced because a negative accounting balance can be valid and is not a funds-availability check. Authorization/availability controls belong to later engines. No cross-currency journal; FX clearing and paired exchange operations belong to Block 08.

## Chart of accounts example (illustrative, not pre-seeded)

| Code | Class | Purpose |
|---|---|---|
| `provider-clearing` | asset | Confirmed provider receivable, distinct from actual bank cash |
| `bank-cash` | asset | Bank cash evidenced by settlement |
| `customer-deposits` | liability | Advance funds owed to customer or pending service |
| `supplier-payable:<id>` | liability | Supplier obligation per counterparty |
| `refund-payable` | liability | Verified refund obligation |
| `platform-revenue` | revenue | Recognized revenue (policy-specific) |
| `processor-fee` | expense | Bank/acquirer fees |
| `dispute-reserve` | asset or liability per approved policy | Separately classified disputed or retained amounts |
| `fx-clearing` | asset or liability per approved policy | Currency-specific clearing |

Example for a verified $1500 advance: debit provider clearing 150000, credit customer deposits 150000. On confirmed settlement, debit bank cash and credit provider clearing. Recognize supplier obligations/revenue only when contract and accounting policy permit it; do not assume receipt equals revenue. Block 02 does not decide when any of these events occur. Do not invent provider receipt events. No real money is used by test cases.

## HTTP contract

See `openapi/v1.yaml`. All use bearer credentials and optional `X-Correlation-ID`; writes require `Idempotency-Key`. POST account and journal returns 201 after commit, 200 on identical replay, 409 on conflicting key/source/reversal. Invalid or foreign account references in a posting return 400; foreign read IDs return 404. Responses include request/correlation headers. `GET /v1/ledger/accounts` and `/v1/ledger/journals` return up to 100 rows sorted by UUID, optional `?after=<last-id>`. This is bounded enumeration, not chronological or snapshot-consistent export under concurrent inserts. Use an authorized database read-only repeatable-read transaction for point-in-time audit.

```json
{"code":"provider-clearing","class":"asset","currency":"USD"}
```

POST `/v1/ledger/accounts` with key `account-clearing-v1`. Create second account `customer-deposits` (liability) with a different stable key. Then use actual returned account UUIDs, e.g.:

```json
{"currency":"USD","source_system":"verified-accounting-event","source_event_id":"event-2026-001","reference_id":"33333333-3333-4333-8333-333333333333","lines":[{"account_id":"11111111-1111-4111-8111-111111111111","side":"debit","amount_minor":"150000"},{"account_id":"22222222-2222-4222-8222-222222222222","side":"credit","amount_minor":"150000"}]}
```

POST `/v1/ledger/journals` with key `journal-event-2026-001`. Example IDs are not preexisting; substitute real account IDs. Full reversal: supply a new source event/key, `reversal_of` with original journal UUID, same currency, account IDs and amounts, opposite sides. The database validates exact inversion and rejects a second reversal. Partial corrections may be independent compensating balanced entries linked by source/reference, subject to approved accounting policies; they are not payment refunds. No automatic refund, fee, payout or settlement occurs.

## Independent consistency checks

Run `infra/ledger-integrity.sql` as the restricted authorized audit operator with read access across the intended tenant scope (migration owner for full disposable test DB). It computes a repeatable-read snapshot, checks journal totals, original/reversal line equivalence, and currency totals without relying on the API. It returns counts/amounts; investigate every invalid journal or reversal. It does not prove bank balances or reconcile provider files. Read-only transaction; no mutation. Use `GET /v1/ledger/trial-balance` for tenant-local totals. `GET /v1/ledger/accounts/{id}/balance` returns debit, credit and normal-side net. Neither endpoint is a payout eligibility check.

## Upgrade and rollback

1. Verify original `0001_foundation.sql` checksum is unchanged; take a database backup and test restore in staging.
2. Build with committed `Cargo.lock`; run all CI checks on PostgreSQL 16 before deployment.
3. Run `kepler-payments-admin migrate` with migration-owner credentials; apply updated `infra/grant-runtime.sql` as owner. The new runtime verifies all seven protected tables have RLS.
4. Provision distinct roles with `kepler-payments-admin credential-issue TENANT_UUID ledger_reader 30` or `ledger_writer 30`; store the returned one-time secret safely. Do not use payment-intent writer for journals. Rotate and revoke through existing CLI.
5. Run the health/readiness, Access boundary and ledger contract tests in staging. No live bank integration is needed or implied. Existing clients still use the original intent routes and capabilities.
6. App rollback may use previous Block 01 binary only after confirming its old startup checks and role behavior; it must not write ledger tables. Retain additive migration and immutable accounting data; never drop posted ledger rows to roll back code. Do not downgrade schema while any writer is active. Test point-in-time recovery separately; account for already accepted external events before resuming writes.

## Deferred scope

Payment lifecycle/provider status verification, automatic posting rules and verified source-event ingestion (Blocks 03–06), reliable event delivery, currency conversion, settlements, refunds/disputes, bank reconciliation, compliance and production load/security verification are not implemented here. Ledger headers provide audit metadata; no ledger outbox publisher or automatic source validation exists yet. The server trusts authorized ledger writer to submit truthful business evidence. The SQL role is trusted application infrastructure, not a public tenant boundary; RLS uses a transaction-local tenant GUC set after API authentication. Restrict direct SQL access. Large-volume reporting and indexing must be load-tested. No external accounting certification is claimed.

## Block 08 — paired FX accounting

Each verified recorded conversion produces two balanced single-currency journals inside the same transaction, linked to an immutable quote and evidence reference. Reserved kepler.fx.v1 namespace and pair guards prohibit orphan or single-side corrections. Existing single-currency ledger and separate trial balances are unchanged; no cross-currency summing or bank cash guarantee. See [FX.md](FX.md).
