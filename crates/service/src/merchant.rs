//! Managed merchant and scoped partner APIs, with append-only decisions and reporting.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::Trace,
};
use chrono::{DateTime, NaiveDate, Utc};
use kepler_payments_domain::{ledger::AuditStamp, merchant::*, valid_idempotency_key, Role};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;

type Tx<'a> = Transaction<'a, Postgres>;
fn error(e: sqlx::Error) -> StoreError {
    match e.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("23514") => StoreError::StateConflict,
        Some("23505") => StoreError::Conflict,
        Some("23503" | "23502") => StoreError::Invalid,
        _ => StoreError::Database,
    }
}
fn hash<T: Serialize>(v: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(v).map_err(|_| StoreError::Invalid)?).into())
}
fn validate_trace(key: &str, t: Trace) -> Result<(), StoreError> {
    if !valid_idempotency_key(key) || t.correlation_id.is_nil() || t.request_id.is_nil() {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
fn reader(p: Principal) -> Result<(), StoreError> {
    if can_read(p.role) {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
async fn locked(pool: &PgPool, p: Principal) -> Result<Tx<'_>, StoreError> {
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("SELECT kepler_payments.merchant_lock($1)")
        .bind(p.tenant_id)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
async fn stamp(tx: &mut Tx<'_>, p: Principal, t: Trace) -> Result<AuditStamp, StoreError> {
    Ok(AuditStamp {
        actor_id: p.actor_id,
        correlation_id: t.correlation_id,
        request_id: t.request_id,
        created_at: sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut **tx)
            .await?,
    })
}
async fn replay(
    tx: &mut Tx<'_>,
    p: Principal,
    key: &str,
    d: &[u8; 32],
) -> Result<Option<Organization>, StoreError> {
    let row=sqlx::query_as::<_,(Vec<u8>,Json<Organization>)>("SELECT request_hash,document FROM kepler_payments.organization_records WHERE tenant_id=$1 AND idempotency_key=$2").bind(p.tenant_id).bind(key).fetch_optional(&mut **tx).await?;
    match row {
        Some((h, Json(v))) if h.as_slice() == d => Ok(Some(v)),
        Some(_) => Err(StoreError::Conflict),
        None => Ok(None),
    }
}
async fn load(
    tx: &mut Tx<'_>,
    p: Principal,
    kind: Kind,
    id: Uuid,
) -> Result<Organization, StoreError> {
    if id.is_nil() {
        return Err(StoreError::Invalid);
    }
    let Json(v)=sqlx::query_scalar::<_,Json<Organization>>("SELECT document FROM kepler_payments.organization_current WHERE tenant_id=$1 AND kind=$2 AND organization_id=$3").bind(p.tenant_id).bind(kind.code()).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    Ok(v)
}
async fn insert(
    tx: &mut Tx<'_>,
    p: Principal,
    key: &str,
    d: &[u8; 32],
    action: &str,
    o: &Organization,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO kepler_payments.organization_records(tenant_id,id,organization_id,kind,revision,status,action,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
 .bind(p.tenant_id).bind(o.record_id).bind(o.id).bind(o.kind.code()).bind(o.revision).bind(o.status.code()).bind(action).bind(Json(o)).bind(key).bind(d.as_slice()).bind(o.audit.actor_id).bind(o.audit.correlation_id).bind(o.audit.request_id).bind(o.audit.created_at).execute(&mut **tx).await.map_err(error)?;
    Ok(())
}
pub async fn register(
    pool: &PgPool,
    p: Principal,
    kind: Kind,
    key: &str,
    input: &Registration,
    t: Trace,
) -> Result<(Organization, bool), StoreError> {
    if p.role != Role::MerchantOperator {
        return Err(StoreError::Forbidden);
    }
    validate_trace(key, t)?;
    let input = input.canonical();
    if !input.validate(kind) || (input.id == p.tenant_id) != (kind == Kind::Merchant) {
        return Err(StoreError::Invalid);
    }
    let d = hash(&(kind, "register", &input))?;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, p, key, &d).await? {
        tx.commit().await?;
        return Ok((v, true));
    }
    let o = Organization {
        record_id: Uuid::new_v4(),
        id: input.id,
        kind,
        revision: 1,
        status: Status::Pending,
        profile: input.profile,
        policy: input.policy,
        review: None,
        reason_ref: None,
        audit: stamp(&mut tx, p, t).await?,
    };
    insert(&mut tx, p, key, &d, "register", &o).await?;
    tx.commit().await.map_err(error)?;
    Ok((o, false))
}
pub async fn command(
    pool: &PgPool,
    p: Principal,
    kind: Kind,
    id: Uuid,
    key: &str,
    input: &Command,
    t: Trace,
) -> Result<(Organization, bool), StoreError> {
    if p.role != Role::MerchantReviewer {
        return Err(StoreError::Forbidden);
    }
    validate_trace(key, t)?;
    if id.is_nil()
        || input.revision() < 1
        || (kind == Kind::Partner && matches!(input, Command::Configure { .. }))
    {
        return Err(StoreError::Invalid);
    }
    let input = input.canonical();
    let d = hash(&(kind, id, &input))?;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, p, key, &d).await? {
        tx.commit().await?;
        return Ok((v, true));
    }
    let prior = load(&mut tx, p, kind, id).await?;
    let o = prior
        .apply(&input, Uuid::new_v4(), stamp(&mut tx, p, t).await?)
        .ok_or(StoreError::StateConflict)?;
    insert(&mut tx, p, key, &d, input.code(), &o).await?;
    tx.commit().await.map_err(error)?;
    Ok((o, false))
}
pub async fn get(
    pool: &PgPool,
    p: Principal,
    kind: Kind,
    id: Uuid,
) -> Result<Organization, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let v = load(&mut tx, p, kind, id).await?;
    tx.commit().await?;
    Ok(v)
}
pub async fn history(
    pool: &PgPool,
    p: Principal,
    kind: Kind,
    id: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<Organization>, StoreError> {
    reader(p)?;
    if after < 0 || !(1..=16).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    load(&mut tx, p, kind, id).await?;
    let rows=sqlx::query_scalar::<_,Json<Organization>>("SELECT document FROM kepler_payments.organization_records WHERE tenant_id=$1 AND kind=$2 AND organization_id=$3 AND revision>$4 ORDER BY revision LIMIT $5").bind(p.tenant_id).bind(kind.code()).bind(id).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|Json(v)| v).collect())
}
pub async fn partners(
    pool: &PgPool,
    p: Principal,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Organization>, StoreError> {
    reader(p)?;
    if after.is_some_and(|v| v.is_nil()) || !(1..=16).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    load(&mut tx, p, Kind::Merchant, p.tenant_id).await?;
    let rows=sqlx::query_scalar::<_,Json<Organization>>("SELECT document FROM kepler_payments.organization_current WHERE tenant_id=$1 AND kind='partner' AND ($2::uuid IS NULL OR organization_id>$2) ORDER BY organization_id LIMIT $3").bind(p.tenant_id).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|Json(v)| v).collect())
}
// The scope is resolved from the authenticated credential, never a user-provided partner ID.
async fn bound_partner(tx: &mut Tx<'_>, p: Principal) -> Result<Uuid, StoreError> {
    if p.role != Role::PartnerReader {
        return Err(StoreError::Forbidden);
    }
    sqlx::query_scalar::<_,Uuid>("SELECT partner_id FROM kepler_payments.service_credentials WHERE tenant_id=$1 AND id=$2 AND role='partner_reader' AND revoked_at IS NULL AND expires_at>clock_timestamp() AND partner_id IS NOT NULL").bind(p.tenant_id).bind(p.actor_id).fetch_optional(&mut **tx).await?.ok_or(StoreError::Forbidden)
}
pub async fn identity(pool: &PgPool, p: Principal) -> Result<PartnerIdentity, StoreError> {
    let mut tx = db::scoped(pool, p).await?;
    let id = bound_partner(&mut tx, p).await?;
    let o = load(&mut tx, p, Kind::Partner, id).await?;
    let v = PartnerIdentity {
        id: o.id,
        status: o.status,
        profile: o.profile,
        review_valid_until: o.review.map(|r| r.valid_until),
    };
    tx.commit().await?;
    Ok(v)
}
pub async fn report_partner(
    pool: &PgPool,
    p: Principal,
    requested: Option<Uuid>,
) -> Result<PartnerReport, StoreError> {
    let mut tx = db::scoped(pool, p).await?;
    let id = if let Some(id) = requested {
        reader(p)?;
        id
    } else {
        bound_partner(&mut tx, p).await?
    };
    load(&mut tx, p, Kind::Partner, id).await?;
    // Only this partner's position projection. Never include plan, booking, provider or counterparty data of other partners.
    let Json(v)=sqlx::query_scalar::<_,Json<PartnerReport>>(r#"SELECT jsonb_build_object('partner_id',$2::uuid,'as_of',statement_timestamp(),'positions',coalesce(jsonb_agg(row ORDER BY currency),'[]'::jsonb)) FROM (
 SELECT s.currency,jsonb_build_object('currency',s.currency,'budget_minor',sum(s.budget)::text,'accrued_minor',sum(s.accrued)::text,'payout_reserved_minor',sum(s.reserved)::text,'paid_minor',sum(s.paid)::text,'return_reserved_minor',sum(c.liability_held)::text,'returned_liability_minor',sum(c.liability_returned)::text,'free_liability_minor',sum(c.liability_available)::text) row
 FROM kepler_payments.settlement_positions s JOIN kepler_payments.refund_capacity c USING(tenant_id,plan_id,component_id,currency)
 WHERE s.tenant_id=$1 AND s.partner_id=$2 GROUP BY s.currency
 ) x"#).bind(p.tenant_id).bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(v)
}
pub async fn events(
    pool: &PgPool,
    p: Principal,
    after: i64,
    limit: i64,
) -> Result<PartnerFeed, StoreError> {
    if after < 0 || !(1..=100).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    let id = bound_partner(&mut tx, p).await?;
    let rows=sqlx::query_scalar::<_,Json<PartnerNotice>>("SELECT jsonb_build_object('id',id,'sequence',sequence,'kind',kind,'created_at',created_at) FROM kepler_payments.partner_notifications WHERE tenant_id=$1 AND partner_id=$2 AND sequence>$3 ORDER BY sequence LIMIT $4").bind(p.tenant_id).bind(id).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(PartnerFeed {
        partner_id: id,
        events: rows.into_iter().map(|Json(v)| v).collect(),
    })
}
pub async fn report_merchant(
    pool: &PgPool,
    p: Principal,
    from: NaiveDate,
    until: NaiveDate,
) -> Result<MerchantReport, StoreError> {
    reader(p)?;
    if !valid_period(from, until) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    load(&mut tx, p, Kind::Merchant, p.tenant_id).await?;
    let start = DateTime::<Utc>::from_naive_utc_and_offset(
        from.and_hms_opt(0, 0, 0).ok_or(StoreError::Invalid)?,
        Utc,
    );
    let end = DateTime::<Utc>::from_naive_utc_and_offset(
        until.and_hms_opt(0, 0, 0).ok_or(StoreError::Invalid)?,
        Utc,
    );
    let rows=sqlx::query_scalar::<_,Json<MerchantTotals>>(r#"WITH entries AS (
 SELECT currency,'drafted' kind,sum(amount_minor) amount FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND created_at>=$2 AND created_at<$3 GROUP BY currency
 UNION ALL SELECT currency,'captured',sum((snapshot#>>'{last_operation,money,amount_minor}')::numeric) FROM kepler_payments.payment_lifecycle_events
 WHERE tenant_id=$1 AND created_at>=$2 AND created_at<$3 AND event_type='provider_evidence' AND snapshot#>>'{last_operation,kind}'='capture' AND snapshot#>>'{last_operation,phase}'='succeeded' GROUP BY currency
 UNION ALL SELECT c.currency,CASE WHEN e.status='succeeded' THEN 'refunded' WHEN e.status IN('won','recovered') THEN 'dispute_recovered' ELSE 'dispute_debited' END,sum(c.amount_minor)
 FROM kepler_payments.refund_events e JOIN kepler_payments.refund_cases c ON (c.tenant_id,c.id)=(e.tenant_id,e.case_id) WHERE e.tenant_id=$1 AND e.created_at>=$2 AND e.created_at<$3 AND e.journal_id IS NOT NULL GROUP BY c.currency,2
 UNION ALL SELECT b.currency,'partner_paid',sum(b.total_minor) FROM kepler_payments.settlement_batch_events e JOIN kepler_payments.settlement_batches b ON (b.tenant_id,b.id)=(e.tenant_id,e.batch_id)
 WHERE e.tenant_id=$1 AND e.created_at>=$2 AND e.created_at<$3 AND e.status='settled' GROUP BY b.currency
 ) SELECT jsonb_build_object('currency',currency,'drafted_minor',coalesce(sum(amount) FILTER(WHERE kind='drafted'),0)::text,'captured_minor',coalesce(sum(amount) FILTER(WHERE kind='captured'),0)::text,'refunded_minor',coalesce(sum(amount) FILTER(WHERE kind='refunded'),0)::text,'dispute_debited_minor',coalesce(sum(amount) FILTER(WHERE kind='dispute_debited'),0)::text,'dispute_recovered_minor',coalesce(sum(amount) FILTER(WHERE kind='dispute_recovered'),0)::text,'partner_paid_minor',coalesce(sum(amount) FILTER(WHERE kind='partner_paid'),0)::text) FROM entries GROUP BY currency ORDER BY currency"#).bind(p.tenant_id).bind(start).bind(end).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(MerchantReport {
        merchant_id: p.tenant_id,
        from,
        until,
        totals: rows.into_iter().map(|Json(v)| v).collect(),
    })
}
