# Kepler Payments — Foundation decisions (Block 01 historical baseline)

> **Block 05 current-note:** Block 05 adds a vendor-specific Stripe sandbox crate and a separately built offline operator; no public HTTP dispatch or live provider is enabled. The default server remains independent of the sandbox dependency. Migration 0005 hardens merchant account isolation. See STRIPE_SANDBOX.md.


Historical scope: Block 01. See the Block 02 addendum below for the cumulative repository. The service persists an immutable draft intent; it does not authorize funds, send provider traffic, produce accounting entries, or confirm a booking. No banking endpoints are fabricated. The draft is a technical request record, not a statement of funds received. No fake provider exists in this repository.

## Workspace
- `kepler-payments-domain`: pure domain types, exact money, input validation; no network or database dependency.
- `kepler-payments-service`: Axum API, authentication, PostgreSQL repository, migration/operator CLI. One deployment unit, no unnecessary microservices.
- `migrations`: independently applied, forward-only SQLx migrations. Dedicated migration owner and runtime database role. No shared database with kepler-backend.

## Data and trust boundary

```
kepler-ios / lattice-mobile -> kepler-backend -> private HTTPS ingress -> kepler-payments
                                                           |               |
                                                    TLS / limits      PostgreSQL
                                                                       | draft
                                                                       | audit
                                                                       | outbox
```

The booking engine is the authoritative source of booking IDs, amounts, currency, and the tenant association. It must authenticate the user and validate the payable amount before calling this API. Only the backend's service credentials are issued in this stage. No direct public client or external merchant onboarding. The provided context did not include actual backend contracts or source ZIPs; UUID booking IDs and tenant mapping are proposed internal contracts, not verified compatibility. If the source identifiers are not UUIDs, agree a stable mapping before integration. The API does not independently verify booking ownership or quote integrity against kepler-backend. Do not expose it for real financial operations until these are verified. Never use a draft as evidence of a confirmed reservation or paid balance.

## Invariants
- Monetary amounts are canonical decimal strings in JSON, `i64` minor units in Rust/PostgreSQL, checked arithmetic only. No float. Currency set initially USD, UZS, SAR, EUR, GBP, AED, KZT, TRY, IDR, MYR, BDT, JPY, KWD. Minor exponent 2 except JPY 0 and KWD 3; this is internal precision, not provider-specific acceptance. Full currency catalog/FX in Block 08.
- Every write requires a tenant-bound writer credential and idempotency key. Same tenant+operation+key+validated payload returns original immutable draft; a changed payload returns 409. Different tenants may reuse keys. Distinct keys may create multiple drafts for a booking; later lifecycle policy must govern collectible totals. No idempotency deletion policy yet.
- Insert idempotency claim first using unique constraint, then create intent, immutable audit and durable outbox record in one DB transaction. Deferred composite FK ensures no dangling claim can commit. Concurrent duplicate insert waits for first transaction, then resolves original result. If lock/connection/commit outcome is uncertain, retry identical key and body; never generate a new key merely because a request timed out.
- `READ COMMITTED` is explicit. No in-memory financial truth. Horizontal scaling shares one transactional DB. Database failure gives 503 with no false payment success.
- Tenant identity is derived solely from the credential. Queries bind tenant explicitly; RLS adds protection from accidental omission. `SET LOCAL` is transaction scoped and clears at commit/rollback. RLS is not isolation from a compromised runtime application or database credential capable of setting tenant context. Database owner/admin remains trusted. Credentials may finish already-authenticated in-flight requests during revocation; hard cutover requires draining those requests.
- Audit and outbox are append-only for runtime role (no UPDATE/DELETE grant). They are not tamper-proof against the database owner. Outbox delivery, leasing, retries, consumer inbox and event signing are Block 06, not claimed here. No messages are sent to backend yet.
- Runtime rejects direct or inherited privileged/owner roles. No raw token in database; only SHA-256 digest of 256-bit random secret. TLS, network separation, restricted operator CLI, secret injection, no request/body/token logs. Provider tokenization and PCI scope remain future work; this API accepts no card numbers.

## Contract and evolution
The OpenAPI file documents exactly the implemented surface. Future directions are not exposed as placeholder endpoints. Status currently only `draft`; later migrations extend constraints and status modeling. Idempotency payload version stays `payment_intents.create.v1`; change its canonicalization only with explicit compatibility design. Future Core, Protocol, Adapters, Routing, Settlement, FX, Risk and other modules become workspace crates only when implemented. Keep independent lifecycle models and no real money until licensed provider integrations are proven.

## Operational boundaries
Production/staging enforce PostgreSQL TLS certificate+hostname verification. HTTP service is private behind HTTPS ingress; ingress must enforce TLS, request timeouts, distributed rate limits, network policies, and strip untrusted forwarded headers. These are deployment requirements, not implemented public ingress infrastructure. No real payment endpoint or test provider exists. Startup validates schema and role, readiness probes DB connectivity, liveness probes process. Structured logs carry generated request IDs and optional client correlation UUID. Metrics/tracing exporters, active delivery, recovery drills, and real deployment topology remain outstanding. No claim of PCI DSS, regulatory compliance, or production readiness.

## Block 02 — Ledger extension

The current repository adds an independent append-only accounting module within the existing domain and service crates, not a separate microservice. Three tables and a second migration provide immutable accounts, journal headers and lines; read/write ledger roles are separate from intent roles. See [LEDGER.md](LEDGER.md) for current semantics and boundaries. Draft payment intents still do not post entries. Ledger posting is not payment execution. Existing outbox delivery remains deferred.

## Block 03 extension

A pure Rust lifecycle state machine sits above an append-only PostgreSQL event stream; transaction-scoped advisory locking serializes commands and verified evidence. Durable operation claims prevent redispatch after uncertainty. Each revision writes its outbox record atomically. Old draft and ledger APIs remain unchanged in meaning; new lifecycle APIs are separate. See [LIFECYCLE.md](LIFECYCLE.md) for the trust boundary and remaining work.


## Block 04 update

Block 04 adds an immutable account-specific Provider Capability Registry and dedicated `kepler-payments-protocol` crate. The internal bridge persists method/route binding with the lifecycle claim. See [PROTOCOL.md](PROTOCOL.md).


### Block 05 dependency and SQL safety update

Cargo.lock is now part of the cumulative repository. The initial audit of the previous SQLx
0.8.6 lock resolution flagged two vulnerable optional SQLite/MySQL packages, neither in the
active PostgreSQL feature tree. Rather than ignoring either advisory or stripping the audit,
upgrade the toolchain to Rust 1.94.0 and SQLx to 0.9.1. SQLx now enforces literal safe SQL;
the four Ledger JSON queries use compile-time concat of fixed SQL fragments and unchanged bound
parameters. Test table-count queries are literals. No financial arithmetic, schema version 1–4,
HTTP payloads, or booking logic changed. The replacement resolves the two vulnerability findings;
Chrono's unmaintained advisory remains a warning with no fixed release, tracked for migration
to a maintained time library with exact timestamp/API compatibility in a later block.

## Block 06 extension

The original outbox and lifecycle streams now have transactional enqueue triggers and separate RLS-protected delivery and read-only recovery state. Verified callback receipts are append-only. Native and Worker consumers share the versioned HTTP contract, not the database. See [RELIABILITY.md](RELIABILITY.md).

## Block 07 extension

The routing module and protocol types add durable, explainable planning and append-only policy, health and observed telemetry. The route is revalidated under intent and route locks at the original unique claim boundary. This preserves the same service, PostgreSQL and transactional outbox, without booking duplication or a new microservice. See [ROUTING.md](ROUTING.md).

## Block 08 extension

Multi-currency accounting uses exact rational directional rate publications and immutable quote snapshots. FX records are posted as two linked balanced ledger journals in one PostgreSQL transaction with a deferred pair guard. No new microservice, booking logic, currency trading or bank execution. See [FX.md](FX.md).

## Block 09 extension

Settlement plans, component budgets, capture allocations, reclassifications,
eligibility revisions, payout batches and state history are append-only records.
PostgreSQL RLS and per-tenant advisory transaction lock serialize mutations including
cross-intent batches. Constraints verify position conservation, reservation caps,
exact journal linkage, actor roles and transaction closure. Deferred outbox
notification per affected intent preserves existing delivery. Internal obligations
and actual money movement remain separate. See [SETTLEMENT.md](SETTLEMENT.md).
