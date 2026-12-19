-- Independent integrity audit: invariant violations raise SQL errors; later counts are informational.
\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $audit$
BEGIN
 IF EXISTS (
SELECT j.tenant_id,j.id,j.currency,count(l.account_id) AS lines,
       coalesce(sum(CASE WHEN l.side='debit' THEN l.amount_minor::numeric ELSE -l.amount_minor::numeric END),0) AS imbalance_minor
FROM kepler_payments.ledger_journals j
LEFT JOIN kepler_payments.ledger_lines l ON (j.tenant_id,j.id)=(l.tenant_id,l.journal_id)
GROUP BY j.tenant_id,j.id,j.currency
HAVING count(l.account_id) NOT BETWEEN 2 AND 64 OR coalesce(sum(CASE WHEN l.side='debit' THEN l.amount_minor::numeric ELSE -l.amount_minor::numeric END),0)<>0
 ) THEN RAISE EXCEPTION 'ledger integrity assertion 1 failed'; END IF;
END $audit$;
DO $audit$
BEGIN
 IF EXISTS (
SELECT j.tenant_id,j.id,j.reversal_of
FROM kepler_payments.ledger_journals j
JOIN kepler_payments.ledger_journals o ON (o.tenant_id,o.id)=(j.tenant_id,j.reversal_of)
WHERE o.reversal_of IS NOT NULL OR EXISTS (
  SELECT 1 FROM
  (SELECT account_id,side,amount_minor FROM kepler_payments.ledger_lines WHERE tenant_id=j.tenant_id AND journal_id=j.id) a
  FULL JOIN
  (SELECT account_id,side,amount_minor FROM kepler_payments.ledger_lines WHERE tenant_id=j.tenant_id AND journal_id=o.id) b USING(account_id)
  WHERE a.account_id IS NULL OR b.account_id IS NULL OR a.side=b.side OR a.amount_minor<>b.amount_minor
)
 ) THEN RAISE EXCEPTION 'ledger integrity assertion 2 failed'; END IF;
END $audit$;
SELECT tenant_id,currency,sum(CASE WHEN side='debit' THEN amount_minor::numeric ELSE 0 END) AS debit_minor,
       sum(CASE WHEN side='credit' THEN amount_minor::numeric ELSE 0 END) AS credit_minor
FROM kepler_payments.ledger_lines GROUP BY tenant_id,currency ORDER BY tenant_id,currency;
COMMIT;
