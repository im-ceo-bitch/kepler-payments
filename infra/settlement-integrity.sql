-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path=kepler_payments,pg_catalog;
DO $audit$
BEGIN
 IF EXISTS (
SELECT p.tenant_id,p.id FROM settlement_plans p
 JOIN LATERAL(SELECT count(*) n,sum(budget) budget,sum(accrued) accrued FROM settlement_positions WHERE tenant_id=p.tenant_id AND plan_id=p.id)x ON true
 WHERE x.n NOT BETWEEN 2 AND 32 OR x.budget<>p.total_minor
 OR x.accrued<>coalesce((SELECT sum(amount_minor) FROM settlement_funding WHERE tenant_id=p.tenant_id AND plan_id=p.id),0)
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT tenant_id,plan_id,component_id FROM settlement_positions
 WHERE budget<0 OR accrued<0 OR accrued>budget OR reserved<0 OR paid<0 OR reserved+paid>accrued
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT f.tenant_id,f.id FROM settlement_funding f JOIN settlement_plans p ON p.tenant_id=f.tenant_id AND p.id=f.plan_id
 JOIN payment_lifecycle_events e ON e.tenant_id=f.tenant_id AND e.id=f.capture_event_id
 WHERE e.intent_id<>p.intent_id OR e.event_type<>'provider_evidence'
 OR e.snapshot#>>'{last_operation,kind}'<>'capture' OR e.snapshot#>>'{last_operation,phase}'<>'succeeded'
 OR f.amount_minor<>(e.snapshot#>>'{last_operation,money,amount_minor}')::bigint OR f.currency<>e.currency
 OR NOT EXISTS(SELECT 1 FROM provider_intent_bindings b JOIN reconciliation_jobs j ON j.tenant_id=b.tenant_id AND j.intent_id=b.intent_id AND j.route_id=b.route_id WHERE b.tenant_id=e.tenant_id AND b.intent_id=e.intent_id AND b.route_id::text=e.provider_route AND j.operation_id=e.operation_id)
 OR EXISTS(SELECT 1 FROM payment_lifecycle_events a WHERE a.tenant_id=e.tenant_id AND a.intent_id=e.intent_id AND a.sequence<e.sequence AND a.event_type='provider_evidence'
 AND a.snapshot#>>'{last_operation,kind}'='capture' AND a.snapshot#>>'{last_operation,phase}'='succeeded'
 AND NOT EXISTS(SELECT 1 FROM settlement_funding z WHERE z.tenant_id=a.tenant_id AND z.capture_event_id=a.id))
 OR f.amount_minor IS DISTINCT FROM (SELECT sum(amount_minor) FROM settlement_funding_lines WHERE tenant_id=f.tenant_id AND funding_id=f.id)
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 3 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT b.tenant_id,b.id FROM settlement_batches b
 WHERE b.total_minor IS DISTINCT FROM(SELECT sum(amount_minor) FROM settlement_batch_lines WHERE tenant_id=b.tenant_id AND batch_id=b.id)
 OR EXISTS(SELECT 1 FROM settlement_batch_lines l JOIN settlement_components c ON c.tenant_id=l.tenant_id AND c.plan_id=l.plan_id AND c.id=l.component_id
 WHERE l.tenant_id=b.tenant_id AND l.batch_id=b.id AND (l.partner_id<>b.partner_id OR l.currency<>b.currency OR c.partner_id<>b.partner_id OR c.due_at>b.created_at))
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 4 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH ordered AS(SELECT e.*,lag(status,1,'prepared') OVER w prior,row_number() OVER w expected_rev
 FROM settlement_batch_events e WINDOW w AS(PARTITION BY tenant_id,batch_id ORDER BY revision))
SELECT tenant_id,id FROM ordered WHERE revision<>expected_rev OR NOT(
 (prior='prepared' AND status IN('approved','canceled')) OR
 (prior='approved' AND status IN('unknown','settled','canceled')) OR
 (prior='unknown' AND status IN('settled','canceled')))
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 5 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH headers AS(
 SELECT f.tenant_id,f.id ref,f.journal_id,f.currency,f.actor_id,f.correlation_id,f.request_id FROM settlement_funding f
 UNION ALL SELECT a.tenant_id,a.id,a.journal_id,p.currency,a.actor_id,a.correlation_id,a.request_id FROM settlement_adjustments a JOIN settlement_plans p ON p.tenant_id=a.tenant_id AND p.id=a.plan_id WHERE a.journal_id IS NOT NULL
 UNION ALL SELECT e.tenant_id,e.id,e.journal_id,b.currency,e.actor_id,e.correlation_id,e.request_id FROM settlement_batch_events e JOIN settlement_batches b ON b.tenant_id=e.tenant_id AND b.id=e.batch_id WHERE e.journal_id IS NOT NULL
)
SELECT h.tenant_id,h.ref FROM headers h LEFT JOIN ledger_journals j ON j.tenant_id=h.tenant_id AND j.id=h.journal_id
 WHERE j.id IS NULL OR j.source_system<>'kepler.settlement.v1' OR j.source_event_id<>h.ref::text OR j.reference_id IS DISTINCT FROM h.ref
 OR j.currency<>h.currency OR j.reversal_of IS NOT NULL OR (j.actor_id,j.correlation_id,j.request_id) IS DISTINCT FROM(h.actor_id,h.correlation_id,h.request_id)
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 6 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH expected AS(
 SELECT f.tenant_id,f.journal_id,p.collection_account_id account_id,'debit'::text side,f.amount_minor::numeric amount FROM settlement_funding f JOIN settlement_plans p ON p.tenant_id=f.tenant_id AND p.id=f.plan_id
 UNION ALL SELECT f.tenant_id,f.journal_id,c.payable_account_id,'credit',l.amount_minor FROM settlement_funding f JOIN settlement_funding_lines l ON l.tenant_id=f.tenant_id AND l.funding_id=f.id JOIN settlement_components c ON c.tenant_id=l.tenant_id AND c.plan_id=l.plan_id AND c.id=l.component_id
 UNION ALL SELECT a.tenant_id,a.journal_id,c.payable_account_id,CASE WHEN c.id=a.from_component_id THEN 'debit' ELSE 'credit' END,a.moved_accrued FROM settlement_adjustments a JOIN settlement_components c ON c.tenant_id=a.tenant_id AND c.plan_id=a.plan_id AND c.id IN(a.from_component_id,a.to_component_id) WHERE a.journal_id IS NOT NULL
 UNION ALL SELECT e.tenant_id,e.journal_id,b.disbursement_account_id,'credit',b.total_minor FROM settlement_batch_events e JOIN settlement_batches b ON b.tenant_id=e.tenant_id AND b.id=e.batch_id WHERE e.journal_id IS NOT NULL
 UNION ALL SELECT e.tenant_id,e.journal_id,c.payable_account_id,'debit',sum(l.amount_minor) FROM settlement_batch_events e JOIN settlement_batch_lines l ON l.tenant_id=e.tenant_id AND l.batch_id=e.batch_id JOIN settlement_components c ON c.tenant_id=l.tenant_id AND c.plan_id=l.plan_id AND c.id=l.component_id WHERE e.journal_id IS NOT NULL GROUP BY e.tenant_id,e.journal_id,c.payable_account_id
), actual AS(
 SELECT l.tenant_id,l.journal_id,l.account_id,l.side,l.amount_minor::numeric amount FROM ledger_lines l JOIN ledger_journals j ON j.tenant_id=l.tenant_id AND j.id=l.journal_id WHERE j.source_system='kepler.settlement.v1'
)
(SELECT * FROM expected EXCEPT ALL SELECT * FROM actual) UNION ALL(SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 7 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH expected AS(
 SELECT tenant_id,intent_id,id record_id FROM settlement_plans
 UNION ALL SELECT f.tenant_id,p.intent_id,f.id FROM settlement_funding f JOIN settlement_plans p ON p.tenant_id=f.tenant_id AND p.id=f.plan_id
 UNION ALL SELECT a.tenant_id,p.intent_id,a.id FROM settlement_adjustments a JOIN settlement_plans p ON p.tenant_id=a.tenant_id AND p.id=a.plan_id
 UNION ALL SELECT r.tenant_id,p.intent_id,r.id FROM settlement_releases r JOIN settlement_plans p ON p.tenant_id=r.tenant_id AND p.id=r.plan_id
 UNION SELECT l.tenant_id,p.intent_id,l.batch_id FROM settlement_batch_lines l JOIN settlement_plans p ON p.tenant_id=l.tenant_id AND p.id=l.plan_id
 UNION SELECT e.tenant_id,p.intent_id,e.id FROM settlement_batch_events e JOIN settlement_batch_lines l ON l.tenant_id=e.tenant_id AND l.batch_id=e.batch_id JOIN settlement_plans p ON p.tenant_id=l.tenant_id AND p.id=l.plan_id
), actual AS(SELECT tenant_id,resource_id intent_id,settlement_record_id record_id FROM outbox_events WHERE event_type='settlement.changed.v1')
(SELECT * FROM expected EXCEPT ALL SELECT * FROM actual) UNION ALL(SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
 ) THEN RAISE EXCEPTION 'settlement integrity assertion 8 failed'; END IF;
END $audit$;
COMMIT;
