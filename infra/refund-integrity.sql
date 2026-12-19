-- Read-only integrity audit. Run as migration/audit owner.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path=kepler_payments,pg_catalog;
DO $$
BEGIN
 IF EXISTS(SELECT 1 FROM refund_capacity WHERE available<0 OR liability_available<0 OR held<0 OR returned<0 OR captured<>held+returned+available)
 OR EXISTS(SELECT 1 FROM refund_allocations WHERE amount_minor<=0 OR liability_minor<0 OR loss_minor<0 OR amount_minor<>liability_minor+loss_minor)
 OR EXISTS(SELECT 1 FROM refund_cases c WHERE c.amount_minor<>(SELECT sum(a.amount_minor) FROM refund_allocations a WHERE a.tenant_id=c.tenant_id AND a.case_id=c.id))
 OR EXISTS(SELECT 1 FROM refund_events GROUP BY tenant_id,case_id HAVING count(*)<>max(revision) OR min(revision)<>1)
 OR EXISTS(SELECT 1 FROM refund_cases c WHERE NOT EXISTS(SELECT 1 FROM outbox_events o WHERE o.tenant_id=c.tenant_id AND o.refund_case_id=c.id AND o.refund_event_id IS NULL AND o.resource_id=c.intent_id AND o.event_type=c.kind||'.changed.v1' AND o.payload->>'revision'='0'))
 OR EXISTS(SELECT 1 FROM refund_events e JOIN refund_cases c ON c.tenant_id=e.tenant_id AND c.id=e.case_id WHERE NOT EXISTS(SELECT 1 FROM outbox_events o WHERE o.tenant_id=e.tenant_id AND o.refund_event_id=e.id AND o.refund_case_id=c.id AND o.resource_id=c.intent_id AND o.event_type=c.kind||'.changed.v1' AND o.payload->>'status'=e.status AND (o.payload->>'revision')::bigint=e.revision))
 OR EXISTS(SELECT 1 FROM ledger_journals j WHERE j.source_system='kepler.returns.v1' AND NOT EXISTS(SELECT 1 FROM refund_events e WHERE e.tenant_id=j.tenant_id AND e.journal_id=j.id))
 OR EXISTS(SELECT 1 FROM refund_events e JOIN refund_cases c ON c.tenant_id=e.tenant_id AND c.id=e.case_id LEFT JOIN ledger_journals j ON j.tenant_id=e.tenant_id AND j.id=e.journal_id WHERE e.journal_id IS NOT NULL AND (j.id IS NULL OR j.currency<>c.currency OR j.source_system<>'kepler.returns.v1' OR j.source_event_id<>e.id::text OR j.reference_id<>e.id OR j.reversal_of IS NOT NULL))
 OR EXISTS(SELECT 1 FROM (
   SELECT e.*,lag(e.status) OVER(PARTITION BY e.tenant_id,e.case_id ORDER BY e.revision) old_status FROM refund_events e
 ) s WHERE (s.journal_id IS NOT NULL) <> ((s.status IN('succeeded','debited','lost') AND coalesce(s.old_status,'opened') NOT IN('debited','lost')) OR (s.status IN('won','recovered') AND coalesce(s.old_status,'opened') IN('debited','lost'))))
 OR EXISTS(SELECT 1 FROM travel_positions WHERE refunded>allocated OR refunded<0)
 THEN RAISE EXCEPTION 'return capacity, history, journal, booking or outbox invariant violation'; END IF;

 IF EXISTS(
 WITH movement AS (
  SELECT e.tenant_id,e.journal_id,c.id case_id,c.plan_id,c.amount_minor::numeric amount,c.document,
         e.status IN('won','recovered') restore
  FROM refund_events e JOIN refund_cases c ON c.tenant_id=e.tenant_id AND c.id=e.case_id WHERE e.journal_id IS NOT NULL
 ), expected AS (
  SELECT m.tenant_id,m.journal_id,p.collection_account_id account_id,CASE WHEN restore THEN 'debit' ELSE 'credit' END side,m.amount
  FROM movement m JOIN settlement_plans p ON p.tenant_id=m.tenant_id AND p.id=m.plan_id
  UNION ALL
  SELECT m.tenant_id,m.journal_id,x.payable_account_id,CASE WHEN restore THEN 'credit' ELSE 'debit' END,a.liability_minor::numeric
  FROM movement m JOIN refund_allocations a ON a.tenant_id=m.tenant_id AND a.case_id=m.case_id
  JOIN settlement_components x ON x.tenant_id=m.tenant_id AND x.plan_id=m.plan_id AND x.id=a.component_id WHERE a.liability_minor>0
  UNION ALL
  SELECT m.tenant_id,m.journal_id,(m.document#>>'{request,loss_account_id}')::uuid,CASE WHEN restore THEN 'credit' ELSE 'debit' END,sum(a.loss_minor)::numeric
  FROM movement m JOIN refund_allocations a ON a.tenant_id=m.tenant_id AND a.case_id=m.case_id
  WHERE a.loss_minor>0 GROUP BY m.tenant_id,m.journal_id,m.document,m.restore
 ), actual AS (
  SELECT l.tenant_id,l.journal_id,l.account_id,l.side,l.amount_minor::numeric amount
  FROM ledger_lines l JOIN movement m ON m.tenant_id=l.tenant_id AND m.journal_id=l.journal_id
 )
 (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual)
 UNION ALL
 (SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
 ) THEN RAISE EXCEPTION 'return journal lines do not match immutable allocation'; END IF;
END $$;
SELECT kind,state,count(*) FROM refund_case_state GROUP BY kind,state ORDER BY kind,state;
COMMIT;
