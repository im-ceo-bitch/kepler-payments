-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
SELECT e.tenant_id,e.id FROM kepler_payments.outbox_events e
 LEFT JOIN kepler_payments.outbox_delivery d ON d.tenant_id=e.tenant_id AND d.event_id=e.id
 WHERE d.event_id IS NULL
 ) THEN RAISE EXCEPTION 'reliability integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT l.tenant_id,l.operation_id FROM kepler_payments.payment_lifecycle_events l
 JOIN kepler_payments.provider_intent_bindings b ON b.tenant_id=l.tenant_id AND b.intent_id=l.intent_id AND b.route_id::text=l.provider_route
 LEFT JOIN kepler_payments.reconciliation_jobs j ON j.tenant_id=l.tenant_id AND j.operation_id=l.operation_id
 WHERE l.event_type='dispatch_claimed' AND j.operation_id IS NULL
 AND NOT EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events t WHERE t.tenant_id=l.tenant_id AND t.operation_id=l.operation_id AND t.snapshot#>>'{last_operation,phase}' IN ('succeeded','failed'))
 ) THEN RAISE EXCEPTION 'reliability integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT j.tenant_id,j.operation_id FROM kepler_payments.reconciliation_jobs j
 WHERE NOT EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events l WHERE l.tenant_id=j.tenant_id AND l.intent_id=j.intent_id AND l.operation_id=j.operation_id AND l.provider_route=j.route_id::text AND l.event_type='dispatch_claimed')
 ) THEN RAISE EXCEPTION 'reliability integrity assertion 3 failed'; END IF;
END $audit$;
SELECT tenant_id,count(*) FILTER(WHERE delivered_at IS NULL) AS pending,count(*) FILTER(WHERE delivered_at IS NOT NULL) AS delivered,max(attempts) AS max_attempts
 FROM kepler_payments.outbox_delivery GROUP BY tenant_id;
SELECT tenant_id,route_id,count(*) FILTER(WHERE completed_at IS NULL) AS pending,max(attempts) AS max_attempts
 FROM kepler_payments.reconciliation_jobs GROUP BY tenant_id,route_id;
SELECT tenant_id,route_id,count(*) FILTER(WHERE NOT matched) AS unmatched
 FROM kepler_payments.webhook_events GROUP BY tenant_id,route_id;
COMMIT;
