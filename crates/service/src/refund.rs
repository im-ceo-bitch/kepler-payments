//! Evidence-driven refund/dispute orchestration. No unverified bank-side success.
//! Settlement lock fences both payouts and returns; booking lock fences travel admission.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    ledger,
    lifecycle::Trace,
};
use kepler_payments_domain::{
    ledger::{AuditStamp, Line, PostJournal, Side},
    refund::*,
    valid_idempotency_key, MinorUnits,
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
        Some("23503" | "23502" | "22P02") => StoreError::Invalid,
        _ => StoreError::Database,
    }
}
fn digest<T: Serialize>(v: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(v).map_err(|_| StoreError::Invalid)?).into())
}
fn key_check(key: &str, t: Trace) -> Result<(), StoreError> {
    if !valid_idempotency_key(key) || t.correlation_id.is_nil() || t.request_id.is_nil() {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
async fn locked(pool: &PgPool, p: Principal) -> Result<Tx<'_>, StoreError> {
    if !p.role.can_read_refund() {
        return Err(StoreError::Forbidden);
    }
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("SELECT kepler_payments.settlement_lock($1)")
        .bind(p.tenant_id)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
async fn lock_booking(tx: &mut Tx<'_>, p: Principal, intent: Uuid) -> Result<(), StoreError> {
    let b: Uuid = sqlx::query_scalar(
        "SELECT booking_id FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND id=$2",
    )
    .bind(p.tenant_id)
    .bind(intent)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    sqlx::query("SELECT kepler_payments.travel_lock($1,$2)")
        .bind(p.tenant_id)
        .bind(b)
        .execute(&mut **tx)
        .await?;
    Ok(())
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
async fn replay<T: DeserializeOwned + Send + Unpin + 'static>(
    tx: &mut Tx<'_>,
    p: Principal,
    kind: Option<CaseKind>,
    key: &str,
    d: &[u8; 32],
) -> Result<Option<T>, StoreError> {
    let row = if let Some(k) = kind {
        sqlx::query_as::<_,(Vec<u8>,Json<T>)>("SELECT request_hash,document FROM kepler_payments.refund_cases WHERE tenant_id=$1 AND kind=$2 AND idempotency_key=$3").bind(p.tenant_id).bind(k.code()).bind(key).fetch_optional(&mut **tx).await?
    } else {
        sqlx::query_as::<_,(Vec<u8>,Json<T>)>("SELECT request_hash,document FROM kepler_payments.refund_events WHERE tenant_id=$1 AND idempotency_key=$2").bind(p.tenant_id).bind(key).fetch_optional(&mut **tx).await?
    };
    match row {
        Some((h, Json(v))) if h.as_slice() == d => Ok(Some(v)),
        Some(_) => Err(StoreError::Conflict),
        None => Ok(None),
    }
}
async fn finish<T>(tx: Tx<'_>, v: T, r: bool) -> Result<(T, bool), StoreError> {
    tx.commit().await.map_err(error)?;
    Ok((v, r))
}
async fn capacities(
    tx: &mut Tx<'_>,
    p: Principal,
    plan: Uuid,
) -> Result<Vec<Capacity>, StoreError> {
    Ok(sqlx::query_scalar::<_,Json<Capacity>>("SELECT jsonb_build_object('component_id',component_id,'captured_minor',captured::text,'held_minor',held::text,'returned_minor',returned::text,'available_minor',available::text,'liability_available_minor',liability_available::text) FROM kepler_payments.refund_capacity WHERE tenant_id=$1 AND plan_id=$2 ORDER BY component_id").bind(p.tenant_id).bind(plan).fetch_all(&mut **tx).await?.into_iter().map(|Json(v)|v).collect())
}
async fn load(tx: &mut Tx<'_>, p: Principal, id: Uuid) -> Result<CaseView, StoreError> {
    let Json(v)=sqlx::query_scalar::<_,Json<CaseView>>("SELECT jsonb_build_object('case',document,'status',state,'revision',revision,'external_ref',external_ref) FROM kepler_payments.refund_case_state WHERE tenant_id=$1 AND id=$2").bind(p.tenant_id).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    Ok(v)
}
pub async fn create(
    pool: &PgPool,
    p: Principal,
    kind: CaseKind,
    key: &str,
    input: &CreateCase,
    t: Trace,
) -> Result<(Case, bool), StoreError> {
    if p.role != kind.create_role() {
        return Err(StoreError::Forbidden);
    }
    key_check(key, t)?;
    let req = input.canonical();
    if !req.validate(kind) {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(kind, &req))?;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, p, Some(kind), key, &d).await? {
        return finish(tx, v, true).await;
    }
    lock_booking(&mut tx, p, req.intent_id).await?;
    let (plan_id,route_id,provider_ref):(Uuid,Uuid,Option<String>)=sqlx::query_as("SELECT s.id,b.route_id,l.snapshot->>'authorization_provider_id' FROM kepler_payments.settlement_plans s JOIN kepler_payments.provider_intent_bindings b USING(tenant_id,intent_id) JOIN LATERAL(SELECT snapshot FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=s.tenant_id AND intent_id=s.intent_id ORDER BY sequence DESC LIMIT 1)l ON true WHERE s.tenant_id=$1 AND s.intent_id=$2").bind(p.tenant_id).bind(req.intent_id).fetch_optional(&mut *tx).await?.ok_or(StoreError::StateConflict)?;
    let payment_ref = provider_ref.ok_or(StoreError::StateConflict)?;
    let caps = capacities(&mut tx, p, plan_id).await?;
    let mut allocations = Vec::new();
    for share in &req.shares {
        let cap = caps
            .iter()
            .find(|x| x.component_id == share.component_id)
            .ok_or(StoreError::Invalid)?;
        if share.amount_minor > cap.available_minor {
            return Err(StoreError::StateConflict);
        }
        let liability_minor = share.amount_minor.min(cap.liability_available_minor);
        let loss_minor = MinorUnits::new(share.amount_minor.get() - liability_minor.get())
            .map_err(|_| StoreError::Invalid)?;
        if loss_minor.get() > 0 && req.loss_account_id.is_none() {
            return Err(StoreError::StateConflict);
        }
        allocations.push(Allocation {
            component_id: share.component_id,
            amount_minor: share.amount_minor,
            liability_minor,
            loss_minor,
        });
    }
    let case = Case {
        id: Uuid::new_v4(),
        kind,
        request: req,
        plan_id,
        route_id,
        payment_ref,
        allocations,
        audit: stamp(&mut tx, p, t).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.refund_cases(tenant_id,id,kind,intent_id,plan_id,route_id,currency,amount_minor,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
    .bind(p.tenant_id).bind(case.id).bind(kind.code()).bind(case.request.intent_id).bind(case.plan_id).bind(case.route_id).bind(case.request.money.currency.code()).bind(case.request.money.amount_minor.get()).bind(Json(&case)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(t.correlation_id).bind(t.request_id).bind(case.audit.created_at).execute(&mut *tx).await.map_err(error)?;
    finish(tx, case, false).await
}
async fn posting(
    tx: &mut Tx<'_>,
    p: Principal,
    case: &Case,
    event: &CaseEvent,
    restore: bool,
    t: Trace,
) -> Result<(), StoreError> {
    let collection:Uuid=sqlx::query_scalar("SELECT collection_account_id FROM kepler_payments.settlement_plans WHERE tenant_id=$1 AND id=$2").bind(p.tenant_id).bind(case.plan_id).fetch_one(&mut **tx).await?;
    let debit = if restore { Side::Credit } else { Side::Debit };
    let credit = if restore { Side::Debit } else { Side::Credit };
    let mut lines = vec![Line {
        account_id: collection,
        side: credit,
        amount_minor: case.request.money.amount_minor,
    }];
    let mut loss = 0i64;
    for a in &case.allocations {
        if a.liability_minor.get() > 0 {
            let account_id:Uuid=sqlx::query_scalar("SELECT payable_account_id FROM kepler_payments.settlement_components WHERE tenant_id=$1 AND plan_id=$2 AND id=$3").bind(p.tenant_id).bind(case.plan_id).bind(a.component_id).fetch_one(&mut **tx).await?;
            lines.push(Line {
                account_id,
                side: debit,
                amount_minor: a.liability_minor,
            });
        }
        loss = loss
            .checked_add(a.loss_minor.get())
            .ok_or(StoreError::Database)?;
    }
    if loss > 0 {
        lines.push(Line {
            account_id: case.request.loss_account_id.ok_or(StoreError::Database)?,
            side: debit,
            amount_minor: MinorUnits::new(loss).map_err(|_| StoreError::Database)?,
        });
    }
    let journal = PostJournal {
        currency: case.request.money.currency,
        source_system: JOURNAL_SOURCE.into(),
        source_event_id: event.id.to_string(),
        reference_id: Some(event.id),
        reversal_of: None,
        lines,
    };
    ledger::post_return(
        tx,
        p,
        event.journal_id.ok_or(StoreError::Database)?,
        &journal,
        t,
    )
    .await
}
pub async fn command(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
    key: &str,
    input: &Command,
    t: Trace,
) -> Result<(CaseEvent, bool), StoreError> {
    if p.role != input.role() {
        return Err(StoreError::Forbidden);
    }
    key_check(key, t)?;
    if id.is_nil() || input.evidence().is_some_and(|e| !e.validate()) {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(id, input))?;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, p, None, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let v = load(&mut tx, p, id).await?;
    lock_booking(&mut tx, p, v.case.request.intent_id).await?;
    let next = input
        .next(v.case.kind, v.status)
        .ok_or(StoreError::StateConflict)?;
    if input.evidence().is_some_and(|e| {
        e.route_id != v.case.route_id
            || e.payment_ref != v.case.payment_ref
            || e.money != v.case.request.money
            || v.external_ref
                .as_ref()
                .is_some_and(|r| r != &e.external_ref)
    }) {
        return Err(StoreError::StateConflict);
    }
    let post = next.debited() && !v.status.debited()
        || v.status.debited() && matches!(next, Status::Won | Status::Recovered);
    let event = CaseEvent {
        id: Uuid::new_v4(),
        case_id: id,
        revision: v.revision.checked_add(1).ok_or(StoreError::StateConflict)?,
        status: next,
        command: input.clone(),
        journal_id: post.then(Uuid::new_v4),
        audit: stamp(&mut tx, p, t).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.refund_events(tenant_id,id,case_id,route_id,revision,status,journal_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(p.tenant_id).bind(event.id).bind(id).bind(v.case.route_id).bind(event.revision).bind(event.status.code()).bind(event.journal_id).bind(Json(&event)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(t.correlation_id).bind(t.request_id).bind(event.audit.created_at).execute(&mut *tx).await.map_err(error)?;
    if post {
        posting(
            &mut tx,
            p,
            &v.case,
            &event,
            matches!(next, Status::Won | Status::Recovered),
            t,
        )
        .await?;
    }
    finish(tx, event, false).await
}
pub async fn get(pool: &PgPool, p: Principal, id: Uuid) -> Result<CaseView, StoreError> {
    let mut tx = locked(pool, p).await?;
    let v = load(&mut tx, p, id).await?;
    tx.commit().await?;
    Ok(v)
}
pub async fn events(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<CaseEvent>, StoreError> {
    if after < 0 || !(1..=32).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = locked(pool, p).await?;
    load(&mut tx, p, id).await?;
    let rows=sqlx::query_scalar::<_,Json<CaseEvent>>("SELECT document FROM kepler_payments.refund_events WHERE tenant_id=$1 AND case_id=$2 AND revision>$3 ORDER BY revision LIMIT $4").bind(p.tenant_id).bind(id).bind(after).bind(limit).fetch_all(&mut *tx).await?.into_iter().map(|Json(v)|v).collect();
    tx.commit().await?;
    Ok(rows)
}
pub async fn list(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<CaseView>, StoreError> {
    if !(1..=10).contains(&limit) || after.is_some_and(|v| v.is_nil()) {
        return Err(StoreError::Invalid);
    }
    let mut tx = locked(pool, p).await?;
    lock_booking(&mut tx, p, intent).await?;
    let rows=sqlx::query_scalar::<_,Json<CaseView>>("SELECT jsonb_build_object('case',document,'status',state,'revision',revision,'external_ref',external_ref) FROM kepler_payments.refund_case_state WHERE tenant_id=$1 AND intent_id=$2 AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT $4").bind(p.tenant_id).bind(intent).bind(after).bind(limit).fetch_all(&mut *tx).await?.into_iter().map(|Json(v)|v).collect();
    tx.commit().await?;
    Ok(rows)
}
pub async fn capacity(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
) -> Result<CapacityView, StoreError> {
    let mut tx = locked(pool, p).await?;
    lock_booking(&mut tx, p, intent).await?;
    let (plan_id,Json(currency)):(Uuid,Json<kepler_payments_domain::Currency>)=sqlx::query_as("SELECT id,to_jsonb(currency) FROM kepler_payments.settlement_plans WHERE tenant_id=$1 AND intent_id=$2").bind(p.tenant_id).bind(intent).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
    let components = capacities(&mut tx, p, plan_id).await?;
    tx.commit().await?;
    Ok(CapacityView {
        intent_id: intent,
        plan_id,
        currency,
        components,
    })
}
