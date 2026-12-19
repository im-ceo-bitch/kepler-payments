//! Checkout sessions wrap existing intents. They never create an intent, move funds or handle card data.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::{self, Trace},
    routing,
};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{lifecycle::Status, valid_idempotency_key, MinorUnits, Money, Role};
use kepler_payments_protocol::checkout::*;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: Uuid,
    intent_id: Uuid,
    country: String,
    require_partial_capture: bool,
    max_risk_bps: i32,
    currency: String,
    amount_minor: i64,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}
impl TryFrom<SessionRow> for Session {
    type Error = StoreError;
    fn try_from(row: SessionRow) -> Result<Self, Self::Error> {
        let value = Self {
            id: row.id,
            request: CreateSession {
                intent_id: row.intent_id,
                country: row.country,
                require_partial_capture: row.require_partial_capture,
                max_risk_bps: u16::try_from(row.max_risk_bps).map_err(|_| StoreError::Database)?,
            },
            money: Money {
                amount_minor: MinorUnits::new(row.amount_minor)
                    .map_err(|_| StoreError::Database)?,
                currency: serde_json::from_value(serde_json::Value::String(row.currency))
                    .map_err(|_| StoreError::Database)?,
            },
            created_at: row.created_at,
            expires_at: row.expires_at,
        };
        if !value.valid() {
            return Err(StoreError::Database);
        }
        Ok(value)
    }
}
async fn load(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Session, StoreError> {
    sqlx::query_as::<_, SessionRow>("SELECT id,intent_id,country,require_partial_capture,max_risk_bps,currency,amount_minor,created_at,expires_at FROM kepler_payments.checkout_sessions WHERE tenant_id=$1 AND id=$2")
        .bind(tenant).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?.try_into()
}
async fn clock(tx: &mut Transaction<'_, Postgres>) -> Result<DateTime<Utc>, StoreError> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await?)
}
fn reader(p: Principal, id: Uuid) -> Result<(), StoreError> {
    if !p.role.can_read_checkout() {
        return Err(StoreError::Forbidden);
    }
    if id.is_nil() {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
pub async fn create(
    pool: &PgPool,
    p: Principal,
    key: &str,
    request: &CreateSession,
    trace: Trace,
) -> Result<(Session, bool), StoreError> {
    if p.role != Role::CheckoutOperator {
        return Err(StoreError::Forbidden);
    }
    if !request.validate()
        || !valid_idempotency_key(key)
        || trace.correlation_id.is_nil()
        || trace.request_id.is_nil()
    {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    // Serialize the tenant-level key before taking the intent lock. Different keys may race on one intent.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,31014))")
        .bind(format!("{}:{key}", p.tenant_id))
        .execute(&mut *tx)
        .await?;
    if let Some(row) = sqlx::query_as::<_, SessionRow>("SELECT id,intent_id,country,require_partial_capture,max_risk_bps,currency,amount_minor,created_at,expires_at FROM kepler_payments.checkout_sessions WHERE tenant_id=$1 AND idempotency_key=$2")
        .bind(p.tenant_id).bind(key).fetch_optional(&mut *tx).await? {
        let prior: Session = row.try_into()?;
        if &prior.request != request {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        return Ok((prior,true));
    }
    lifecycle::lock(&mut tx, p.tenant_id, request.intent_id).await?;
    let payment = lifecycle::load(&mut tx, p.tenant_id, request.intent_id).await?;
    if payment.status != Status::Draft || payment.revision != 0 {
        return Err(StoreError::StateConflict);
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.checkout_sessions WHERE tenant_id=$1 AND intent_id=$2 AND expires_at>clock_timestamp())")
        .bind(p.tenant_id).bind(request.intent_id).fetch_one(&mut *tx).await?;
    if active {
        return Err(StoreError::StateConflict);
    }
    let row = sqlx::query_as::<_, SessionRow>("INSERT INTO kepler_payments.checkout_sessions(tenant_id,id,intent_id,country,require_partial_capture,max_risk_bps,currency,amount_minor,idempotency_key,actor_id,correlation_id,request_id,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,clock_timestamp()+interval '15 minutes') RETURNING id,intent_id,country,require_partial_capture,max_risk_bps,currency,amount_minor,created_at,expires_at")
        .bind(p.tenant_id).bind(Uuid::new_v4()).bind(request.intent_id).bind(&request.country).bind(request.require_partial_capture).bind(i32::from(request.max_risk_bps)).bind(payment.money.currency.code()).bind(payment.money.amount_minor.get()).bind(key).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).fetch_one(&mut *tx).await?;
    let value = row.try_into()?;
    tx.commit().await?;
    Ok((value, false))
}
pub async fn get(pool: &PgPool, p: Principal, id: Uuid) -> Result<SessionView, StoreError> {
    reader(p, id)?;
    let mut tx = db::scoped(pool, p).await?;
    let session = load(&mut tx, p.tenant_id, id).await?;
    lifecycle::lock(&mut tx, p.tenant_id, session.request.intent_id).await?;
    let payment = lifecycle::load(&mut tx, p.tenant_id, session.request.intent_id).await?;
    let observed_at = clock(&mut tx).await?;
    let status = SessionStatus::derive(&session, payment.status, observed_at);
    tx.commit().await?;
    Ok(SessionView {
        session,
        status,
        payment_status: payment.status,
        observed_at,
    })
}
pub async fn methods(pool: &PgPool, p: Principal, id: Uuid) -> Result<PaymentMethods, StoreError> {
    reader(p, id)?;
    let mut tx = db::scoped(pool, p).await?;
    let session = load(&mut tx, p.tenant_id, id).await?;
    // Preview is read-only; do not block payment execution for a lengthy route evaluation.
    let payment = lifecycle::load(&mut tx, p.tenant_id, session.request.intent_id).await?;
    let observed_at = clock(&mut tx).await?;
    if SessionStatus::derive(&session, payment.status, observed_at) != SessionStatus::Open {
        return Err(StoreError::StateConflict);
    }
    let merchant_admitted: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM kepler_payments.organization_current o WHERE o.tenant_id=$1 AND o.organization_id=$1 AND o.kind='merchant' AND NOT kepler_payments.merchant_active(o.status,o.document))")
        .bind(p.tenant_id).fetch_one(&mut *tx).await?;
    if !merchant_admitted {
        return Err(StoreError::StateConflict);
    }
    let methods = routing::checkout_methods(
        &mut tx,
        p.tenant_id,
        &session.request,
        session.money,
        observed_at,
    )
    .await?;
    let latest = lifecycle::load(&mut tx, p.tenant_id, session.request.intent_id).await?;
    if SessionStatus::derive(&session, latest.status, clock(&mut tx).await?) != SessionStatus::Open
    {
        return Err(StoreError::StateConflict);
    }
    tx.commit().await?;
    Ok(PaymentMethods {
        session_id: id,
        observed_at,
        methods,
    })
}
