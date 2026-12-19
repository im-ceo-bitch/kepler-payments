//! Scoped risk review, immutable report imports, and audit reads. The database dispatch guard is authoritative.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::{self, Trace},
};
use kepler_payments_domain::{lifecycle::Snapshot, valid_idempotency_key, Role};
use kepler_payments_protocol::risk::*;
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;

fn map_write(e: sqlx::Error) -> StoreError {
    match e.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("23505") => StoreError::Conflict,
        Some("23514") => StoreError::StateConflict,
        Some("42501") => StoreError::Forbidden,
        _ => StoreError::Database,
    }
}
fn can_read(p: Principal) -> bool {
    matches!(
        p.role,
        Role::RiskReviewer | Role::RiskApprover | Role::FinancialAuditor
    )
}
fn can_report(p: Principal) -> bool {
    matches!(
        p.role,
        Role::ReconciliationImporter | Role::FinancialAuditor
    )
}
fn trace_valid(trace: Trace) -> bool {
    !trace.correlation_id.is_nil() && !trace.request_id.is_nil()
}
async fn current(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    intent: Uuid,
) -> Result<Option<ReviewEvent>, StoreError> {
    Ok(sqlx::query_scalar::<_,Json<ReviewEvent>>("SELECT to_jsonb(r)-'tenant_id'-'idempotency_key' FROM kepler_payments.risk_reviews r WHERE tenant_id=$1 AND intent_id=$2 ORDER BY revision DESC LIMIT 1").bind(tenant).bind(intent).fetch_optional(&mut **tx).await?.map(|v|v.0))
}
pub async fn publish_policy(
    pool: &PgPool,
    tenant: Uuid,
    policy: &Policy,
) -> Result<Uuid, StoreError> {
    if tenant.is_nil() || !policy.valid() {
        return Err(StoreError::Invalid);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.risk_policies(tenant_id,id,currency,max_authorize_minor,hourly_authorize_minor,hourly_authorize_count) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(tenant).bind(id).bind(policy.currency.code()).bind(policy.max_authorize_minor.get()).bind(policy.hourly_authorize_minor.get()).bind(i32::try_from(policy.hourly_authorize_count).map_err(|_|StoreError::Invalid)?).execute(pool).await.map_err(map_write)?;
    Ok(id)
}
pub async fn review(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    key: &str,
    req: &ReviewRequest,
    trace: Trace,
) -> Result<(ReviewEvent, bool), StoreError> {
    if !matches!(
        (p.role, req.action),
        (Role::RiskReviewer, ReviewAction::Hold) | (Role::RiskApprover, ReviewAction::Release)
    ) {
        return Err(StoreError::Forbidden);
    }
    if intent.is_nil() || !req.valid() || !valid_idempotency_key(key) || !trace_valid(trace) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,31115))")
        .bind(format!("{}:{key}", p.tenant_id))
        .execute(&mut *tx)
        .await?;
    if let Some(Json(prior))=sqlx::query_scalar::<_,Json<ReviewEvent>>("SELECT to_jsonb(r)-'tenant_id'-'idempotency_key' FROM kepler_payments.risk_reviews r WHERE tenant_id=$1 AND idempotency_key=$2").bind(p.tenant_id).bind(key).fetch_optional(&mut *tx).await? {
        if prior.intent_id!=intent || prior.action!=req.action || prior.reason!=req.reason || prior.revision!=req.expected_revision+1 { return Err(StoreError::Conflict); }
        tx.commit().await?; return Ok((prior,true));
    }
    lifecycle::lock(&mut tx, p.tenant_id, intent).await?;
    lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let prior = current(&mut tx, p.tenant_id, intent).await?;
    if prior.as_ref().map_or(0, |r| r.revision) != req.expected_revision {
        return Err(StoreError::StateConflict);
    }
    let action = match req.action {
        ReviewAction::Hold => "hold",
        ReviewAction::Release => "release",
    };
    let reason = match req.reason {
        ReviewReason::ManualReview => "manual_review",
        ReviewReason::ComplianceReview => "compliance_review",
        ReviewReason::SuspectedDuplicate => "suspected_duplicate",
        ReviewReason::RiskAnomaly => "risk_anomaly",
        ReviewReason::ReviewCompleted => "review_completed",
    };
    let Json(event)=sqlx::query_scalar::<_,Json<ReviewEvent>>("INSERT INTO kepler_payments.risk_reviews AS r(tenant_id,id,intent_id,revision,action,reason,actor_id,correlation_id,request_id,idempotency_key) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING to_jsonb(r)-'tenant_id'-'idempotency_key'")
        .bind(p.tenant_id).bind(Uuid::new_v4()).bind(intent).bind(req.expected_revision+1).bind(action).bind(reason).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(key).fetch_one(&mut *tx).await.map_err(map_write)?;
    tx.commit().await?;
    Ok((event, false))
}
pub async fn view(pool: &PgPool, p: Principal, intent: Uuid) -> Result<RiskView, StoreError> {
    if !can_read(p) {
        return Err(StoreError::Forbidden);
    }
    if intent.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    lifecycle::lock(&mut tx, p.tenant_id, intent).await?;
    let state = lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let current_review = current(&mut tx, p.tenant_id, intent).await?;
    let policy=sqlx::query_scalar::<_,Json<Policy>>("SELECT jsonb_build_object('currency',currency,'max_authorize_minor',max_authorize_minor::text,'hourly_authorize_minor',hourly_authorize_minor::text,'hourly_authorize_count',hourly_authorize_count) FROM kepler_payments.risk_policies WHERE tenant_id=$1 AND currency=$2 ORDER BY created_at DESC,id DESC LIMIT 1").bind(p.tenant_id).bind(state.money.currency.code()).fetch_optional(&mut *tx).await?.map(|v|v.0);
    let other_intents_for_booking=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.payment_intents a JOIN kepler_payments.payment_intents b ON (a.tenant_id,a.booking_id)=(b.tenant_id,b.booking_id) WHERE a.tenant_id=$1 AND a.id=$2 AND b.id<>a.id").bind(p.tenant_id).bind(intent).fetch_one(&mut *tx).await?;
    let unresolved_operation = state.last_operation.is_some_and(|op| {
        matches!(
            op.phase,
            kepler_payments_domain::lifecycle::Phase::InFlight
                | kepler_payments_domain::lifecycle::Phase::Unknown
                | kepler_payments_domain::lifecycle::Phase::RequiresAction
        )
    });
    tx.commit().await?;
    Ok(RiskView {
        intent_id: intent,
        current_review,
        policy,
        other_intents_for_booking,
        unresolved_operation,
    })
}
pub async fn history(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    after: i64,
) -> Result<Vec<ReviewEvent>, StoreError> {
    if !can_read(p) {
        return Err(StoreError::Forbidden);
    }
    if intent.is_nil() || after < 0 {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let rows=sqlx::query_scalar::<_,Json<ReviewEvent>>("SELECT to_jsonb(r)-'tenant_id'-'idempotency_key' FROM kepler_payments.risk_reviews r WHERE tenant_id=$1 AND intent_id=$2 AND revision>$3 ORDER BY revision LIMIT 50").bind(p.tenant_id).bind(intent).bind(after).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}
/// Capture evidence is compared at import time, never used to move money or automatically post ledger entries.
pub async fn import(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &ImportRequest,
    trace: Trace,
) -> Result<(Report, bool), StoreError> {
    if p.role != Role::ReconciliationImporter {
        return Err(StoreError::Forbidden);
    }
    if !req.valid() || !valid_idempotency_key(key) || !trace_valid(trace) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    // Tenant serializes both keys and source-reference identities. Separate from dispatch locks.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,31116))")
        .bind(p.tenant_id.to_string())
        .execute(&mut *tx)
        .await?;
    let existing=sqlx::query_as::<_,(String,Json<Report>)>("SELECT idempotency_key,jsonb_build_object('id',id,'input',input,'rows',result,'actor_id',actor_id,'correlation_id',correlation_id,'request_id',request_id,'created_at',created_at) FROM kepler_payments.capture_reconciliation_reports WHERE tenant_id=$1 AND (idempotency_key=$2 OR (route_id=$3 AND statement_ref=$4)) LIMIT 2").bind(p.tenant_id).bind(key).bind(req.route_id).bind(&req.statement_ref).fetch_all(&mut *tx).await?;
    if existing.len() > 1 {
        return Err(StoreError::Conflict);
    }
    if let Some((prior_key, Json(prior))) = existing.into_iter().next() {
        if prior_key != key || &prior.input != req {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        return Ok((prior, true));
    }
    let route_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM kepler_payments.provider_routes WHERE tenant_id=$1 AND id=$2)",
    )
    .bind(p.tenant_id)
    .bind(req.route_id)
    .fetch_one(&mut *tx)
    .await?;
    if !route_exists {
        return Err(StoreError::NotFound);
    }
    let past: bool = sqlx::query_scalar("SELECT $1::timestamptz<=clock_timestamp()")
        .bind(req.until_at)
        .fetch_one(&mut *tx)
        .await?;
    if !past {
        return Err(StoreError::Invalid);
    }
    let snapshots=sqlx::query_scalar::<_,Json<Snapshot>>("SELECT snapshot FROM kepler_payments.payment_lifecycle_events e WHERE tenant_id=$1 AND provider_route=$2 AND EXISTS(SELECT 1 FROM kepler_payments.provider_intent_bindings b WHERE b.tenant_id=e.tenant_id AND b.intent_id=e.intent_id AND b.route_id::text=e.provider_route) AND created_at>=$3 AND created_at<$4 AND event_type='provider_evidence' AND snapshot#>>'{last_operation,kind}'='capture' AND snapshot#>>'{last_operation,phase}'='succeeded' ORDER BY created_at,id LIMIT 41").bind(p.tenant_id).bind(req.route_id.to_string()).bind(req.from_at).bind(req.until_at).fetch_all(&mut *tx).await?;
    let internal = snapshots
        .into_iter()
        .map(|Json(s)| {
            let op = s.last_operation.ok_or(StoreError::Database)?;
            Ok(CaptureLine {
                operation_id: op.id,
                provider_operation_id: op.provider_operation_id.ok_or(StoreError::Database)?,
                money: op.money,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let rows = compare(&internal, &req.captures).ok_or(StoreError::Invalid)?;
    let Json(report)=sqlx::query_scalar::<_,Json<Report>>("INSERT INTO kepler_payments.capture_reconciliation_reports(tenant_id,id,route_id,statement_ref,from_at,until_at,source_sha256,input,result,actor_id,correlation_id,request_id,idempotency_key) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) RETURNING jsonb_build_object('id',id,'input',input,'rows',result,'actor_id',actor_id,'correlation_id',correlation_id,'request_id',request_id,'created_at',created_at)").bind(p.tenant_id).bind(Uuid::new_v4()).bind(req.route_id).bind(&req.statement_ref).bind(req.from_at).bind(req.until_at).bind(&req.source_sha256).bind(Json(req)).bind(Json(rows)).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(key).fetch_one(&mut *tx).await.map_err(map_write)?;
    tx.commit().await?;
    Ok((report, false))
}
pub async fn report(pool: &PgPool, p: Principal, id: Uuid) -> Result<Report, StoreError> {
    if !can_report(p) {
        return Err(StoreError::Forbidden);
    }
    if id.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    let Json(value)=sqlx::query_scalar::<_,Json<Report>>("SELECT jsonb_build_object('id',id,'input',input,'rows',result,'actor_id',actor_id,'correlation_id',correlation_id,'request_id',request_id,'created_at',created_at) FROM kepler_payments.capture_reconciliation_reports WHERE tenant_id=$1 AND id=$2").bind(p.tenant_id).bind(id).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
    tx.commit().await?;
    Ok(value)
}
pub async fn audit(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
) -> Result<DraftAuditView, StoreError> {
    if p.role != Role::FinancialAuditor {
        return Err(StoreError::Forbidden);
    }
    if intent.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let events=sqlx::query_scalar::<_,Json<DraftAuditEvent>>("SELECT to_jsonb(a)-'tenant_id' FROM kepler_payments.audit_events a WHERE tenant_id=$1 AND resource_id=$2 ORDER BY created_at,id LIMIT 50").bind(p.tenant_id).bind(intent).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(DraftAuditView {
        intent_id: intent,
        draft_audit_events: events.into_iter().map(|v| v.0).collect(),
    })
}
