-- Run as the read-only audit / migration owner, never the public API role.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path=kepler_payments,pg_catalog;
DO $$
BEGIN
 IF EXISTS(SELECT 1 FROM travel_positions WHERE original<0 OR reduced<0 OR reduced>original OR allocated<0 OR due<0 OR credit<0 OR original-reduced-allocated+refunded<>due-credit OR refunded<0 OR refunded>allocated)
 OR EXISTS(SELECT 1 FROM travel_attempt_state WHERE captured<funded OR funded<0)
 OR EXISTS(SELECT 1 FROM travel_attempt_state WHERE NOT travel_terminal(status) GROUP BY tenant_id,booking_id,installment_id HAVING count(*)>1)
 OR EXISTS(SELECT 1 FROM travel_records r LEFT JOIN payment_intents i ON i.tenant_id=r.tenant_id AND i.id=r.intent_id WHERE r.kind='attempt' AND (i.id IS NULL OR i.booking_id<>r.booking_id OR i.currency<>r.document#>>'{money,currency}' OR i.amount_minor<>(r.document#>>'{money,amount_minor}')::bigint))
 OR EXISTS(SELECT 1 FROM payment_intents i JOIN travel_records c ON c.tenant_id=i.tenant_id AND c.id=i.booking_id AND c.kind='contract' WHERE NOT EXISTS(SELECT 1 FROM travel_records a WHERE a.tenant_id=i.tenant_id AND a.booking_id=i.booking_id AND a.intent_id=i.id AND a.kind='attempt'))
 OR EXISTS(SELECT 1 FROM travel_records r WHERE NOT EXISTS(SELECT 1 FROM outbox_events e WHERE e.tenant_id=r.tenant_id AND e.travel_record_id=r.id AND e.resource_id=r.booking_id AND e.event_type='travel.changed.v1'))
 THEN RAISE EXCEPTION 'travel accounting integrity violation'; END IF;
END $$;
SELECT kind,count(*) FROM travel_records GROUP BY kind ORDER BY kind;
COMMIT;
