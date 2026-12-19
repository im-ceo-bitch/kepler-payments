//! Transactional append-only orchestration. No HTTP endpoint can report provider success.
use crate::{
    auth::Principal,
    db::{self, StoreError},
};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{
    lifecycle::{Command, Evidence, Phase, Snapshot, TransitionError},
    valid_idempotency_key, Currency, MinorUnits, Money,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct HistoryEvent {
    pub id: Uuid,
    pub sequence: i64,
    pub operation_id: Uuid,
    pub event_type: String,
    pub actor_id: Uuid,
    pub correlation_id: Uuid,
    pub request_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub snapshot: Json<Snapshot>,
}
fn transition(e: TransitionError) -> StoreError {
    match e {
        TransitionError::Invalid => StoreError::Invalid,
        TransitionError::Conflict => StoreError::StateConflict,
    }
}
fn digest<T: Serialize>(req: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(req).map_err(|_| StoreError::Invalid)?).into())
}
fn db_error(e: sqlx::Error) -> StoreError {
    if matches!(
        e.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23505" | "23514")
    ) {
        StoreError::StateConflict
    } else {
        StoreError::Database
    }
}
fn reader(p: Principal) -> Result<(), StoreError> {
    if p.role.can_read_lifecycle() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
fn executor(p: Principal) -> Result<(), StoreError> {
    if p.role.can_execute_payment() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
// Serialize all changes for one tenant + intent across every process. Hash collisions only serialize unrelated work.
pub(crate) async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    intent: Uuid,
) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 31003))")
        .bind(format!("{tenant}:{intent}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(crate) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    intent: Uuid,
) -> Result<Snapshot, StoreError> {
    if let Some(Json(snapshot))=sqlx::query_scalar::<_,Json<Snapshot>>("SELECT snapshot FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 ORDER BY sequence DESC LIMIT 1").bind(tenant).bind(intent).fetch_optional(&mut **tx).await?{return Ok(snapshot);}
    let (amount,currency):(i64,String)=sqlx::query_as("SELECT amount_minor,currency FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND id=$2").bind(tenant).bind(intent).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    let currency: Currency =
        serde_json::from_value(serde_json::json!(currency)).map_err(|_| StoreError::Database)?;
    Ok(Snapshot::new(
        intent,
        Money {
            amount_minor: MinorUnits::new(amount).map_err(|_| StoreError::Database)?,
            currency,
        },
    ))
}
#[derive(Clone, Copy)]
pub struct Trace {
    pub correlation_id: Uuid,
    pub request_id: Uuid,
}
struct EventMeta<'a> {
    kind: &'static str,
    key: Option<&'a str>,
    hash: Option<&'a [u8]>,
    evidence: Option<&'a str>,
}
async fn append(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    s: &Snapshot,
    trace: Trace,
    meta: EventMeta<'_>,
) -> Result<(), StoreError> {
    let op = s.last_operation.as_ref().ok_or(StoreError::Database)?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.payment_lifecycle_events(tenant_id,id,intent_id,sequence,operation_id,event_type,idempotency_key,request_hash,provider_route,evidence_id,actor_id,correlation_id,request_id,snapshot) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(p.tenant_id).bind(id).bind(s.intent_id).bind(s.revision).bind(op.id).bind(meta.kind).bind(meta.key).bind(meta.hash).bind(op.provider_route.as_deref()).bind(meta.evidence).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(Json(s)).execute(&mut **tx).await.map_err(db_error)?;
    // Provider identifiers are internal; only the financial state and operation identifier enter the shared outbox.
    let payload = serde_json::json!({"event_id":id,"intent_id":s.intent_id,"revision":s.revision,"status":s.status,"money":s.money,"authorized_minor":s.authorized_minor,"captured_minor":s.captured_minor,"released_minor":s.released_minor,"operation_id":op.id,"operation_kind":op.kind,"operation_phase":op.phase,"operation_money":op.money});
    sqlx::query("INSERT INTO kepler_payments.outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload,lifecycle_event_id) VALUES($1,$2,$3,'payment.lifecycle.changed.v1',$4,$5,$6)")
        .bind(p.tenant_id).bind(Uuid::new_v4()).bind(trace.correlation_id).bind(s.intent_id).bind(payload).bind(id).execute(&mut **tx).await?;
    Ok(())
}
pub async fn get(pool: &PgPool, p: Principal, intent: Uuid) -> Result<Snapshot, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let s = load(&mut tx, p.tenant_id, intent).await?;
    tx.commit().await?;
    Ok(s)
}
pub async fn history(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<HistoryEvent>, StoreError> {
    reader(p)?;
    if after < 0 || !(1..=100).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    load(&mut tx, p.tenant_id, intent).await?;
    let rows=sqlx::query_as::<_,HistoryEvent>("SELECT id,sequence,operation_id,event_type,actor_id,correlation_id,request_id,created_at,snapshot FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND sequence>$3 ORDER BY sequence LIMIT $4").bind(p.tenant_id).bind(intent).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows)
}
pub async fn command(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    key: &str,
    req: &Command,
    trace: Trace,
) -> Result<(Snapshot, bool), StoreError> {
    if !p.role.can_command_payment() {
        return Err(StoreError::Forbidden);
    }
    if !valid_idempotency_key(key) {
        return Err(StoreError::Invalid);
    }
    let hash = digest(req)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    if let Some((prior,Json(s)))=sqlx::query_as::<_,(Vec<u8>,Json<Snapshot>)>("SELECT request_hash,snapshot FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND idempotency_key=$3").bind(p.tenant_id).bind(intent).bind(key).fetch_optional(&mut *tx).await?{
        if prior.as_slice()!=hash.as_slice(){return Err(StoreError::Conflict);}tx.commit().await?;return Ok((s,true));
    }
    let s = load(&mut tx, p.tenant_id, intent)
        .await?
        .command(req, Uuid::new_v4())
        .map_err(transition)?;
    // A route-bound operation that cannot ever execute must not permanently
    // occupy the active-command slot. Validate before appending its command.
    crate::providers::validate_bound_command(&mut tx, p, &s, trace).await?;
    append(
        &mut tx,
        p,
        &s,
        trace,
        EventMeta {
            kind: "command",
            key: Some(key),
            hash: Some(hash.as_slice()),
            evidence: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok((s, false))
}
/// Legacy unregistered claim retained exclusively for disposable Block 03 tests.
/// Actual adapters must use the registered bridge; this function is not a dispatch permit.
pub async fn claim(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    operation: Uuid,
    route: &str,
    trace: Trace,
) -> Result<Snapshot, StoreError> {
    if std::env::var("KEPLER_ENV").as_deref() != Ok("test") {
        return Err(StoreError::Forbidden);
    }
    executor(p)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    let s = load(&mut tx, p.tenant_id, intent)
        .await?
        .claim(operation, route)
        .map_err(transition)?;
    append(
        &mut tx,
        p,
        &s,
        trace,
        EventMeta {
            kind: "dispatch_claimed",
            key: None,
            hash: None,
            evidence: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(s)
}
/// A crash after claim leaves InFlight. This is equally blocked; never reclaim or fail over.
pub async fn mark_unknown(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    operation: Uuid,
    trace: Trace,
) -> Result<Snapshot, StoreError> {
    executor(p)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    let current = load(&mut tx, p.tenant_id, intent).await?;
    if current
        .last_operation
        .as_ref()
        .is_some_and(|o| o.id == operation && o.phase == Phase::Unknown)
    {
        tx.commit().await?;
        return Ok(current);
    }
    let s = current.unknown(operation).map_err(transition)?;
    append(
        &mut tx,
        p,
        &s,
        trace,
        EventMeta {
            kind: "outcome_unknown",
            key: None,
            hash: None,
            evidence: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(s)
}
/// Trusted, verified adapter input only. No public route and no adapter/worker in Block 03.
/// Authentication of the external evidence itself must be implemented by the provider integration.
pub async fn record_evidence(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    e: &Evidence,
    trace: Trace,
) -> Result<(Snapshot, bool), StoreError> {
    executor(p)?;
    let hash = digest(e)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    if let Some((original,prior,Json(s)))=sqlx::query_as::<_,(Uuid,Vec<u8>,Json<Snapshot>)>("SELECT intent_id,request_hash,snapshot FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND provider_route=$2 AND evidence_id=$3").bind(p.tenant_id).bind(&e.provider_route).bind(&e.evidence_id).fetch_optional(&mut *tx).await?{
        if original!=intent || prior.as_slice()!=hash.as_slice(){return Err(StoreError::Conflict);}tx.commit().await?;return Ok((s,true));
    }
    let s = load(&mut tx, p.tenant_id, intent)
        .await?
        .resolve(e)
        .map_err(transition)?;
    append(
        &mut tx,
        p,
        &s,
        trace,
        EventMeta {
            kind: "provider_evidence",
            key: None,
            hash: Some(hash.as_slice()),
            evidence: Some(&e.evidence_id),
        },
    )
    .await?;
    tx.commit().await?;
    Ok((s, false))
}

/// Production adapter path: validate the registered route and persist the payment method
/// in the SAME transaction as the unique dispatch claim. Legacy claim is not an adapter permit.
pub(crate) async fn claim_registered(
    pool: &PgPool,
    job: crate::adapter_engine::Execution,
    route: &kepler_payments_protocol::Route,
) -> Result<Snapshot, StoreError> {
    let crate::adapter_engine::Execution {
        principal: p,
        intent,
        operation,
        method,
        trace,
        ..
    } = job;
    executor(p)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    crate::providers::route_lock(&mut tx, p.tenant_id, route.id).await?;
    let registered = crate::providers::load(&mut tx, p.tenant_id, route.id).await?;
    if registered.route() != *route || registered.disabled_at.is_some() {
        return Err(StoreError::StateConflict);
    }
    let s = load(&mut tx, p.tenant_id, intent).await?;
    let req = kepler_payments_protocol::Request::from_snapshot(
        route,
        &s,
        method,
        trace.correlation_id,
        None,
    )
    .map_err(|_| StoreError::Invalid)?;
    if req.identity.operation_id != operation {
        return Err(StoreError::StateConflict);
    }
    let decision =
        if req.identity.kind == kepler_payments_domain::lifecycle::OperationKind::Authorize {
            Some(crate::routing::verify_claim(&mut tx, job, &registered, &s).await?)
        } else {
            if job.routing_decision_id.is_some() {
                return Err(StoreError::StateConflict);
            }
            None
        };
    let next = s
        .claim(operation, &route.id.to_string())
        .map_err(transition)?;
    crate::providers::bind(&mut tx, p, intent, route.id, method, trace, decision).await?;
    append(
        &mut tx,
        p,
        &next,
        trace,
        EventMeta {
            kind: "dispatch_claimed",
            key: None,
            hash: None,
            evidence: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(next)
}

/// Read-only reconciliation context. Disabled routes remain available for lookup, never for new dispatch.
pub(crate) async fn registered_lookup(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    operation: Uuid,
    route: &kepler_payments_protocol::Route,
    method: kepler_payments_protocol::Method,
    trace: Trace,
) -> Result<Snapshot, StoreError> {
    executor(p)?;
    let mut tx = db::scoped(pool, p).await?;
    lock(&mut tx, p.tenant_id, intent).await?;
    if crate::providers::load(&mut tx, p.tenant_id, route.id)
        .await?
        .route()
        != *route
    {
        return Err(StoreError::StateConflict);
    }
    let s = load(&mut tx, p.tenant_id, intent).await?;
    let op = s
        .last_operation
        .as_ref()
        .filter(|o| {
            o.id == operation
                && matches!(
                    o.phase,
                    Phase::InFlight | Phase::Unknown | Phase::RequiresAction
                )
        })
        .ok_or(StoreError::StateConflict)?;
    if op.provider_route.as_deref() != Some(route.id.to_string().as_str()) {
        return Err(StoreError::StateConflict);
    }
    crate::providers::bind(&mut tx, p, intent, route.id, method, trace, None).await?;
    tx.commit().await?;
    Ok(s)
}
