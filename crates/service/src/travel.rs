//! Booking-scoped financial schedule. No booking creation, provider calls or money movement.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::Trace,
};
use kepler_payments_domain::{
    ledger::AuditStamp, settlement::Share, travel::*, valid_idempotency_key, CreateIntent,
    MinorUnits, Money,
};
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;
type Tx<'a> = Transaction<'a, Postgres>;

fn error(e: sqlx::Error) -> StoreError {
    match e.as_database_error().and_then(|v| v.code()).as_deref() {
        Some("23514") => StoreError::StateConflict,
        Some("23505") => StoreError::Conflict,
        Some("23503" | "23502") => StoreError::Invalid,
        _ => StoreError::Database,
    }
}
fn hash<T: Serialize>(v: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(v).map_err(|_| StoreError::Invalid)?).into())
}
async fn lock(
    pool: &PgPool,
    p: Principal,
    booking: Uuid,
    write: bool,
) -> Result<Tx<'_>, StoreError> {
    if !(if write {
        p.role.can_operate_travel()
    } else {
        p.role.can_read_travel()
    }) {
        return Err(StoreError::Forbidden);
    }
    if booking.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("SELECT kepler_payments.travel_lock($1,$2)")
        .bind(p.tenant_id)
        .bind(booking)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
async fn contract(tx: &mut Tx<'_>, p: Principal, b: Uuid) -> Result<TravelContract, StoreError> {
    let Json(v)=sqlx::query_scalar::<_,Json<TravelContract>>("SELECT document FROM kepler_payments.travel_records WHERE tenant_id=$1 AND id=$2 AND kind='contract'").bind(p.tenant_id).bind(b).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    Ok(v)
}
async fn stamp(tx: &mut Tx<'_>, p: Principal, t: Trace) -> Result<AuditStamp, StoreError> {
    if t.correlation_id.is_nil() || t.request_id.is_nil() {
        return Err(StoreError::Invalid);
    }
    Ok(AuditStamp {
        actor_id: p.actor_id,
        correlation_id: t.correlation_id,
        request_id: t.request_id,
        created_at: sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut **tx)
            .await?,
    })
}
struct Write<'a> {
    kind: &'static str,
    key: &'a str,
    digest: [u8; 32],
    booking: Uuid,
    p: Principal,
}
impl<'a> Write<'a> {
    fn new<T: Serialize>(
        kind: &'static str,
        key: &'a str,
        b: Uuid,
        p: Principal,
        request: &T,
    ) -> Result<Self, StoreError> {
        if !valid_idempotency_key(key) {
            return Err(StoreError::Invalid);
        }
        Ok(Self {
            kind,
            key,
            digest: hash(&(b, request))?,
            booking: b,
            p,
        })
    }
    async fn replay<T: DeserializeOwned + Send + Unpin + 'static>(
        &self,
        tx: &mut Tx<'_>,
    ) -> Result<Option<T>, StoreError> {
        let row=sqlx::query_as::<_,(Vec<u8>,Json<T>)>("SELECT request_hash,document FROM kepler_payments.travel_records WHERE tenant_id=$1 AND kind=$2 AND idempotency_key=$3").bind(self.p.tenant_id).bind(self.kind).bind(self.key).fetch_optional(&mut **tx).await?;
        match row {
            Some((h, Json(v))) if h.as_slice() == self.digest => Ok(Some(v)),
            Some(_) => Err(StoreError::Conflict),
            None => Ok(None),
        }
    }
    async fn insert<T: Serialize + Sync>(
        &self,
        tx: &mut Tx<'_>,
        id: Uuid,
        intent: Option<Uuid>,
        v: &T,
        a: &AuditStamp,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO kepler_payments.travel_records(tenant_id,id,booking_id,kind,intent_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(self.p.tenant_id).bind(id).bind(self.booking).bind(self.kind).bind(intent).bind(Json(v)).bind(self.key).bind(self.digest.as_slice()).bind(a.actor_id).bind(a.correlation_id).bind(a.request_id).bind(a.created_at).execute(&mut **tx).await.map_err(error)?;
        Ok(())
    }
}
async fn finish<T>(tx: Tx<'_>, v: T, replayed: bool) -> Result<(T, bool), StoreError> {
    tx.commit().await.map_err(error)?;
    Ok((v, replayed))
}
pub async fn create(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &CreateTravel,
    t: Trace,
) -> Result<(TravelContract, bool), StoreError> {
    let req = req.canonical();
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let b = req.booking_id;
    let w = Write::new("contract", key, b, p, &req)?;
    let mut tx = lock(pool, p, b, true).await?;
    if let Some(v) = w.replay(&mut tx).await? {
        return finish(tx, v, true).await;
    }
    let v = TravelContract {
        id: b,
        request: req,
        audit: stamp(&mut tx, p, t).await?,
    };
    w.insert(&mut tx, b, None, &v, &v.audit).await?;
    finish(tx, v, false).await
}
async fn positions(
    tx: &mut Tx<'_>,
    p: Principal,
    b: Uuid,
) -> Result<Vec<ComponentPosition>, StoreError> {
    Ok(sqlx::query_scalar::<_,Json<ComponentPosition>>("SELECT jsonb_build_object('installment_id',installment_id,'component_id',component_id,'original_minor',original::text,'reduced_minor',reduced::text,'captured_allocated_minor',allocated::text,'refunded_minor',refunded::text,'due_minor',due::text,'credit_required_minor',credit::text) FROM kepler_payments.travel_positions WHERE tenant_id=$1 AND booking_id=$2 ORDER BY installment_id,component_id").bind(p.tenant_id).bind(b).fetch_all(&mut **tx).await?.into_iter().map(|Json(v)|v).collect())
}
pub async fn issue(
    pool: &PgPool,
    p: Principal,
    b: Uuid,
    key: &str,
    req: &IssueRequest,
    t: Trace,
) -> Result<(TravelAttempt, bool), StoreError> {
    let w = Write::new("attempt", key, b, p, req)?;
    let mut tx = lock(pool, p, b, true).await?;
    if let Some(v) = w.replay(&mut tx).await? {
        return finish(tx, v, true).await;
    }
    let c = contract(&mut tx, p, b).await?;
    if !c
        .request
        .installments
        .iter()
        .any(|i| i.id == req.installment_id)
    {
        return Err(StoreError::NotFound);
    }
    let shares: Vec<Share> = positions(&mut tx, p, b)
        .await?
        .into_iter()
        .filter(|v| v.installment_id == req.installment_id)
        .map(|v| Share {
            component_id: v.component_id,
            amount_minor: v.due_minor,
        })
        .collect();
    let total = shares
        .iter()
        .try_fold(0i64, |sum, s| sum.checked_add(s.amount_minor.get()))
        .ok_or(StoreError::Invalid)?;
    if total == 0 {
        return Err(StoreError::StateConflict);
    }
    let money = Money {
        currency: c.request.money.currency,
        amount_minor: MinorUnits::new(total).map_err(|_| StoreError::Invalid)?,
    };
    let plan = c.request.plan(&shares).ok_or(StoreError::Database)?;
    plan.calculate(money.amount_minor)
        .map_err(|_| StoreError::StateConflict)?;
    let v = TravelAttempt {
        id: Uuid::new_v4(),
        booking_id: b,
        installment_id: req.installment_id,
        intent_id: Uuid::new_v4(),
        money,
        shares,
        settlement_plan: plan,
        audit: stamp(&mut tx, p, t).await?,
    };
    w.insert(&mut tx, v.id, Some(v.intent_id), &v, &v.audit)
        .await?;
    db::insert_draft(
        &mut tx,
        p,
        v.intent_id,
        &CreateIntent {
            booking_id: b,
            money,
        },
        t.correlation_id,
        t.request_id,
    )
    .await?;
    finish(tx, v, false).await
}
pub async fn reduce(
    pool: &PgPool,
    p: Principal,
    b: Uuid,
    key: &str,
    req: &ReductionRequest,
    t: Trace,
) -> Result<(Reduction, bool), StoreError> {
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let w = Write::new("reduction", key, b, p, req)?;
    let mut tx = lock(pool, p, b, true).await?;
    if let Some(v) = w.replay(&mut tx).await? {
        return finish(tx, v, true).await;
    }
    contract(&mut tx, p, b).await?;
    let v = Reduction {
        id: Uuid::new_v4(),
        booking_id: b,
        request: req.clone(),
        audit: stamp(&mut tx, p, t).await?,
    };
    w.insert(&mut tx, v.id, None, &v, &v.audit).await?;
    finish(tx, v, false).await
}
pub async fn report(
    pool: &PgPool,
    p: Principal,
    b: Uuid,
    key: &str,
    req: &ServiceReportRequest,
    t: Trace,
) -> Result<(ServiceReport, bool), StoreError> {
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let w = Write::new("service_report", key, b, p, req)?;
    let mut tx = lock(pool, p, b, true).await?;
    if let Some(v) = w.replay(&mut tx).await? {
        return finish(tx, v, true).await;
    }
    contract(&mut tx, p, b).await?;
    let revision:i64=sqlx::query_scalar("SELECT coalesce(max((document->>'revision')::bigint),0)+1 FROM kepler_payments.travel_records WHERE tenant_id=$1 AND booking_id=$2 AND kind='service_report' AND document#>>'{request,component_id}'=$3").bind(p.tenant_id).bind(b).bind(req.component_id.to_string()).fetch_one(&mut *tx).await?;
    let v = ServiceReport {
        id: Uuid::new_v4(),
        booking_id: b,
        request: req.clone(),
        revision,
        audit: stamp(&mut tx, p, t).await?,
    };
    w.insert(&mut tx, v.id, None, &v, &v.audit).await?;
    finish(tx, v, false).await
}
pub async fn get(pool: &PgPool, p: Principal, b: Uuid) -> Result<TravelView, StoreError> {
    let mut tx = lock(pool, p, b, false).await?;
    let contract = contract(&mut tx, p, b).await?;
    let positions = positions(&mut tx, p, b).await?;
    let installments=sqlx::query_scalar::<_,Json<InstallmentPosition>>("SELECT jsonb_build_object('installment_id',i.installment_id,'confirmed_captured_minor',coalesce(a.captured,0)::text,'unallocated_minor',coalesce(a.unallocated,0)::text,'active_intent_id',a.active,'overdue',i.due_at<=clock_timestamp() AND EXISTS(SELECT 1 FROM kepler_payments.travel_positions p WHERE p.tenant_id=i.tenant_id AND p.booking_id=i.booking_id AND p.installment_id=i.installment_id AND p.due>0)) FROM kepler_payments.travel_installments i LEFT JOIN LATERAL(SELECT sum(captured) captured,sum(captured-funded) unallocated,(array_agg(intent_id) FILTER(WHERE NOT kepler_payments.travel_terminal(status)))[1] active FROM kepler_payments.travel_attempt_state WHERE tenant_id=i.tenant_id AND booking_id=i.booking_id AND installment_id=i.installment_id) a ON true WHERE i.tenant_id=$1 AND i.booking_id=$2 ORDER BY i.due_at").bind(p.tenant_id).bind(b).fetch_all(&mut *tx).await?.into_iter().map(|Json(v)|v).collect();
    let service_reports=sqlx::query_scalar::<_,Json<ServiceReport>>("SELECT DISTINCT ON(document#>>'{request,component_id}') document FROM kepler_payments.travel_records WHERE tenant_id=$1 AND booking_id=$2 AND kind='service_report' ORDER BY document#>>'{request,component_id}',(document->>'revision')::bigint DESC").bind(p.tenant_id).bind(b).fetch_all(&mut *tx).await?.into_iter().map(|Json(v)|v).collect();
    tx.commit().await?;
    Ok(TravelView {
        contract,
        positions,
        installments,
        service_reports,
    })
}
pub async fn events(
    pool: &PgPool,
    p: Principal,
    b: Uuid,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<TravelEvent>, StoreError> {
    if !(1..=10).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = lock(pool, p, b, false).await?;
    contract(&mut tx, p, b).await?;
    let rows=sqlx::query_scalar::<_,Json<TravelEvent>>("SELECT jsonb_build_object('kind',kind,'record',document) FROM kepler_payments.travel_records WHERE tenant_id=$1 AND booking_id=$2 AND kind<>'contract' AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT $4").bind(p.tenant_id).bind(b).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|Json(v)| v).collect())
}
