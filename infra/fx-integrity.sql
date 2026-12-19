-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
WITH ordered AS (
 SELECT r.*,lag(observed_at) OVER(PARTITION BY tenant_id,source_currency,target_currency ORDER BY revision) prior_time,
 row_number() OVER(PARTITION BY tenant_id,source_currency,target_currency ORDER BY revision) expected_revision
 FROM kepler_payments.fx_rates r
)
SELECT tenant_id,id FROM ordered WHERE revision<>expected_revision OR observed_at<=prior_time
 OR gcd(numerator,denominator)<>1 OR observed_at>published_at OR expires_at<=published_at
 OR expires_at<>observed_at+make_interval(secs=>ttl_seconds)
 ) THEN RAISE EXCEPTION 'fx integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH arithmetic AS (
 SELECT q.*,r.published_at,r.expires_at AS rate_expiry,
 q.source_minor::numeric*r.numerator*CASE q.target_currency WHEN 'JPY' THEN 1 WHEN 'KWD' THEN 1000 ELSE 100 END AS n,
 r.denominator::numeric*CASE q.source_currency WHEN 'JPY' THEN 1 WHEN 'KWD' THEN 1000 ELSE 100 END AS d
 FROM kepler_payments.fx_quotes q JOIN kepler_payments.fx_rates r ON r.tenant_id=q.tenant_id AND r.id=q.rate_id
), rounded AS (
 SELECT *,div(n,d)+CASE WHEN (rounding='up' AND mod(n,d)>0)
 OR (rounding='half_even' AND (2*mod(n,d)>d OR (2*mod(n,d)=d AND mod(div(n,d),2)=1))) THEN 1 ELSE 0 END expected
 FROM arithmetic
)
SELECT tenant_id,id FROM rounded WHERE target_minor<>expected OR residual_numerator<>n-target_minor*d OR residual_denominator<>d
 OR created_at<published_at OR expires_at<>least(rate_expiry,created_at+make_interval(secs=>ttl_seconds))
 ) THEN RAISE EXCEPTION 'fx integrity assertion 2 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT c.tenant_id,c.id FROM kepler_payments.fx_conversions c JOIN kepler_payments.fx_quotes q ON q.tenant_id=c.tenant_id AND q.id=c.quote_id
 WHERE c.occurred_at<q.created_at OR c.occurred_at>=q.expires_at OR c.occurred_at>c.created_at
 OR (c.source_currency,c.target_currency,c.source_minor,c.target_minor) IS DISTINCT FROM
 (q.source_currency,q.target_currency,q.source_minor,q.target_minor)
 ) THEN RAISE EXCEPTION 'fx integrity assertion 3 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
WITH legs AS (
 SELECT c.tenant_id,c.id AS ref,c.source_journal_id jid,'source'::text suffix,c.source_currency currency,c.source_clearing_id debit,c.source_account_id credit,c.source_minor amount,NULL::uuid original,c.source_journal_id peer1,c.target_journal_id peer2 FROM kepler_payments.fx_conversions c
 UNION ALL SELECT c.tenant_id,c.id,c.target_journal_id,'target',c.target_currency,c.target_account_id,c.target_clearing_id,c.target_minor,NULL,c.source_journal_id,c.target_journal_id FROM kepler_payments.fx_conversions c
 UNION ALL SELECT v.tenant_id,v.id,v.source_journal_id,'source',c.source_currency,c.source_account_id,c.source_clearing_id,c.source_minor,c.source_journal_id,v.source_journal_id,v.target_journal_id FROM kepler_payments.fx_reversals v JOIN kepler_payments.fx_conversions c ON c.tenant_id=v.tenant_id AND c.id=v.conversion_id
 UNION ALL SELECT v.tenant_id,v.id,v.target_journal_id,'target',c.target_currency,c.target_clearing_id,c.target_account_id,c.target_minor,c.target_journal_id,v.source_journal_id,v.target_journal_id FROM kepler_payments.fx_reversals v JOIN kepler_payments.fx_conversions c ON c.tenant_id=v.tenant_id AND c.id=v.conversion_id
)
SELECT l.tenant_id,l.ref,l.jid FROM legs l
 LEFT JOIN kepler_payments.ledger_journals j ON j.tenant_id=l.tenant_id AND j.id=l.jid
 LEFT JOIN kepler_payments.ledger_journals a ON a.tenant_id=l.tenant_id AND a.id=l.peer1
 LEFT JOIN kepler_payments.ledger_journals b ON b.tenant_id=l.tenant_id AND b.id=l.peer2
 WHERE j.id IS NULL OR j.currency<>l.currency OR j.source_system<>'kepler.fx.v1' OR j.source_event_id<>l.ref::text||':'||l.suffix
 OR j.reference_id IS DISTINCT FROM l.ref OR j.reversal_of IS DISTINCT FROM l.original
 OR a.created_xid IS DISTINCT FROM b.created_xid
 OR (SELECT count(*) FROM kepler_payments.ledger_lines x WHERE x.tenant_id=l.tenant_id AND x.journal_id=l.jid)<>2
 OR (SELECT count(*) FROM kepler_payments.ledger_lines x WHERE x.tenant_id=l.tenant_id AND x.journal_id=l.jid AND x.amount_minor=l.amount
  AND ((x.account_id=l.debit AND x.side='debit') OR (x.account_id=l.credit AND x.side='credit')))<>2
 ) THEN RAISE EXCEPTION 'fx integrity assertion 4 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT j.tenant_id,j.id FROM kepler_payments.ledger_journals j
 WHERE j.source_system='kepler.fx.v1' AND NOT EXISTS(SELECT 1 FROM kepler_payments.fx_conversions c WHERE c.tenant_id=j.tenant_id AND j.id IN(c.source_journal_id,c.target_journal_id))
 AND NOT EXISTS(SELECT 1 FROM kepler_payments.fx_reversals v WHERE v.tenant_id=j.tenant_id AND j.id IN(v.source_journal_id,v.target_journal_id))
 ) THEN RAISE EXCEPTION 'fx integrity assertion 5 failed'; END IF;
END $audit$;
SELECT (SELECT count(*) FROM kepler_payments.fx_rates) AS rates,(SELECT count(*) FROM kepler_payments.fx_quotes) AS quotes,
 (SELECT count(*) FROM kepler_payments.fx_conversions) AS conversions,(SELECT count(*) FROM kepler_payments.fx_reversals) AS paired_corrections;
COMMIT;
