-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
SELECT b.tenant_id,b.intent_id,b.route_id FROM kepler_payments.provider_intent_bindings b
LEFT JOIN kepler_payments.provider_routes r ON r.tenant_id=b.tenant_id AND r.id=b.route_id
WHERE r.id IS NULL
 ) THEN RAISE EXCEPTION 'provider integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT b.tenant_id,b.intent_id,b.route_id FROM kepler_payments.provider_intent_bindings b
WHERE NOT EXISTS (SELECT 1 FROM kepler_payments.payment_lifecycle_events e WHERE e.tenant_id=b.tenant_id AND e.intent_id=b.intent_id AND e.event_type='dispatch_claimed' AND e.provider_route=b.route_id::text)
 ) THEN RAISE EXCEPTION 'provider integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT b.tenant_id,b.intent_id,e.id FROM kepler_payments.provider_intent_bindings b
JOIN kepler_payments.payment_lifecycle_events e ON e.tenant_id=b.tenant_id AND e.intent_id=b.intent_id
WHERE e.event_type='dispatch_claimed' AND e.provider_route IS DISTINCT FROM b.route_id::text
 ) THEN RAISE EXCEPTION 'provider integrity assertion 3 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT account_ref, count(*) AS route_count
FROM kepler_payments.provider_routes
WHERE manifest->>'adapter'='stripe-sandbox-v1'
GROUP BY account_ref HAVING count(*)>1
 ) THEN RAISE EXCEPTION 'provider integrity assertion 4 failed'; END IF;
END $audit$;
COMMIT;
