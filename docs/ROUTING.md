# Block 07 — Smart Payment Routing

## Contract and trust boundary

Routing is a deterministic, tenant-isolated financial infrastructure module, not a bank connection.
The operator requests a route **after** the initial authorization command has been queued and
**before** provider tokenization and execution. The immutable authorization operation is the only
source of amount and currency. Country, payment method, risk ceiling and partial-capture requirement
must come from the trusted backend and contractual checkout context, not an unvalidated end-user claim.
The service does not infer country, authenticate the customer, quote real bank fees, execute fraud
screening or implement the booking engine. Only configured provider routes are considered.

```text
kepler-backend (verified quote, country, method)
  -> create draft -> queue authorize -> POST routing/plan
  -> selected route or no candidate
  -> tokenize using selected provider/account; associate token with decision + route
  -> trusted executor, unique transactional dispatch claim
  -> original provider only -> verified evidence / unknown -> read-only recovery
  -> capture/cancel pinned to original provider
```

No network call, ledger posting or funds movement occurs during planning.
A decision is **not** a dispatch permit.

## Route selection

A candidate must pass all hard gates:
- tenant and immutable provider route, enabled and matching runtime sandbox/live environment;
- exact method/currency/amount support for authorization, capture and cancel, with lookup;
- partial capture support when requested (subsequent partial amounts still need capability validation);
- explicit enabled policy for exact country/method/currency, configured min/max and risk limit;
- estimated fee strictly below the amount; valid fresh availability report;
- not explicitly excluded and not blocked by recent fault circuit.

All amounts are canonical nonnegative integer minor units. The fee estimate is
`fixed_fee_minor + ceil(amount_minor * fee_bps / 10000)` using checked i128 intermediate
arithmetic. It is **not** a settlement fee, a ledger entry, an exchange quote or a promise that the
bank will charge that rate. No floating-point calculations or cross-currency comparison.

For eligible routes, lower score is preferred:

```text
fee_bps_effective = ceil(estimated_fee_minor * 10000 / amount_minor)
success_bps = floor((confirmed + 5) * 10000 / (authorizations + 10))
score = 4 * fee_bps_effective
      + 3 * (10000 - success_bps)
      + 5 * configured_risk_bps
      + min(latency_ms, 10000) / 10
      + 10 * priority
      + (3000 if degraded else 0)
```

UUID ascending is the deterministic tie-break. Weights are an engineering default, v1;
changing them requires a reviewed release and an audit-compatible algorithm revision.
There is no observed success statistic for an unused route: the neutral prior avoids fabricated
100% success. Counts are based on the last 1,000 durable initial authorization claims in seven
days and verified successful terminal evidence. Unknown, in progress and rejected claims are
not successes. Latency is the arithmetic mean of up to 100 most recent actual adapter dispatch
measurements in seven days, or the explicitly supplied health measurement if no history exists.
A fault is timeout, adapter error, unknown or unnormalizable evidence. Three consecutive faults
in the last five minutes exclude the route for new plans until that window clears. This is a
conservative rolling gate, not a distributed half-open probe scheduler. Concurrent already
committed operations are not canceled; no automatic retry or switch follows a fault. Measurement
persistence is best-effort only, never a source of financial truth. A missing/expired/unavailable
health report always fails closed regardless of measured history.

## Configuration (offline protected owner CLI)

A route registration alone is not enough to authorize. A protected operator must publish a policy
for each allowed country/method/currency scope, and report health using trusted observations.
The following files are **synthetic local configuration examples**, not actual banking terms.
Never put bank secrets, PAN, CVV, PIN or tokens into JSON or reference strings.
For an existing route whose capabilities support the entire configured range:

```json
{
  "country": "UZ",
  "method": "card",
  "currency": "USD",
  "enabled": true,
  "minimum": "100",
  "maximum": "1000000",
  "fixed_fee_minor": "0",
  "fee_bps": 100,
  "risk_bps": 100,
  "priority": 0,
  "contract_ref": "local-test-contract-v1"
}
```

```json
{
  "availability": "available",
  "latency_ms": 100,
  "ttl_seconds": 120,
  "source_ref": "local-test-health"
}
```

```bash
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- \
  routing-policy-publish "$TENANT_UUID" "$ROUTE_UUID" policy.json
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- \
  routing-health-report "$TENANT_UUID" "$ROUTE_UUID" health.json
```

Each publication appends a revision, with DB observation time for health and TTL 30–900 seconds.
Current runtime role cannot modify policies or health. For maintenance, publish unavailable
health or a disabled policy; permanent route disable remains supported. Old revisions stay
readable for audit. No automated polling or health-reporting credentials are introduced here;
use an independently protected operational process, **not** the public gateway or client app.
Set actual fee/limit/risk metadata only from checked partner agreements and risk reviews.

## HTTP and SDK integration

Both endpoints use Cloudflare Access at ingress and origin service Bearer, plus correlation
and request IDs. Existing tenant and role checks apply. POST requires payment_operator,
GET requires payment_reader/operator/executor. Use a distinct idempotency key per decision revision.

```http
POST /v1/payment-intents/{intent_id}/routing/plan
Idempotency-Key: routing-auth-1
Content-Type: application/json
```

```json
{
  "country": "UZ",
  "method": "card",
  "require_partial_capture": false,
  "max_risk_bps": 1000,
  "exclude_routes": []
}
```

201 = new immutable decision; 200 = identical replay, even after lifecycle progress.
409 = changed request for same key, changed immutable routing context or already-claimed operation.
A null selected_route_id means no eligible route; the full candidate audit explains why.
No authorization has occurred. Payment amount/currency cannot be supplied in this request.
The candidate list is capped at 128 configured tenant routes; exceeding that cap fails explicitly.
Read decisions via GET /v1/payment-intents/{intent_id}/routing/decisions?after=0&limit=5
(exclusive revision cursor, default 1, maximum 5). State and all candidate scores, policy/health
revisions, fee estimates and rejection codes are returned. Actor, correlation and request
identifiers are persisted in the DB. Audit is tenant-specific; never expose these internal
configuration results to end-user apps.
The Rust client supplies plan_route and routing_history methods with role/context, header,
request identity, order, bounds and deterministic winner validation. Deploy SDK and origin
together because /v1/context capabilities are an exact contract.

## Fallback and execution fencing

Only before a dispatch claim: the trusted operator can request another revision with
a **new** key and explicit excluded routes. Country/method/partial/risk context cannot change
within that authorization. Obtain a fresh provider token for that choice. Any previous
decision is invalid for new execution, including a same-key replay of an old decision.
All provider authorization money changes still use the existing lifecycle guards.
The latest decision, age at most five minutes, provider identity, method, amount, environment,
same policy revision, eligibility and current health/circuit are rechecked under intent lock
and provider route lock, inside the transaction that establishes the binding and unique
dispatch claim. A DB trigger requires the latest selected decision on new bindings.
The Rust RoutedInstrument wrapper checks route and decision association before claim.
It is deliberately not a cryptographic provider assertion: trusted checkout must acquire
the token through that provider's actual account; the adapter must validate the account.
No raw token is persisted or logged by routing.

**After the claim commits, even an upstream decline, timeout, restart, or unverified result
does not permit fallback to another provider.** Read-only reconciliation uses the original
binding. A later independent intent, if justified, is an explicit business decision after
resolution; it is never automatically spawned. Existing capture/cancel paths remain
pinned (disabled routes cannot dispatch; lookup is still permitted).
The default HTTP executable has no live dispatch endpoint or bank worker. The isolated
Stripe sandbox CLI requires the decision UUID as its last argument for initial authorization.
Follow-up operations and lookup do not accept a decision UUID. Actual provider connectivity
remains subject to explicit credentials, agreements and external testing.

## Database and rollout

Migration 0007 is additive: four RLS tables, append-only protections, indexes, provider
binding decision FK and insert trigger. Prior bindings retain null decision IDs; they
are not falsely backfilled with fabricated routing choices. The existing immutable binding
and recovery semantics still apply to these intents.

1. Stop old writers/executors and recovery workers, preserve database backup.
2. Run admin migrate and reapply infra/grant-runtime.sql with restricted runtime account.
3. Check readiness and independent infra/routing-integrity.sql with protected audit account.
4. Publish real reviewed policies and fresh health only for approved routes.
5. Roll service, SDK and executor together, verify first in a disposable sandbox.
6. Run existing ledger/lifecycle/provider/reliability integrity checks as well.
7. If deployment fails, stop new dispatch, preserve data and reconcile original claims.
   Do not downgrade to an older binary that can bypass planning; roll forward with a
   compatible reviewed fix. No down migration removes financial records.

No migrations are applied to Cloudflare D1, and no backend code is modified. Existing
transactional outbox is for financial lifecycle events, not advisory routing decisions.
Block 08 multi-currency, real risk/compliance and production operation remain separate.
