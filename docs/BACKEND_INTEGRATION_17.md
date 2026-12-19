# Block 17 — Kepler Backend Integration

## Verified source boundary

Base reconstructed from the Block 09 archive and exact Blocks 10–16 overlays.
Block 16 archive SHA-256:
`a04d362ce2410c548c25a019a4a5ca90581fb41580c2f5800cf2292f3022999b`.
Reviewed the supplied Stage 06 `kepler-backend-main.zip` (SHA-256
`c7ecc68549b820bd808f1774272139101a3b1557d23ff9e010bd2948e75eb892`):
Rust Worker 0.8.7, D1 BOOKINGS_DB named iumrah-core, HOTELS_DB, booking TEXT
IDs and integer USD cents, sealed quote commit into pilgrim_trips. The existing
legacy payment status combines manual receipts and rewards. The live GitHub
main branch could not be checked, as the connector was not authorized.

## Payments-side correction

Migrations 0009–0011 emitted settlement, travel, refund and dispute notices and
the REST schema already described all six event types. The Rust typed delivery
contract still only supported draft and lifecycle. A valid new notice could
therefore fail deserialization during a claim, roll back its lease and block
delivery. Block 17 adds the remaining variants and strict typed validation:
tenant, resource kind/ID, non-nil references, required nullable fields,
plan-vs-batch linkage, travel attempt association, return case/event identity
and revision. Existing two event types and completion API are unchanged.
The native SDK uses the same contract without another decoder change.

Added one shared synthetic fixture set with eight sample envelopes for all six
families. Protocol tests enforce round trips and rejection of mismatched event
types, identity, fields and nullable shapes. Extended real PostgreSQL settlement
and travel/return integration tests to drain every SQL-generated event through
the HTTP claim/complete API and verify exact set equality with the database.
The PostgreSQL upgrade rehearsal also exposed a prior Block 14 reconciliation
defect: SQL timestamps have microsecond precision, while JSON input could
preserve nanoseconds. Block 17 rejects any window boundary that cannot be
represented exactly in PostgreSQL; the regression test covers both protocol
and HTTP rejection. Existing records must not be rewritten: quarantine and
review any pre-existing inconsistent report detected by the integrity audit.
No new financial operations, permissions, migration or provider are introduced.
Original 14 PostgreSQL migrations are byte-for-byte unchanged. Mandatory
format/clippy issues inherited from previous updates were corrected without
suppressing lint rules or weakening tests.

## Backend companion

The separate `kepler-backend-update-payments-17.zip` targets the provided
Stage 06 backend and existing standalone hash-validating installer; keeps Stage 06 and
PRODUCTION_READY=false. It includes the actual Rust/WASM code, independent D1
migration, strict booking-owner read/draft HTTP API contract, shared fixtures,
SQLite concurrency/invariant tests, and activation runbook.

Backend receives through a bounded scheduled private Fetch consumer using
Cloudflare Access and tenant-scoped event_consumer bearer. It persists an
immutable D1 inbox + authoritative intent/booking association before ACK,
handles identical redelivery and rejects conflicting stable identity.
Early notices are retained until the mapping appears. Existing booking status
is never changed by the event. The read bridge validates a fresh authoritative
travel snapshot and current sealed booking quote before returning a minimal
USD minor-unit summary. A staging-only owner-authorized draft endpoint
persists a stable idempotency operation in D1 before calling the existing
travel attempt API; records the immutable receipt without dispatching a charge.
Legacy payment or reward evidence fences the staging cohort. No live provider
commands, ledger postings, settlement payouts or checkout are invoked by the
backend. The actual mobile applications are unchanged.

Review the backend companion runbook for separate staging flags, credential
provisioning, manual approved booking mapping, exact sealed quote handoff,
schema application, cron and validation. The bridge deliberately requires
an isolated fixture environment, specific tenant, USD exact cents and an
approved registered travel contract, not arbitrary existing bookings.

## Applying the two updates safely

1. Upload the root-relative **Payments** overlay to the payments repository
   using its existing `payments-stage-*.zip` naming convention. Confirm
   previous Blocks 01–16 source is installed. This archive only includes
   Block 17 additions/changes. In particular, no workflows/toolchain file
   change is required. Run the existing mandatory CI jobs (the ZIP extractor
   may skip CI).
2. After payment CI passes, upload the separate **Backend** overlay to the
   backend repository, not to payments. Its `update-manifest.json` contains
   SHA-256 before/after for every file and `base_stage=target_stage=06`.
   The standalone scripts/apply_update.py validator prevents overwriting a
   different revision. The actual GitHub extraction workflow **skips** the
   manifest, so validate against a fresh checkout before uploading (see
   companion runbook); do not bypass mismatches.
3. Run the backend's existing quality gate. Neither archive enables a
   Cloudflare route or trigger. Provision isolated staging using the runbook;
   verify both applications in the real staging environment before exposing
   any client path. Rollback: disable flags/cron, keep durable records,
   never revert to the old two-family decoder while delivering new event types.
   No migrations should be dropped.

## Limits

Existing manual payment flow and all live production access remain unchanged.
No production banking, Cloudflare, external payment partner or licensing
verification has been performed. No general multi-tenant public merchant
gateway, non-USD quote mapping, automatic contract generation or legacy
financial cutover is included. The backend still requires approved account
mapping and contract registration. Staged draft receipts do not imply a
successful payment. See the verification report for exact checks and remaining
release gates.
