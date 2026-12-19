# Block 18 — Verification report

Scope: incremental release based on Block 17; executed against Rust 1.94.0,
isolated PostgreSQL 16.2, and the available Backend Stage 06 + Payments Block
17 source. No production system or customer money was used.

## Executed checks

| Check | Actual result |
| --- | --- |
| Rust formatting (workspace) | Passed |
| Clippy (workspace, all targets, all features, locked, warnings denied) | Passed |
| Default service build check (no default features) | Passed; no Stripe sandbox normal dependency |
| Full Payments workspace tests (all targets/features, locked) | 85 passed, 0 failed, 2 ignored |
| Explicit historical database upgrade test | 1 passed (previously ignored in full run) |
| Extra tests against upgraded database | 4 passed (checkout, risk, reconciliation, local booking-to-settlement) |
| Fresh DB migration | All 14 existing SQLx migrations applied |
| Financial integrity SQL | Passed on fresh, upgraded and restored database |
| Runtime grants | Verified on fresh, upgraded and restored database |
| Logical backup and restore | Executed pg_dump/pg_restore and verified data identity/integrity |
| Backend integration wire test | 1 passed; 25 actual locally generated envelopes |
| OpenAPI | 72 paths, 80 operations, 136 schemas checked; 1184 local references resolved |

Commands used include:
```bash
cargo +1.94.0 fmt --all -- --check
cargo +1.94.0 clippy --offline --workspace --all-targets --all-features --locked -- -D warnings
cargo +1.94.0 test --offline --workspace --locked --all-targets --all-features -- --test-threads=4
cargo +1.94.0 check --offline --locked -p kepler-payments-service --no-default-features
```

The local integration test uses the real REST router, actual PostgreSQL,
existing tenant/authentication policies, and a dedicated test-only adapter.
It races executors, deliberately discards four operation replies, and
recovers via the existing read-only lease worker. It verifies the captured
travel contract has exactly one balanced journal (2000 minor units debited,
2000 credited across three lines), cancellation has no journal, repeated
funding cannot double-post, unknown results do not permit redispatch, and
the provider-evidence read is role/tenant scoped. Existing partial-capture
coverage now asserts sequence pagination and refreshed allocated states.

The backend harness processed the **same** 25 exported envelopes (16
lifecycle, 4 travel, 3 settlement and 2 draft) with the actual Rust decoder
and SQLite schema from Backend Block 17. Replay under a new delivery lease,
reordering, booking mapping and exact 2000-minor-unit summary all passed.
This is not a test of live Worker/D1 transport; it intentionally asserts no
automatic booking paid-state mutation. The full Backend test suite was not
rerun in this block. The cross-repository harness initially exposed that
Backend does not enable UUID v4 generation; corrected the test to derive a
distinct UUID without adding a dependency, then reran successfully.

## Not executed / release blockers

The other ignored test is the external Stripe sandbox scenario. It was
implemented using the real existing adapter and retained as a manual gate
but was not executed: no approved test account/key was available. Neither
preflight nor any payment request was sent to a real provider. No production
money movement, card acquisition, regulated service or bank settlement is
confirmed. Local adapter results are not real bank results. Independent bank
statement reconciliation, real acquiring agreements, Cloudflare Access and
D1 staging, CI runner checks, advisory refresh, release/container build and
independent security/compliance review remain required. No migrations,
dependency versions, workflow configuration or security gates changed.

For reproducible local and external commands, see
[BANKING_ACTIVATION_18.md](BANKING_ACTIVATION_18.md).
