# Block 03 — Payment Core & Lifecycle

> **Block 05 current-note:** Block 05 implements the first real documented sandbox adapter outside the HTTP service. Registered follow-up commands are checked against provider capabilities before being queued. Stripe's partial capture is deliberately unsupported because of differing remainder semantics. See STRIPE_SANDBOX.md.


## Ownership and compatibility

The `payment_intents` row is an immutable quote descriptor (Block 01 contract); its `status=draft` is NOT current financial status. Old endpoints, roles, capability lists and the draft SDK remain compatible. `GET /v1/payment-intents/{id}/lifecycle` is the authoritative orchestration snapshot. It is not bank settlement evidence. Never mark a booking paid from draft or HTTP 202. No change to the package/journey engines or to existing D1 is assumed.

This block does not contact providers. The state machine, durable command intake and internal adapter boundary are implemented. No fake or default bank adapter, no route for reporting success over HTTP, no automatic dispatch worker. `money_movement_enabled=false` remains enforced in the current service context. The internal executor methods are callable from trusted Rust code only; external evidence authentication must be provided by Block 04–06 integrations. The test evidence in `tests/foundation.rs` and domain unit tests is compiled only as tests and sends no money. Do not wire the internal boundary directly to untrusted input.

## State transition contract

| Starting state | Command | Accepted state | Verified evidence outcome |
|---|---|---|---|
| draft | authorize (full original quote) | awaiting_authorization | authorized / requires_action / declined / expired / unknown |
| draft | cancel (local only) | canceled | no provider operation |
| authorized, partially_captured | capture (positive <= remaining, same currency) | capture_pending | captured / partially_captured / previous stable state on definitive rejection / unknown |
| authorized, partially_captured | cancel (entire uncaptured remainder) | cancel_pending | canceled / partially_captured_closed / previous stable state on definitive rejection / unknown |
| requires_action | none | blocked | verified authorization confirmation, decline, expiry or uncertainty |
| unknown or in-flight | none | blocked | reconciliation against original provider route and operation only |
| declined, expired, captured, canceled, partially_captured_closed | none | terminal | no redispatch |

A rejected capture or cancel is a definitive *no-effect* result; only then may a new operation be initiated. A timeout is not a rejection. `partially_captured_closed` means part captured and the rest released; it is neither a refund nor a full payment. `authorized_minor` is the historical authorization total, not an available balance; `remaining = authorized - captured - released`. All amounts are exact signed-64-bit nonnegative minor-unit strings. Partial capture is internal capability, not a claim that any bank supports it. Partial provider approvals/partial execution of one command are not normalized in this block; route only to capabilities that guarantee the requested semantics in later blocks. Expiry is supported only when verified authorization-expiry evidence establishes no financial effect; no arbitrary timer releases an uncertain authorization. Draft expiry policy/deadlines and capture finality options depend on travel/provider contracts. Refund/dispute lifecycle remains Block 11.

## Security and consistency

- `payment_reader`: read current state and immutable history; `payment_operator`: also enqueue commands; `payment_executor`: read API and trusted internal execution boundary, no command or outcome HTTP endpoint. Issue separate tenant credentials; do not grant merchant clients these internal roles directly. Existing ledger and intent roles keep their prior capability lists.
- Command key unique per `(tenant,intent,key)` across command kinds. Same typed payload returns the original snapshot with 200; changed payload returns 409. A fresh accepted command returns 202 and operation UUID. Persist key and payload before sending; inspect current state after replay. HTTP 503 may mean commit outcome unknown.
- An advisory transaction lock on tenant + intent serializes all modifications across processes, and the database independently constrains unique sequence, command, dispatch claim, terminal event, evidence and monotone counters. One operation active at a time per intent. Different intents for the same booking are not deduplicated: the backend must enforce quote/booking payment allocation and durable intent creation keys (group deposits and installments may intentionally use multiple intents). Lock collision can only serialize unrelated work. RLS, composite FK to original amount/currency, immutable append trigger and least privilege remain in place. This does not defend against a fully compromised owner/superuser or malicious trusted runtime that can fabricate inserts; later security review is required.
- A command, a dispatch claim, a timeout or a verified evidence transition records its immutable snapshot and creates its corresponding outbox row in the same SQL transaction. Event history is the actor/correlation/request audit record for lifecycle; original draft audit is untouched. Consumers must deduplicate by event_id, order by intent revision, and never infer bank success from queued or in-flight state. Delivery and reconciliation workers remain Block 06. The outbox payload omits provider identifiers. No direct Ledger writes are performed: authorization is not a receipt; capture evidence is not bank settlement. Automatic accounting mapping depends on clearing/account configuration and verified provider events; Ledger remains independently accessible to trusted accounting roles.

## Adapter integration boundary

Future adapter process must be trusted and authenticate `payment_executor` before use. `claim(pool, principal, intent, operation, provider_route, trace)` returns a snapshot only after durable commit. Only the *first successful claim* permits a network call. Never send after a failed/ambiguous commit; never redispatch after restart, even if the prior call might not have reached the provider. Persist stable operation UUID in provider idempotency/reference field where supported. If provider cannot correlate an operation reliably, do not enable the route. Capture/cancel use the original successful authorization's provider route and `authorization_provider_id`. Do not reroute. `mark_unknown` preserves blocked status; process death before it is called leaves `in_flight`, which is also blocked. Recovery queries the original provider (not a new charge). `record_evidence` is internal and accepts typed evidence bound to intent operation, amount/currency, route, provider operation ID and deduplicated provider evidence ID per tenant and route. `provider_route` must identify a specific account/configuration, not just a brand. The adapter must verify raw signatures/status, event ordering, intent mapping, and amount/currency before creating evidence. Out-of-order/conflicting or unsupported evidence must be retained for reconciliation by later integration, never forced through a transition. No retry after unknown unless the operation is definitively resolved under the provider's contract. The engine does not implement external signatures, capability registry, or calls yet. No claim scanning worker in this block.

## HTTP and SDK

```
GET  /v1/payment-intents/{id}/lifecycle
GET  /v1/payment-intents/{id}/lifecycle/history?after=0&limit=50
POST /v1/payment-intents/{id}/lifecycle/commands
Authorization: Bearer <tenant-bound payment_operator token>
Idempotency-Key: booking-payment-auth-01
Content-Type: application/json
X-Correlation-ID: <UUID>
```

Command JSON: `{"kind":"authorize"}`, `{"kind":"capture","money":{"amount_minor":"60000","currency":"USD"}}`, or `{"kind":"cancel"}`. History is an exclusive revision cursor, max 100 rows. The SDK has `get_lifecycle` and `submit_payment_command`, uses existing private HTTPS/Cloudflare service authorization and no automatic retry. The backend must validate booking ownership/quote and merchant authorization before calling. Keep separate origin keys from `intent_writer`/ledger. No actual backend source was supplied; deployment/integration not executed.

## Migration and release

`0003_payment_lifecycle.sql` is additive. Existing migrations 0001/0002 unchanged. In staging, take and verify a backup, apply owner migration with the existing admin CLI, run `infra/grant-runtime.sql` as owner, then run all CI tests and verify financial integrity. Deploy only verified image with lockfile. To rollback application, stop lifecycle commands/execution first; do not remove event history or drop the migration. Previous version cannot interpret current lifecycle statuses and lacks the new roles; ensure compatibility with consumers before rollback. Existing draft/ledger tables remain unchanged in meaning. Run `infra/lifecycle-integrity.sql` as a trusted read-only auditor with full visibility (owner or explicitly granted audited role); expect no rows for all queries. No production release until compilation, DB tests, dependency and security checks pass.


## Block 04 update

Block 04 restricts legacy unregistered claim to KEPLER_ENV=test. Real adapter integration must use the registered bridge in PROTOCOL.md; it is not invoked by main. The Block 03 lifecycle and migrations remain intact.

## Block 06 extension

The previous block-specific limits above are historical. Registered claims are now queued for safe read-only recovery; all external evidence still flows through the existing strict state machine. See [RELIABILITY.md](RELIABILITY.md).
