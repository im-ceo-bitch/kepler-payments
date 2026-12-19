# Block 18 — Incremental change manifest

Apply after Block 17 to kepler-payments. Root-relative overlay; no deletions,
no previously delivered unrelated files. Backend Stage 06 + Block 17 requires
no additional source overlay.

| File | Change |
| --- | --- |
| README.md | Current status, activation and verification links |
| FILES.txt | Complete repository source inventory after overlay |
| crates/client/src/lib.rs | Typed capture evidence query, strict result validation |
| crates/domain/src/settlement.rs | Capture evidence/page/allocation models and unit invariants |
| crates/service/src/settlement.rs | Shared registered capture predicate, paged tenant-scoped discovery, funding guard |
| crates/service/src/settlement_http.rs | Authorized strict bounded GET |
| crates/service/src/bin/stripe_sandbox.rs | Shared test-only CLI guard and authenticated read-only preflight |
| crates/service/tests/foundation.rs | Local/external scenario wiring, pagination, security assertions |
| crates/service/tests/foundation/banking_activation.rs | Full two-booking DB/HTTP scenario with lost replies and recovery |
| integration/backend-stage17/block18_wire.rs | Portable cross-repository decoder/SQL test, not a runtime module |
| openapi/v1.yaml | Additive endpoint and strict typed schemas |
| docs/BANKING_ACTIVATION_18.md | Activation/verification runbook and rollout/rollback |
| docs/CHANGES_BLOCK_18.md | This overlay manifest |
| docs/INTEGRATION.md | Backend compatibility boundary |
| docs/SETTLEMENT.md | Registered capture discovery and allocation |
| docs/STRIPE_SANDBOX.md | Preflight and manual external gate |
| docs/VERIFICATION.md | Current verification pointer |
| docs/VERIFICATION_BLOCK_18.md | Actual test results and remaining blockers |

No Cargo.lock, SQL migration, role grant, Docker or CI workflow changes.
The new GET is additive; do not reinterpret evidence as available bank
balance. Existing Block 17 delivery receipts and idempotency semantics
remain intact. This is a local integration candidate, not a live bank enablement.
