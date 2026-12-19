//! Exact, tenant-scoped read model. Period flows and current obligations are intentionally separate.
use crate::{
    auth::Principal,
    db::{self, StoreError},
};
use kepler_payments_domain::Role;
use kepler_payments_protocol::checkout::{FinancialReport, ReportPeriod};
use sqlx::{types::Json, PgPool};

pub async fn report(
    pool: &PgPool,
    p: Principal,
    period: ReportPeriod,
) -> Result<FinancialReport, StoreError> {
    if p.role != Role::FinancialAnalyst {
        return Err(StoreError::Forbidden);
    }
    if !period.valid() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    // Single statement/snapshot; NUMERIC aggregate -> decimal string, never binary float.
    let Json(value) = sqlx::query_scalar::<_, Json<FinancialReport>>(r#"
WITH bounds AS (
 SELECT ($2::date::timestamp AT TIME ZONE 'UTC') AS start_at,
 least(($3::date::timestamp AT TIME ZONE 'UTC'),statement_timestamp()) AS end_at
), entries AS (
 SELECT currency,'drafted' kind,sum(amount_minor::numeric) amount FROM kepler_payments.payment_intents,bounds WHERE tenant_id=$1 AND created_at>=start_at AND created_at<end_at GROUP BY currency
 UNION ALL SELECT currency,'captured',sum((snapshot#>>'{last_operation,money,amount_minor}')::numeric) FROM kepler_payments.payment_lifecycle_events,bounds
 WHERE tenant_id=$1 AND created_at>=start_at AND created_at<end_at AND event_type='provider_evidence' AND snapshot#>>'{last_operation,kind}'='capture' AND snapshot#>>'{last_operation,phase}'='succeeded' GROUP BY currency
 UNION ALL SELECT c.currency,CASE WHEN e.status='succeeded' THEN 'refunded' WHEN e.status IN('won','recovered') THEN 'dispute_recovered' ELSE 'dispute_debited' END,sum(c.amount_minor::numeric)
 FROM kepler_payments.refund_events e JOIN kepler_payments.refund_cases c ON (c.tenant_id,c.id)=(e.tenant_id,e.case_id) CROSS JOIN bounds
 WHERE e.tenant_id=$1 AND e.created_at>=start_at AND e.created_at<end_at AND e.journal_id IS NOT NULL GROUP BY c.currency,2
 UNION ALL SELECT b.currency,'partner_paid',sum(b.total_minor::numeric) FROM kepler_payments.settlement_batch_events e JOIN kepler_payments.settlement_batches b ON (b.tenant_id,b.id)=(e.tenant_id,e.batch_id) CROSS JOIN bounds
 WHERE e.tenant_id=$1 AND e.created_at>=start_at AND e.created_at<end_at AND e.status='settled' GROUP BY b.currency
 UNION ALL SELECT f.currency,c.kind,sum(l.amount_minor::numeric) FROM kepler_payments.settlement_funding f JOIN kepler_payments.settlement_funding_lines l ON (l.tenant_id,l.funding_id,l.plan_id)=(f.tenant_id,f.id,f.plan_id)
 JOIN kepler_payments.settlement_components c ON (c.tenant_id,c.plan_id,c.id)=(l.tenant_id,l.plan_id,l.component_id) CROSS JOIN bounds
 WHERE f.tenant_id=$1 AND f.created_at>=start_at AND f.created_at<end_at AND c.kind IN('processor_fee','platform_margin') GROUP BY f.currency,c.kind
), positions AS (
 SELECT p.currency,sum(p.accrued-p.paid-r.liability_returned) liability,sum(p.reserved) reserved,sum(r.liability_held) held,sum(r.liability_available) unreserved
 FROM kepler_payments.settlement_positions p JOIN kepler_payments.refund_capacity r ON (r.tenant_id,r.plan_id,r.component_id)=(p.tenant_id,p.plan_id,p.component_id)
 WHERE p.tenant_id=$1 AND p.partner_id IS NOT NULL GROUP BY p.currency
), currencies AS (SELECT currency FROM entries UNION SELECT currency FROM positions), totals AS (
 SELECT c.currency,jsonb_build_object('currency',c.currency,
 'drafted_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='drafted'),0)::text,
 'captured_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='captured'),0)::text,
 'refunded_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='refunded'),0)::text,
 'dispute_debited_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='dispute_debited'),0)::text,
 'dispute_recovered_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='dispute_recovered'),0)::text,
 'partner_paid_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='partner_paid'),0)::text,
 'gross_processor_fee_allocated_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='processor_fee'),0)::text,
 'gross_platform_margin_allocated_minor',coalesce(sum(e.amount) FILTER(WHERE e.kind='platform_margin'),0)::text,
 'current_partner_liability_minor',coalesce(p.liability,0)::text,
 'current_partner_reserved_minor',coalesce(p.reserved,0)::text,
 'current_partner_refund_held_minor',coalesce(p.held,0)::text,
 'current_partner_unreserved_minor',coalesce(p.unreserved,0)::text) AS payload
 FROM currencies c LEFT JOIN entries e ON e.currency=c.currency LEFT JOIN positions p ON p.currency=c.currency
 GROUP BY c.currency,p.liability,p.reserved,p.held,p.unreserved
) SELECT jsonb_build_object('tenant_id',$1::uuid,'period',jsonb_build_object('from',$2::date,'until',$3::date),'as_of',statement_timestamp(),'totals',coalesce((SELECT jsonb_agg(payload ORDER BY currency) FROM totals),'[]'::jsonb))
"#).bind(p.tenant_id).bind(period.from).bind(period.until).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(value)
}
