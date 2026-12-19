-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
SELECT b.tenant_id,b.intent_id,b.route_id FROM kepler_payments.provider_intent_bindings b
 LEFT JOIN kepler_payments.routing_decisions d ON d.tenant_id=b.tenant_id AND d.id=b.routing_decision_id
 WHERE b.routing_decision_id IS NOT NULL AND
 (d.id IS NULL OR d.intent_id<>b.intent_id OR d.selected_route_id IS DISTINCT FROM b.route_id
  OR d.request->>'method' IS DISTINCT FROM b.method
  OR NOT EXISTS (SELECT 1 FROM kepler_payments.payment_lifecycle_events e
   WHERE e.tenant_id=b.tenant_id AND e.operation_id=d.operation_id AND e.intent_id=b.intent_id
   AND e.event_type='dispatch_claimed' AND e.provider_route=b.route_id::text))
 ) THEN RAISE EXCEPTION 'routing integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT d.tenant_id,d.id FROM kepler_payments.routing_decisions d
 WHERE NOT EXISTS (SELECT 1 FROM kepler_payments.payment_lifecycle_events e
 WHERE e.tenant_id=d.tenant_id AND e.intent_id=d.intent_id AND e.operation_id=d.operation_id
 AND e.event_type='command' AND e.snapshot#>>'{last_operation,kind}'='authorize'
 AND e.snapshot#>'{last_operation,money}'=d.decision->'money')
 OR d.request IS DISTINCT FROM d.decision->'request'
 ) THEN RAISE EXCEPTION 'routing integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT d.tenant_id,d.id FROM kepler_payments.routing_decisions d
 WHERE d.selected_route_id IS DISTINCT FROM
 (SELECT (c->>'route_id')::uuid FROM jsonb_array_elements(d.decision->'candidates') c
  WHERE c->>'rejection' IS NULL AND c->>'score' IS NOT NULL
  ORDER BY (c->>'score')::bigint,(c->>'route_id')::uuid LIMIT 1)
 ) THEN RAISE EXCEPTION 'routing integrity assertion 3 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT m.tenant_id,m.operation_id FROM kepler_payments.routing_attempt_measurements m
 LEFT JOIN kepler_payments.reconciliation_jobs j ON j.tenant_id=m.tenant_id AND j.operation_id=m.operation_id
 WHERE j.operation_id IS NULL OR j.route_id<>m.route_id
 OR NOT EXISTS (SELECT 1 FROM kepler_payments.payment_lifecycle_events e
  WHERE e.tenant_id=m.tenant_id AND e.operation_id=m.operation_id AND e.event_type='dispatch_claimed'
  AND e.provider_route=m.route_id::text)
 ) THEN RAISE EXCEPTION 'routing integrity assertion 4 failed'; END IF;
END $audit$;
SELECT count(*) AS decision_count,count(*) FILTER(WHERE selected_route_id IS NULL) AS no_candidate_count FROM kepler_payments.routing_decisions;
SELECT count(*) AS measurements,count(*) FILTER(WHERE fault) AS faults FROM kepler_payments.routing_attempt_measurements;
SELECT count(*) FILTER(WHERE routing_decision_id IS NULL) AS grandfathered_bindings,
 count(*) FILTER(WHERE routing_decision_id IS NOT NULL) AS planned_bindings FROM kepler_payments.provider_intent_bindings;
COMMIT;
