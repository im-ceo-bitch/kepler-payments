# Block 04 — Kepler Payment Protocol v1

> **Block 05 current-note:** Block 05 adds an actual Stripe sandbox adapter implementing this same protocol in a separate crate. Its pinned manifest, isolation, endpoint contracts and known limitations are documented in STRIPE_SANDBOX.md. The descriptions below of test-only implementations refer to Block 04, not current sandbox code.


## Boundary and decisions

The `kepler-payments-protocol` crate is a vendor-neutral adapter SDK, not a payment provider. It has no HTTP client, production adapter, vendor URLs or credentials. `kepler-payments-service::adapter_engine` is the internal transaction bridge. It is **not started by main** and is not exposed as an HTTP command. `/v1/context.money_movement_enabled` remains false. All adapter implementations in this release are test-only, in integration test binaries; none are linked into the service executable.

The database stores route identity and immutable capability declarations. Routes represent individual tenant / provider merchant account bindings, not entire bank brands. No route may be reassigned to a different merchant account. A new version requires a new UUID; in-flight operations and their old routes remain bound. `account_ref` is an opaque non-secret identifier, not account credentials. Credentials must be configured separately in the reviewed vendor implementation (Block 05). Never place PAN, CVV, PIN, API keys or bank details in route configuration. The public provider view omits account_ref and tenant credentials. Only payment reader/operator/executor roles can list tenant routes. Registration/disable is offline admin only; PostgreSQL records timestamps. Operator identity and approval for admin actions must also be recorded by the deployment's protected change-control system; the offline CLI does not implement a separate operator identity ledger yet.

### Capability model

A capability is a single action/method/currency combination with inclusive exact integer limits, partial-operation support and read-only status lookup support. Combinations must not be inferred by taking the cross product of independently supported methods and currencies. Duplicate keys, zero limits, inverted limits, unknown fields and unsupported protocol versions are rejected. Maximum 256 combinations per route. Only capture/refund may be marked partial; later blocks may extend this contract explicitly. `Card` represents tokenized card processing through licensed acquirers; other declared methods are UZCARD, HUMO, Apple Pay, Google Pay and bank transfer. No declaration proves a provider is connected or available. The adapter engine currently requires lookup support for all executable actions, to avoid unsafe recovery. Adapters without lookup support are not eligible. Refund, payout, dispute and settlement report interfaces are defined but not executable by the payment core. Separate lifecycle/security/ledger rules will be added in their blocks.

### Operator workflow

Apply migration 0004 using the existing admin migration command, then apply `infra/grant-runtime.sql` again. Runtime credentials must not own the tables or possess BYPASSRLS. The startup check requires 12 tables and 10 RLS tables. Register only an approved provider manifest with `kepler-payments-admin provider-register /secure/path/route.json`, using the migration/admin database role. Example below is a **schema illustration**, not a known bank or runnable provider. No manifests are registered by migration.

```json
{
  "id": "11111111-1111-4111-8111-111111111111",
  "tenant_id": "22222222-2222-4222-8222-222222222222",
  "account_ref": "operator-defined-nonsecret-reference",
  "manifest": {
    "protocol_version": 1,
    "adapter": "reviewed-adapter-identifier",
    "environment": "sandbox",
    "capabilities": [
      {"action":"authorize","method":"card","currency":"USD","minimum":"100","maximum":"100000","partial":false,"lookup":true}
    ]
  }
}
```

`kepler-payments-admin provider-disable TENANT_UUID ROUTE_UUID` is one-way and serializes against new claim creation. A disable does not revoke an already committed dispatch permit or interrupt an in-flight bank request. It blocks new dispatch (including capture/cancel), but permits read-only reconciliation of pending requests. Do not disable a route with unfinished authorizations without a documented partner-side resolution plan. Re-enable by registering a new route only for new intents; never move an existing intent to the replacement. Do not delete old routes. `GET /v1/providers?limit=2&after=UUID` uses an exclusive UUID cursor and bounded pages. SDK method `Client::providers` validates ordered pages. Older clients that strictly compare context capability lists must be upgraded with the service (new `providers.read` capability).

## Adapter implementation contract

* `PaymentAdapter::route()` is immutable for the lifetime of the instance; it must exactly match a registered manifest/account. Sandbox and live instances must have segregated credentials, host allowlists, HTTP clients and operational accounts. The bridge rejects sandbox in production and live outside production. The manifest is not evidence of licensing, credential validity or live eligibility.
* `execute` may perform exactly the claimed operation, using the stable operation UUID as the idempotency reference, where the provider supports it. It must not silently retry, issue another operation, change route, amount or currency, or follow an untrusted redirect. A transport error is never proof of no financial effect. The 30-second bridge deadline cancels the local future, not the remote payment.
* `lookup` must be read-only. Look up by original stable operation ID, provider operation reference when known, and authorized merchant account. If the bank cannot disambiguate the operation, return unknown. Adapters must preserve the provider's stable evidence identifier or documented deterministic equivalent, not invent a new identifier for each poll.
* `Observation` is trusted in-process input from a reviewed adapter, not a client DTO. The adapter must derive and verify operation identity, amount and currency from authenticated provider evidence (or an authenticated lookup joined to independently verified provider identifiers); blindly copying the request into an observation is forbidden. `normalize` rejects mismatched identity, route, intent, operation, amount and currency. Pending/unknown stay uncertain; definitive rejection and expiry require proof of no financial effect. RequiresAction/Expired are only accepted for authorization. Evidence must retain the same provider operation ID once recorded. Fees are typed metadata; not posted by this block. A provider whose exact status cannot map must remain unknown, not guess. `MappingTable` provides explicit operation-specific status codes and error codes; unrecognized codes map to Unknown. Tables must be authored from official documentation, not inferred from status names or HTTP codes. External codes and payloads must not enter generic logs.
* `InstrumentRef` is an opaque provider token passed only on authorization; no serialization or Debug. The constructor only checks structural bounds, not whether a token actually came from a provider. The future checkout integration must validate provenance and never pass raw card data. It is not stored in PostgreSQL by this bridge. Recovery uses lookup, not the instrument or a repeated execute.
* `verify_webhook` defines the provider-specific signature verification boundary only. It has no public endpoint and no replay store yet; Block 06 implements inbox, replay, deduplication, and delivery. Verification alone is not authorization to post a financial result.
* `rescale` converts exact provider units with checked integer arithmetic and rejects precision loss; it does not implement FX conversion. `SettlementLine::validate` checks same-currency gross-fee=net for the simple nonnegative report form. Adjustments, currency conversions and detailed settlement semantics are deferred.

## Transaction path

1. The existing operator command queues a lifecycle operation. Nothing is sent by HTTP.
2. A future trusted executor obtains its account-specific adapter and calls `adapter_engine::dispatch`. Preflight checks exact environment, tenant, capability, instrument for authorization and command identity.
3. Under existing intent advisory lock and a route advisory lock, the engine loads the stored immutable route, checks not disabled, validates capability, claims the operation, stores the immutable route+method binding, and appends lifecycle/outbox state **in one PostgreSQL transaction**. Only a successful commit allows one adapter invocation. A commit error or crash never permits redispatch.
4. Await authenticated observation with deadline. Exact terminal evidence flows through Block 03 `record_evidence`, preserving history/outbox and deduplication. Any transport failure, pending/unknown result, malformed or mismatched response is treated as uncertain. A database failure after remote completion leaves the durable claim blocked; recover using lookup only.
5. `reconcile` checks the original binding and requires an active in-flight/unknown/requires-action operation, then invokes only lookup. Disabled routes are allowed here. The existing lifecycle applies the evidence atomically. A stale observation may return conflict and must never cause another dispatch.

The old unregistered `lifecycle::claim` is now limited to the disposable test environment for Block 03 regression tests. No public bank outcome endpoint exists. Internal Rust functions assume the trusted process boundary; they are not a security sandbox against malicious linked code. No background worker, webhook receiver, real bank communication, 3DS redirect/session UI, payout or refund execution, fee posting, FX, reconciliation reports ingestion, or automatic routing is delivered in Block 04. These are not represented as successful integrations. Real providers must supply official documentation, access, merchant contracts, and executed contract tests.

## Upgrade and rollback

Migration 0004 is additive, preserves 0001–0003. The service startup check enforces presence and RLS. Deploy after migration/grant and all tests; update strict SDK clients together. Do not downgrade to a service that can execute unregistered claims after new operations are bound. Stop future dispatch before rollback and keep database records intact; inspect unresolved claims, never replay as new payments. No changes are required to Cloudflare or D1. Backend integration is still provisional until the real repository is supplied.

## Block 06 update

VerifiedEvent now also carries intent_id. Adapter signature verification identifies a registered route and an existing authorization/operation anchor; callbacks cannot constitute bank success. See [RELIABILITY.md](RELIABILITY.md) for the durable inbox, recovery worker and outbox contract. Earlier scope statements describe Block 04.

## Block 07 update

The routing contract in protocol::routing defines versioned policy and health, exact fee estimation, deterministic decisions and an in-memory RoutedInstrument bound to a route and decision. No new provider endpoint or vendor-specific success mapping was introduced. See [ROUTING.md](ROUTING.md).

## Block 08 update

Accounting FX rate/exponent math is separate from vendor wire scaling. The Kepler Payment Protocol still requires exact original currency and amount for every operation; no silent currency substitution or implicit conversion. See [FX.md](FX.md).
