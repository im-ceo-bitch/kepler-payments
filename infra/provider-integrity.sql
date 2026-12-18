-- Read-only report, execute as protected audit/owner account. Expect zero rows in each result.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SELECT b.tenant_id,b.intent_id,b.route_id FROM kepler_payments.provider_intent_bindings b
LEFT JOIN kepler_payments.provider_routes r ON r.tenant_id=b.tenant_id AND r.id=b.route_id
WHERE r.id IS NULL;
SELECT b.tenant_id,b.intent_id,b.route_id FROM kepler_payments.provider_intent_bindings b
WHERE NOT EXISTS (SELECT 1 FROM kepler_payments.payment_lifecycle_events e WHERE e.tenant_id=b.tenant_id AND e.intent_id=b.intent_id AND e.event_type='dispatch_claimed' AND e.provider_route=b.route_id::text);
SELECT b.tenant_id,b.intent_id,e.id FROM kepler_payments.provider_intent_bindings b
JOIN kepler_payments.payment_lifecycle_events e ON e.tenant_id=b.tenant_id AND e.intent_id=b.intent_id
WHERE e.event_type='dispatch_claimed' AND e.provider_route IS DISTINCT FROM b.route_id::text;

-- Block 05: should return zero rows; an account cannot be shared across sandbox routes.
SELECT account_ref, count(*) AS route_count
FROM kepler_payments.provider_routes
WHERE manifest->>'adapter'='stripe-sandbox-v1'
GROUP BY account_ref HAVING count(*)>1;

COMMIT;
