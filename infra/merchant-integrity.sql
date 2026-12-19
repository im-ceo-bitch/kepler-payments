-- Independent read-only merchant/partner financial and history checks.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL search_path=kepler_payments,pg_catalog;
DO $$
BEGIN
 IF EXISTS(SELECT 1 FROM organization_records GROUP BY tenant_id,organization_id HAVING min(revision)<>1 OR max(revision)<>count(*))
 OR EXISTS(SELECT 1 FROM organization_records WHERE revision=1 AND (action<>'register' OR status<>'pending'))
 OR EXISTS(SELECT 1 FROM organization_records o JOIN organization_records f ON f.tenant_id=o.tenant_id AND f.organization_id=o.organization_id AND f.revision=1
  WHERE o.kind<>f.kind OR o.document->'profile' IS DISTINCT FROM f.document->'profile')
 OR EXISTS(SELECT 1 FROM service_credentials c WHERE c.role='partner_reader' AND NOT EXISTS(
  SELECT 1 FROM organization_records o WHERE o.tenant_id=c.tenant_id AND o.organization_id=c.partner_id AND o.kind='partner' AND o.status='active' AND o.created_at<=c.created_at))
 OR EXISTS(SELECT 1 FROM settlement_plans p JOIN organization_records o ON o.tenant_id=p.tenant_id AND o.organization_id=p.tenant_id AND o.revision=1
  WHERE NOT EXISTS(SELECT 1 FROM merchant_plan_terms m WHERE m.tenant_id=p.tenant_id AND m.plan_id=p.id))
 OR EXISTS(SELECT 1 FROM merchant_plan_terms m JOIN organization_records o ON (o.tenant_id,o.id)=(m.tenant_id,m.policy_record_id)
 JOIN settlement_plans p ON (p.tenant_id,p.id)=(m.tenant_id,m.plan_id)
 WHERE o.organization_id<>o.tenant_id OR o.kind<>'merchant' OR o.status<>'active'
 OR coalesce((SELECT sum(s.budget) FROM settlement_positions s JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(s.tenant_id,s.plan_id,s.component_id) WHERE s.tenant_id=p.tenant_id AND s.plan_id=p.id AND c.kind='platform_margin'),0)>floor(p.total_minor::numeric*(o.document#>>'{policy,platform_margin_cap_bps}')::numeric/10000)
 OR EXISTS(SELECT 1 FROM settlement_components c WHERE c.tenant_id=p.tenant_id AND c.plan_id=p.id AND c.partner_id IS NOT NULL
  AND (c.due_at<p.created_at+make_interval(days=>(o.document#>>'{policy,settlement_delay_days}')::integer) OR NOT EXISTS(SELECT 1 FROM organization_records x WHERE x.tenant_id=c.tenant_id AND x.organization_id=c.partner_id AND x.kind='partner' AND x.status='active'))))
 OR EXISTS(SELECT 1 FROM partner_notifications GROUP BY tenant_id,partner_id HAVING min(sequence)<>1 OR max(sequence)<>count(*))
 THEN RAISE EXCEPTION 'merchant/partner history, credential, plan or sequence invariant failure';END IF;

 -- Replay historical admission totals under the policy effective when each draft or unique auth claim was written.
 IF EXISTS(
  WITH flows AS (
   SELECT tenant_id,id,currency,created_at,amount_minor::numeric amount,'draft' kind FROM payment_intents
   UNION ALL SELECT tenant_id,id,currency,created_at,intent_amount::numeric,'authorization' FROM payment_lifecycle_events
    WHERE event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize'
  ), totals AS (
   SELECT f.*,sum(amount) OVER(PARTITION BY f.tenant_id,f.currency,f.kind,(f.created_at AT TIME ZONE 'UTC')::date ORDER BY f.created_at,f.id) used
   FROM flows f JOIN organization_records r USING(tenant_id) WHERE r.organization_id=r.tenant_id AND r.revision=1
  )
  SELECT 1 FROM totals f
   LEFT JOIN LATERAL(SELECT status,document FROM organization_records WHERE tenant_id=f.tenant_id AND organization_id=f.tenant_id AND created_at<=f.created_at ORDER BY revision DESC LIMIT 1)o ON true
   LEFT JOIN LATERAL(SELECT value FROM jsonb_array_elements(o.document#>'{policy,limits}') WHERE value->>'currency'=f.currency)l ON true
  WHERE NOT coalesce(o.status='active' AND (o.document#>>'{review,valid_until}')::timestamptz>f.created_at
    AND f.amount<=(l.value->>'transaction_max_minor')::numeric AND f.used<=(l.value->>'daily_max_minor')::numeric,false)
 ) THEN RAISE EXCEPTION 'managed historical admission exceeded applicable policy';END IF;

 -- Reconstruct recipient set; every event is an invalidation only and never exposes another partner.
 IF EXISTS(
  WITH relevant AS (
   SELECT e.tenant_id,e.id source_id,'settlement_changed' kind,c.partner_id
   FROM outbox_events e JOIN settlement_components c ON c.tenant_id=e.tenant_id AND c.plan_id=(e.payload->>'plan_id')::uuid
   WHERE e.event_type='settlement.changed.v1' AND e.payload->>'kind'='plan_created'
   UNION
   SELECT e.tenant_id,e.id,'settlement_changed',c.partner_id FROM outbox_events e JOIN settlement_funding_lines l ON l.tenant_id=e.tenant_id AND l.funding_id=e.settlement_record_id
   JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(l.tenant_id,l.plan_id,l.component_id)
   UNION
   SELECT e.tenant_id,e.id,'settlement_changed',c.partner_id FROM outbox_events e JOIN settlement_adjustments a ON a.tenant_id=e.tenant_id AND a.id=e.settlement_record_id
   JOIN settlement_components c ON (c.tenant_id,c.plan_id)=(a.tenant_id,a.plan_id) AND c.id IN(a.from_component_id,a.to_component_id)
   UNION
   SELECT e.tenant_id,e.id,'settlement_changed',c.partner_id FROM outbox_events e JOIN settlement_releases r ON r.tenant_id=e.tenant_id AND r.id=e.settlement_record_id
   JOIN settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(r.tenant_id,r.plan_id,r.component_id)
   UNION
   SELECT e.tenant_id,e.id,'settlement_changed',b.partner_id FROM outbox_events e JOIN settlement_batches b ON b.tenant_id=e.tenant_id AND b.id=(e.payload->>'batch_id')::uuid WHERE e.event_type='settlement.changed.v1'
   UNION
   SELECT e.tenant_id,e.id,'return_changed',c.partner_id FROM outbox_events e JOIN refund_cases r ON r.tenant_id=e.tenant_id AND r.id=e.refund_case_id
   CROSS JOIN LATERAL jsonb_array_elements(r.document->'allocations') a
   JOIN settlement_components c ON c.tenant_id=r.tenant_id AND c.plan_id=r.plan_id AND c.id=(a.value->>'component_id')::uuid
  ), expected AS (
   SELECT DISTINCT r.tenant_id,r.partner_id,r.source_id,r.kind FROM relevant r JOIN organization_records p ON p.tenant_id=r.tenant_id AND p.organization_id=r.partner_id AND p.kind='partner' AND p.revision=1
  ), actual AS (SELECT tenant_id,partner_id,source_id,kind FROM partner_notifications)
  (SELECT * FROM expected EXCEPT SELECT * FROM actual)
  UNION ALL (SELECT * FROM actual EXCEPT SELECT * FROM expected)
 ) THEN RAISE EXCEPTION 'partner notification recipient or delivery invariant failure';END IF;
END $$;
SELECT kind,status,count(*) FROM organization_current GROUP BY kind,status ORDER BY kind,status;
SELECT kind,count(*) FROM partner_notifications GROUP BY kind ORDER BY kind;
COMMIT;
