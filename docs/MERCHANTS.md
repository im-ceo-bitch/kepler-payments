# Block 12 — Merchant & Partner API

## Scope and boundaries

Kepler uses the existing stable organization tenant UUID, not a second booking
engine and not a bank account. One managed merchant equals one Kepler tenant.
A partner belongs to exactly that tenant and has its own stable UUID, used as
the counterparty ID of existing supplier, tour-operator and processor payable
components. The same real company serving multiple tenants gets a separate
tenant-scoped identity and credential. No cross-tenant aggregation or transfer.

Existing pre-Block-12 tenant IDs are preserved as internal/legacy tenants. The
new admission gates are enabled by registering a managed merchant and cannot be
silently backfilled over existing payment intents. Before exposing a legacy
tenant externally, perform a separately reviewed migration/reconciliation. Do
not issue external access to legacy payment or ledger roles. Provision a fresh
managed tenant and its pending organization before giving operational payment
credentials. Only trusted offline operators create tenants and issue credentials.
This decision preserves existing payments and prevents accidental activation of
old records under a new legal identity.

No regulated account, stored balance, money custody, bank transfer, KYC/KYB
provider or regulatory approval is created by this block. Evidence references
must be externally verified by an authorized independent reviewer. No raw
passport, card or personal documents are stored here. A two-character country
code is a syntactic identifier and does not prove legal residence or eligibility.
Service owners must verify applicable contracts and permissions before activation.

## Organization onboarding and policy

- Register a pending merchant with `POST /v1/merchants` using the authenticated
  tenant ID, profile and policy. Only `merchant_operator`; no money admission.
- Independently verify the company, agreement, KYB and KYC when required using
  the separate compliance process. Reviewer records opaque evidence refs with
  `activate`, expected revision and bounded expiry. A review can be renewed
  before expiration. Expired evidence makes an active record ineligible for new
  payment admission; read APIs preserve its last recorded status and review expiry.
- Register a pending partner with `POST /v1/partners` using the stable partner ID
  and profile (no merchant policy). Independent review is required before new
  allocations to the partner or issuing a partner credential. Registration is
  supported once the merchant profile exists, even before merchant approval.
- A reviewer may suspend an account or renew evidence. Merchant configuration
  revisions are separately recorded with a reason. Reviewer cannot be the
  same credential as the initial maker. Roles are credential-scoped, not human
  identity proof; operator must enforce separation of actual people.
- All state and policy revisions are append-only; stale revisions and changed
  idempotency payloads conflict. The merchant profile identity is immutable;
  legal identity change requires a reviewed migration, not overwriting old
  financial attribution. Normal renewals/configuration do not rewrite history.

Example registration (real tenant UUID must replace sample):
```json
{
  "id": "11111111-1111-4111-8111-111111111111",
  "profile": {
    "legal_name": "Example Travel Company",
    "external_ref": "backend-organization-123",
    "country": "UZ",
    "category": "travel_agency",
    "kyc_required": true
  },
  "policy": {
    "limits": [
      {"currency": "USD", "transaction_max_minor": "150000", "daily_max_minor": "500000"}
    ],
    "platform_margin_cap_bps": 1000,
    "settlement_delay_days": 2
  }
}
```
Activation:
```json
{
  "kind": "activate", "expected_revision": 1,
  "review": {
    "agreement_ref": "contract-record-123",
    "kyb_ref": "verified-kyb-record-123",
    "kyc_ref": "verified-kyc-record-123",
    "valid_until": "2027-06-01T00:00:00Z"
  }
}
```
Dates are examples; use the actual authorized contract/evidence expiration.
Use `{"kind":"suspend","expected_revision":2,"reason_ref":"review-hold"}`
or `configure` with expected revision, full policy and reason_ref. Policy is
required only for merchant registration, null or omitted for partner.

## Financial fences

Policy currencies must be unique; positive per-transaction maximum and UTC-day
maximum must use exact integer minor units. All new drafts and new authorization
commands and claims for a managed tenant require active, unexpired review.
Two **separate** conservative per-UTC-day counters are evaluated in the database
under an organization-wide transaction advisory lock: sum of **created drafts**
and sum of **unique authorization dispatch claims**, respectively. Authorization
command checks current claim headroom but does not reserve it; only the claim
consumes it. The database rechecks the claim. Same-key draft replay does not
consume more headroom. A failed or abandoned draft/claim consumes that day's
headroom by design; no potentially unsafe release after a timeout. The cap is
not a live bank balance or legal credit limit. Currency limits are independent;
no implicit FX conversion. A policy reduction can block new admission until
headroom returns, while earlier confirmed money remains recorded.

New managed authorizations require an existing pinned settlement plan and
approved, unexpired partners for its payable components. Capture commands and
claims check merchant approval; successful provider evidence already in flight
and cancellation, recovery, refunds and existing settlement obligations are not
blocked by suspension. Suspension cannot recall an already committed dispatch;
resolve it through the original provider before any response. A partner's
suspension does not erase or automatically freeze existing liabilities or
permit new plan creation with that partner. Any legal hold on payout must be
implemented by the authorized settlement/risk workflow, not by dropping history.

The initial settlement plan pins the approved policy record. Total platform
margin budget (including later adjustment/reclassification) is at most
floor(total_minor * platform_margin_cap_bps / 10000). All calculations
are integer/exact PostgreSQL numeric. Partner due dates are at least plan
creation + negotiated delay in days. Existing plans retain their pinned policy;
there is no automatic repricing or invented commission calculation. The Rust
Policy::quote method computes the maximum margin, not an automatic charge.
The real split still comes from an authoritative backend quote and settlement
allocations. Payable account must match the partner ID using the existing
Ledger/Settlement invariant. No second ledger or duplicate booking logic.

## RBAC and API credentials

| Role | Scope |
|---|---|
| merchant_reader | tenant organizations, profiles, current partner obligations, gross reports |
| merchant_operator | same reads plus merchant/partner registration |
| merchant_reviewer | same reads plus review, configuration and suspension |
| partner_reader | only credential-bound own profile, own obligation totals and own event feed |

Existing payment, ledger, settlement, refund and event consumer roles remain
separate. External partners NEVER receive tenant-wide ledger, payment executor,
settlement operator or outbox consumer credentials. The partner UUID is bound
to the credential row at creation and immutable, including on rotation.
Authentication uses the existing random 256-bit token and constant-time digest
comparison. The transaction sets tenant scope and partner scope; restrictive
RLS policies independently filter organization and notification records.
Financial aggregate queries always bind the authenticated partner UUID; partner
tokens are never authorized for general Ledger or Settlement API routes.
No direct DB connection is granted to external merchants or partners.

Use dedicated authenticated admin CLI on private host:
```sh
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- tenant-create "$TENANT"
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- credential-issue "$TENANT" merchant_operator 30
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- credential-issue "$TENANT" merchant_reviewer 30
# Only after approval; one-time secret output. Store in secret manager, never in CI logs.
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- partner-credential-issue "$TENANT" "$PARTNER" 30
cargo run --locked -p kepler-payments-service --bin kepler-payments-admin -- credential-revoke "$OLD_CREDENTIAL_ID"
```
Existing credential-issue cannot issue an unbound partner_reader. Rotation:
issue new token for same partner while active, securely deliver and test, then
revoke old ID. Existing credentials of suspended/expired organizations can read
historical obligations and notices until token expiry/revocation. Revoke if access
itself must stop. A new partner key can only be issued while that partner has
a valid active review. No secret is returned by the REST management APIs.

## API v1 and reports

All POSTs require Idempotency-Key, authenticated role and correlation tracing.
201 new record; 200 replay (original immutable response); 409 stale revision,
state or idempotency conflict. 400 malformed/invalid request. All reads
tenant-fenced. See openapi/v1.yaml for explicit schemas and error contracts.

| Method | Path | Purpose |
|---|---|---|
| POST/GET | /v1/merchants | register / read own merchant |
| POST | /v1/merchants/commands | review, suspend, configure |
| GET | /v1/merchants/history | revisions after cursor |
| GET | /v1/merchants/report | gross period flows |
| POST/GET | /v1/partners | register / paginated list |
| GET | /v1/partners/{id} | internal management read |
| POST | /v1/partners/{id}/commands | review or suspend |
| GET | /v1/partners/{id}/history | internal history |
| GET | /v1/partners/{id}/report | internal partner obligations |
| GET | /v1/partners/self | own profile and review expiry |
| GET | /v1/partners/self/report | own obligations by currency |
| GET | /v1/partners/self/events | own durable event feed |

Report interval is UTC dates [from, until), 1–31 days. Issued-at/recorded-at gross
draft amounts, confirmed capture increments, actual successful refund postings,
dispute debits, compensations and confirmed partner payout records are separate
columns. Do not net currencies, treat drafts as revenue or infer cash balances.
Partner report provides current budget, accrued, payout reserved, paid,
return reserved (liability portion), returned liability and remaining free
liability, aggregated by currency. The available liability is not a bank balance
and is not automatic payout permission. Wide sums use decimal strings; no floats,
no i64 aggregation overflow. History cursors are revision sequences, list cursor
is UUID (rescan for concurrent inserts with smaller IDs).

## Partner events and webhook transport

The existing reliable internal Outbox remains unchanged. In the same database
transaction, settlement and return outbox records project to immutable
`partner_notifications` rows limited to the partners actually affected by
the referenced components/batch/case. The feed contains only opaque event ID,
contiguous partner sequence, kind (`settlement_changed` or `return_changed`),
and creation time. It omits booking IDs, other partners, amounts and provider
details. A notice invalidates the partner's read model; it is not bank evidence
or an order to pay. Failed writes roll back projection with the financial event.

The gateway or partner pulls GET /v1/partners/self/events?after=0&limit=20,
durably applies each event and stores its last contiguous sequence; retry from
that cursor after a failure. Payload ID is deduplication identity. Duplicate
delivery from a repeated GET is intentional. The trusted gateway may use the
Rust SDK's `partner_webhook::SigningKey` with a separately provisioned random
32-byte signing secret bound to the expected partner. SDK signs a selected
event from a validated feed (rejecting another partner's feed). It produces
raw JSON PartnerWebhookEnvelope and these recommended HTTP headers:

- X-Kepler-Webhook-Key-Id: signing key ID
- X-Kepler-Webhook-Timestamp: canonical Unix seconds
- X-Kepler-Webhook-Signature: v1=lowercase hex HMAC-SHA256

HMAC input is UTF-8 string `kepler.partner.webhook.v1\n<key_id>\n<timestamp>\n`
followed by **exact raw JSON body bytes**. The verifier authenticates the raw
bytes and key ID, expected partner and delivery timestamp (±300 seconds), then
parses the strict envelope. Transport must reject duplicate headers, use HTTPS,
bound body size (16 KiB), allowlisted partner-owned callback origins and no
redirects, and persist processed event IDs/contiguous sequence before acknowledging.
A retry uses the same event ID and sequence, freshly signed with delivery time.
Do not put signing secrets or tokens into callback payload/logs. Rotation selects
the correct key ID using a controlled key registry. Timestamp checking alone
does not prevent all replay; persistence/deduplication is mandatory.

**No automatic outbound HTTP sender, callback URL registry, partner endpoint
verification or delivery-ack worker is deployed by this block.** The feed and
signing/verification contract are functional; the authorized external gateway
must persist delivery state and configure approved destinations before push
webhooks can be enabled. Do not expose the tenant-wide Outbox to a partner.

## Migration and rollout

Install this ZIP over installed Block 11. Pause writers/workers, take backup
and verify restore, apply migration 0012 with the existing admin CLI, reapply
runtime grants, deploy matching service and SDK. Migration adds credential scope,
three RLS tables, history projection, indexes and admission/commission/notification
triggers. Existing legacy tenants retain existing behavior until explicitly
onboarded. No historical financial data are modified by migration. Update RBAC
capability consumers. Run `infra/merchant-integrity.sql` plus earlier checks as
authorized audit owner, verify real backend IDs and all contractual permissions.
If rollback required, disable new merchant admission and correct forward;
do not drop posted records, policy snapshots or notices. Test production-sized
index creation and lock duration before deployment.

Remaining restrictions: real KYB/KYC integration and proof verification,
regulatory or banking contracts, external webhook sender and live bank execution,
production monitoring/HTTP rate limiting and load validation are separate
dependencies. Actual kepler-backend and GitHub repository were not modified.
