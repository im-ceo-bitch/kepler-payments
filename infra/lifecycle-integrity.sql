-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
SELECT tenant_id,intent_id FROM kepler_payments.payment_lifecycle_events GROUP BY tenant_id,intent_id HAVING min(sequence)<>1 OR max(sequence)<>count(*)
 ) THEN RAISE EXCEPTION 'lifecycle integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH ordered AS (SELECT tenant_id,intent_id,sequence,authorized,captured,released,lag(authorized) OVER w AS prev_auth,lag(captured) OVER w AS prev_cap,lag(released) OVER w AS prev_rel FROM kepler_payments.payment_lifecycle_events WINDOW w AS (PARTITION BY tenant_id,intent_id ORDER BY sequence))
SELECT tenant_id,intent_id,sequence FROM ordered WHERE authorized<prev_auth OR captured<prev_cap OR released<prev_rel OR captured::numeric+released::numeric>authorized
 ) THEN RAISE EXCEPTION 'lifecycle integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT e.tenant_id,e.intent_id,e.id FROM kepler_payments.payment_lifecycle_events e LEFT JOIN kepler_payments.outbox_events o ON o.tenant_id=e.tenant_id AND o.lifecycle_event_id=e.id WHERE o.id IS NULL
 ) THEN RAISE EXCEPTION 'lifecycle integrity assertion 3 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT tenant_id,operation_id FROM kepler_payments.payment_lifecycle_events WHERE event_type='dispatch_claimed' GROUP BY tenant_id,operation_id HAVING count(*)>1
 ) THEN RAISE EXCEPTION 'lifecycle integrity assertion 4 failed'; END IF;
END $audit$;
COMMIT;
