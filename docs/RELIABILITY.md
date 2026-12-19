# Block 06 — Webhook & Transaction Reliability

> Block 17 fixes the typed claim decoder for all six database-supported event types and adds a separate backend inbox/draft/read bridge. See [current contract](BACKEND_INTEGRATION_17.md); historical availability notes below predate the actual backend overlay.

Status: implemented and locally testable. No production provider is enabled. The Stripe listener is a **separate sandbox-only operator process**; the main API never accepts Stripe callbacks, provider outcomes, or execution requests.

## Architecture

- Existing immutable draft/lifecycle outbox rows remain the event source. Migration 0006 inserts a tenant-scoped delivery row for every historical outbox event and creates a trigger for future events. Creation and enqueue share the same PostgreSQL transaction; if either fails, neither commits.
- One logical subscriber per tenant in this block: the trusted kepler-backend. Multiple instances can compete safely via `FOR UPDATE SKIP LOCKED`. Each claim returns one event/60-second lease, with a UUID fencing token, actor identity, attempt count, stable event UUID, tenant and correlation ID. Expiry restores visibility after worker failure. Explicit retry delays the next attempt (10 seconds on first attempt, up to 1 hour). No terminal automatic drop, no destructive queue cleanup. Exactly-once transport is not claimed.
- Completion uses the same event UUID + lease UUID + authenticated actor. ACK is idempotent, obsolete leases cannot complete an event, and retry is also idempotent until the next lease. Outbox payloads remain immutable even after delivery. Delivery attempt count and latest lease state are operational records; full per-attempt delivery history/metrics aggregation is not yet a separate audit log.
- Every registered dispatch claim atomically creates a reconciliation job. Migration also restores unresolved historical claims. A job is initially due after 45 seconds, or earlier on a verified callback. Recovery lease is 90 seconds. Workers call **only** the original route's authenticated lookup, never execute, never choose a fallback route. A lost lease becomes visible again; pending/failed lookup retries with capped backoff, while definitive verified lifecycle evidence completes the job. A disabled route may still be queried for outstanding claims. Older terminal operations are closed without modifying current state.
- Webhook receipts are immutable and unique per tenant, registered route and provider event ID. Only a digest of the exact verified body, minimal correlation metadata, event/operation/intent IDs and matched flag are stored. Raw bodies/signatures, credentials, card information and client secrets are not stored; no provider status in a webhook directly changes financial state.
- A verified callback must commit a receipt (or verify an identical receipt already exists) before returning 200. Conflicting reuse of a provider event ID returns 409. Unmatched verified events are retained for operator review; they cannot create operations or funds. Independent reconciliation covers missing, early and out-of-order events. A late callback can wake an active lookup but cannot roll state back. Signed timestamp and event creation timestamp are separate.

## Integration into kepler-backend

The attached `kepler-backend-main.zip` was inspected for this block. Its Cargo.toml declares a Cloudflare Worker/WASM target (`worker=0.8.7`, D1), and its production binding contract names BOOKINGS_DB (`iumrah-core`), HOTELS_DB and FLIGHTS_DB. No payment consumer is present in the inspected snapshot. **Do not embed the native reqwest/TLS client into that WASM build without porting/testing**. Use Worker Fetch to the private HTTPS API from the server runtime, with Cloudflare Access service authentication and a separate tenant-bound `event_consumer` Kepler credential. The portable JSON contract is `openapi/v1.yaml`; for native Rust consumers the existing SDK now provides `claim_event` and `complete_event`. No client app receives these credentials.

Provision the consumer offline:
```sh
kepler-payments-admin credential-issue TENANT_UUID event_consumer 30
```
Store its one-time token in a secret store. Use the same tenant for producer and consumer; never use this credential to create or execute payments.

1. `POST /v1/outbox/claim`, with bearer and Access credentials; response is JSON null or a strict delivery envelope.
2. Own a durable consumer inbox in the backend, keyed by **(tenant_id, delivery.id)** (not the lease ID, and not the inner lifecycle event ID). In the same local transaction/batch as the inbox insertion, apply authorized downstream effects exactly once. If already present validate the identical event identity and skip effects. Never ACK before this transaction succeeds. Verify tenant, booking association, money and currency against backend's authoritative quote.
3. Process lifecycle revisions monotonically; older revisions cannot overwrite newer ones. Draft revision is 0. A gap can occur because parallel leases/retries are deliberately not an ordered stream. If a gap or booking mapping is absent, fetch authoritative lifecycle using a separately scoped reader token or retry. Do not mark paid from draft, queued, unknown, authorized or in-flight events. Even captured is not bank settlement or a ledger posting.
4. `POST /v1/outbox/{id}/complete` with JSON `{"lease_id":"LEASE_UUID","outcome":"acknowledge"}`, or `"retry"` on recoverable errors. A 204 commits disposition; retry an identical completion after uncertain transport. A 409 means lease is stale or contradictory: don't complete a new lease blindly. A crash before ACK results in redelivery and dedup. An empty queue is not proof of financial settlement.
5. Run consumer on an approved backend schedule/queue; use bounded batches, backoff on 503, no tight polling on null. Persist backend inbox and projection before enabling scheduled consumption. Keep credentials environment-specific.

The actual receiving Worker and D1 schema are intentionally not edited or deployed in this payments archive: the two repositories have distinct ownership and deployment lifecycles. Backend transaction/batch semantics, booking ownership mapping, inbox retention and end-to-end integration must be implemented and verified on the real backend. Never ACK a message without durable downstream effect.

## Sandbox setup

Build the isolated binary (not in the default image):
```sh
cargo build --locked -p kepler-payments-service --features stripe-sandbox --bin kepler-stripe-sandbox
```
Use a dedicated *_sandbox database, `KEPLER_ENV=local` or staging/test, registered Stripe route and test account, verified test API key, executor credential, `DATABASE_URL[_FILE]`. See STRIPE_SANDBOX.md for route registration. For continuous read-only recovery without HTTP:
```sh
kepler-stripe-sandbox recover ROUTE_UUID
```
For webhook reception and continuous recovery:
```sh
kepler-stripe-sandbox serve-webhooks ROUTE_UUID
```
Set `KEPLER_STRIPE_WEBHOOK_SECRET[_FILE]` to the endpoint-specific Stripe signing key. Optional `KEPLER_STRIPE_PREVIOUS_WEBHOOK_SECRET[_FILE]` supports rotation. Restart after secret update and remove the previous key when Stripe's rotation overlap ends. This process authenticates executor credentials again per request/poll, verifies the API key belongs to the registered account, and refuses production. Configure a dedicated sandbox HTTPS hostname/proxy to this listener only; private production Access application stays unchanged. Require TLS, request rate and concurrency limits at that ingress, NTP and body limit 256 KiB. Do not bypass the production Access application. Main service still exposes no provider outcome endpoint.

Register the exact snapshot event types listed in `openapi/stripe-sandbox-webhook.yaml`. Do not register account-wide unrelated events or thin/Connect organization contexts. The listener validates HMAC-SHA256 over the unmodified body and signed timestamp, rejects duplicate signature header lines and timestamps, honors v1 signatures only, allows up to 300 seconds past/future skew with a synchronized clock, accepts current/previous keys, and rejects live events or wrong route/tenant metadata. Stripe direct-account deliveries may omit account; the dedicated endpoint secret plus API key account validation establish route identity. Metadata selects an existing authorization claim; neither a metadata UUID nor a signed status is financial proof. Lookups independently validate amount, currency, provider identifiers and operation identity. An unmatched event should be investigated; ordinary polling still handles existing claims. The receiver returns 400 for invalid signature/event, 409 conflict, 503 database failure. See sandbox OpenAPI.

Official vendor docs used (reviewed for Block 06):
- https://docs.stripe.com/webhooks — signature algorithm, timestamp, duplicate deliveries, no ordering guarantee, quick acknowledgement.
- https://docs.stripe.com/events/manage-webhook-endpoints — failed delivery recovery and signature errors.

No real Stripe webhook reception or remote sandbox call was tested; credentials and endpoint setup are required. Payme, Click, UZCARD, HUMO and other providers require their own officially documented verification and route semantics. The SDK boundary is provider independent, not a substitute for adapter verification.

## Deployment / restoration

1. Stop old writer/dispatch processes before upgrade. Backup PostgreSQL, validate backup, apply migration 0006 as migration owner, re-run `infra/grant-runtime.sql`, and start the new API (runtime guard requires all new RLS tables and triggers).
2. Run `infra/reliability-integrity.sql` as authorized operator plus previous independent integrity queries. Inspect pending delivery age, attempts, outstanding registered claims, unmatched callbacks and database health. No automatic discard after retries; alert on repeated failures. Persist state in PostgreSQL, not process memory. Restore from tested backup and verify grants, claim records and event consistency before resuming; old leases naturally expire. Actual backup/restore and production load tests remain future work.
3. Roll back executable only after stopping new workers; do not destructively roll back 0006 or drop financial events. The new triggers still require the runtime grants when old writers execute. Confirm old binary compatibility in staging first. Do not replay financial commands to recover data.
4. This block adds a transport mechanism for one backend subscriber, not multidestination push/partner webhooks, universal bank connectivity, merchant activation, settlement, FX, automatic Ledger postings or production readiness.

GitHub unpacker: use the root-level `payments-stage-06-reliability.zip` (no outer project directory). The supplied workflow skips .github/workflows and rust-toolchain.toml; these were not changed in this block. It commits with `[skip ci]`, so manually run CI after extraction and before deployment. Ensure repository has the Block 05 workflow/toolchain already; the ZIP workflow cannot update these protected paths.

## Block 09 notification extension

The same leased delivery transport handles settlement.changed.v1 per affected intent. See [SETTLEMENT.md](SETTLEMENT.md). Consumers must refresh authoritative records; do not infer paid or bank cash from notification receipt.
