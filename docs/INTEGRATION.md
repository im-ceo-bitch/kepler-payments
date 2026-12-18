# kepler-backend integration contract (proposed v1)

> **Block 06 current-note:** See [RELIABILITY.md](RELIABILITY.md) for the implemented pull/lease, ACK/retry, and verified backend snapshot findings. The previous notes below are historical.

> **Block 05 historical note:** Block 05 changes no public HTTP paths or response models. For the Stripe sandbox, kepler-backend continues to create intents and submit lifecycle commands through the existing authenticated API; the separate operator supplies provider-issued references and executes the sandbox route. Do not deliver sandbox outbox records to production. Actual kepler-backend source and Cloudflare configuration remain unavailable.


1. Backend authenticates application user, validates booking ownership, selects tenant, validates payable quote in its existing Package/Journey Engine. Backend uses a server-only token provisioned for the exact tenant; no credential is shipped to iOS or lattice-mobile.
2. Backend persists a random idempotency key for a single intended draft operation before the API request. Send the same key and validated request on retries (including transport failures, 503, and uncertainty about database commit). Send optional non-nil UUID `X-Correlation-ID`; store the returned server request ID for support. A 409 requires investigating payload/key mismatch, not automated creation of a new draft.
3. `POST /v1/payment-intents` returns immutable draft with no money movement. Store its ID beside the booking, not as a paid flag. Retrieve using `GET /v1/payment-intents/{id}`. `GET /v1/context` returns tenant and actual credential capabilities; `money_movement_enabled` is always false in Blocks 01–02.
4. Durable event `payment_intent.draft_created.v1` has tenant_id, id, correlation_id, resource_id, created_at plus payload `{intent_id, booking_id, status}` in the database. The actual consumer/delivery contract will be finalized in Block 06 with backend source; nothing is delivered now. No booking, payment, or ledger reconciliation is performed in this block.

Example amount: 150000 minor units USD = 1500.00 USD. JSON numeric amounts, unsupported currencies, unknown fields, zero and negative amounts are rejected. The service trusts the authenticated backend's quote input; integrating untrusted clients or agencies directly is prohibited.

See `openapi/v1.yaml` for all implemented operations. Do not use anticipated future endpoints until their corresponding block is implemented.

## Cloudflare transport (Block 01 extension)

`crates/client` provides a reusable Rust library for kepler-backend. Its caller configures an HTTPS origin and one tenant-bound Kepler credential plus a Cloudflare Access service token. The actual backend repository is not available; do not assume these are its current environment variable names or database columns. Import the client and domain crates together (path or reviewed private Git dependency). Use `Client::new`, `context`, `create_draft`, and `get_draft`. The client preflights the tenant and draft capability before each draft operation. A failed or ambiguous create must reuse the exact original idempotency key and payload. No automatic redirects, retries or provider failover. A successful draft is not payment.

The existing backend remains the only authority over booking ownership, quote and journey data; it stores the returned draft ID using its own existing schema and may cache non-authoritative display state. No direct Cloudflare D1 write or financial ledger replication is implemented. The source of truth for finance is PostgreSQL. Do not implement a cross-database atomic transaction; persist booking intent and idempotency on the backend before making the request, then resolve a lost reply by repeating it with the same key. Reliable asynchronous event delivery remains Block 06.

See `infra/cloudflare/README.md` for deployment prerequisites and the live read-only probe.

### Rust call from the backend

```rust
// After validating booking ownership and payable quote and durably storing the key:
let client = kepler_payments_client::Client::new(
    configured_https_origin, tenant_id, access_id, access_secret, kepler_token,
)?;
let result = client.create_draft(&validated_request, &persisted_key, correlation_id).await?;
// Persist result.intent.id using the existing backend's booking schema.
// Do not mark the booking paid. Do not regenerate persisted_key after an uncertain result.
```

Build and run the read-only edge probe from an authorized host after the lockfile is resolved and reviewed:

```sh
cargo run --locked -p kepler-payments-client --bin kepler-edge-check
```

## Block 02 integration boundary

Existing backend continues to use `intent_reader`/`intent_writer`, existing API and the Cloudflare SDK. Do not grant ledger_writer to general booking or merchant services. Trusted internal accounting service can use the separate ledger API with its own credentials; see [LEDGER.md](LEDGER.md). No automatic accounting posting from booking or intent creation. No changes to actual kepler-backend have been made.

## Block 03 integration

See [LIFECYCLE.md](LIFECYCLE.md). Use separate payment_operator/payment_reader credentials. `get_draft` retains its original immutable descriptor meaning; `get_lifecycle` is current state. Do not mark any booking paid on 202, queued/in-flight, unknown, or mere authorization. No adapter or worker is connected. Retain the command key and exact payload durably; do not issue a new key after an ambiguous result.


## Block 04 update

Block 04 introduces `Client::providers` for tenant-scoped read-only registry access. Update strict context-checking SDKs with the service. No existing backend repository or banking sandbox has been validated. See [PROTOCOL.md](PROTOCOL.md).

## Block 07 — planning before provider execution

Use the trusted backend payment_operator role to plan a queued authorization from validated country/method/risk requirements, then tokenize for the selected provider/account. The SDK exposes plan_route and routing_history; a null route means no eligible provider. Do not automatically switch or retry after the unique dispatch claim. No API changes were applied to the actual kepler-backend repository. See [ROUTING.md](ROUTING.md).

## Block 08 — trusted quote and accounting APIs

The backend may use fx_quoter to compute a quote from its own verified source amount and reference. Persist the quote ID and expiry; never treat an indicative quotation as a confirmed payment. Separate finance credentials use fx_poster to record independently verified actual external conversion evidence. The existing Payment Core money remains immutable. See [FX.md](FX.md).

## Block 09 — settlement boundary

Provision separate settlement_operator, settlement_approver, settlement_recorder and
settlement_reader identities. Plan from authoritative quote before capture; allocate
confirmed registered capture IDs in sequence. Consume settlement.changed.v1 as an
invalidation/read signal, not evidence of money movement; update strict consumers
before activation. Do not grant booking apps general ledger/payout-recording authority.
See [SETTLEMENT.md](SETTLEMENT.md) for request shapes, chart of accounts, evidence and
maker/checker flow. Actual backend/cloud are not modified.
