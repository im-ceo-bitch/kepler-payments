//! Partner settlement accounting, not payout execution. All writes serialized per tenant;
//! paired ledger postings and immutable operational records commit in one transaction.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    ledger,
    lifecycle::Trace,
};
use kepler_payments_domain::{
    ledger::{AuditStamp, Line, PostJournal, Side},
    lifecycle::{OperationKind, Phase, Snapshot},
    settlement::*,
    valid_idempotency_key, MinorUnits, Money,
};
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use std::collections::BTreeMap;
use uuid::Uuid;
type Tx<'a> = Transaction<'a, Postgres>;
const PLAN: &str = "settlement_plans";
const FUND: &str = "settlement_funding";
const ADJUST: &str = "settlement_adjustments";
const RELEASE: &str = "settlement_releases";
const BATCH: &str = "settlement_batches";
const EVENT: &str = "settlement_batch_events";
fn reader(p: Principal) -> Result<(), StoreError> {
    if p.role.can_read_settlement() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
fn operator(p: Principal) -> Result<(), StoreError> {
    if p.role.can_operate_settlement() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
fn key_check(key: &str, trace: Trace) -> Result<(), StoreError> {
    if valid_idempotency_key(key) && !trace.correlation_id.is_nil() && !trace.request_id.is_nil() {
        Ok(())
    } else {
        Err(StoreError::Invalid)
    }
}
fn digest<T: Serialize>(value: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(value).map_err(|_| StoreError::Invalid)?).into())
}
async fn locked(pool: &PgPool, p: Principal) -> Result<Tx<'_>, StoreError> {
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("SELECT kepler_payments.settlement_lock($1)")
        .bind(p.tenant_id)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
async fn stamp(tx: &mut Tx<'_>, p: Principal, trace: Trace) -> Result<AuditStamp, StoreError> {
    Ok(AuditStamp {
        actor_id: p.actor_id,
        correlation_id: trace.correlation_id,
        request_id: trace.request_id,
        created_at: sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut **tx)
            .await?,
    })
}
async fn load<T: DeserializeOwned + Send + Unpin + 'static>(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    table: &'static str,
    id: Uuid,
) -> Result<T, StoreError> {
    let sql = match table {
        PLAN => "SELECT document FROM kepler_payments.settlement_plans WHERE tenant_id=$1 AND id=$2",
        FUND => "SELECT document FROM kepler_payments.settlement_funding WHERE tenant_id=$1 AND id=$2",
        ADJUST => "SELECT document FROM kepler_payments.settlement_adjustments WHERE tenant_id=$1 AND id=$2",
        RELEASE => "SELECT document FROM kepler_payments.settlement_releases WHERE tenant_id=$1 AND id=$2",
        BATCH => "SELECT document FROM kepler_payments.settlement_batches WHERE tenant_id=$1 AND id=$2",
        EVENT => "SELECT document FROM kepler_payments.settlement_batch_events WHERE tenant_id=$1 AND id=$2",
        _ => return Err(StoreError::Invalid),
    };
    Ok(sqlx::query_scalar::<_, Json<T>>(sql)
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?
        .0)
}
async fn replay<T: DeserializeOwned + Send + Unpin + 'static>(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    table: &'static str,
    key: &str,
    d: &[u8; 32],
) -> Result<Option<T>, StoreError> {
    let sql = match table {
        PLAN => "SELECT request_hash,document FROM kepler_payments.settlement_plans WHERE tenant_id=$1 AND idempotency_key=$2",
        FUND => "SELECT request_hash,document FROM kepler_payments.settlement_funding WHERE tenant_id=$1 AND idempotency_key=$2",
        ADJUST => "SELECT request_hash,document FROM kepler_payments.settlement_adjustments WHERE tenant_id=$1 AND idempotency_key=$2",
        RELEASE => "SELECT request_hash,document FROM kepler_payments.settlement_releases WHERE tenant_id=$1 AND idempotency_key=$2",
        BATCH => "SELECT request_hash,document FROM kepler_payments.settlement_batches WHERE tenant_id=$1 AND idempotency_key=$2",
        EVENT => "SELECT request_hash,document FROM kepler_payments.settlement_batch_events WHERE tenant_id=$1 AND idempotency_key=$2",
        _ => return Err(StoreError::Invalid),
    };
    if let Some((prior, Json(doc))) = sqlx::query_as::<_, (Vec<u8>, Json<T>)>(sql)
        .bind(tenant)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
    {
        if prior.as_slice() != d.as_slice() {
            return Err(StoreError::Conflict);
        }
        Ok(Some(doc))
    } else {
        Ok(None)
    }
}
async fn finish<T>(tx: Tx<'_>, value: T, replayed: bool) -> Result<(T, bool), StoreError> {
    tx.commit().await.map_err(ledger::db_error)?;
    Ok((value, replayed))
}
async fn positions(tx: &mut Tx<'_>, tenant: Uuid, plan: Uuid) -> Result<Vec<Position>, StoreError> {
    let rows=sqlx::query_scalar::<_,Json<Position>>("SELECT jsonb_build_object('component_id',component_id,'budget_minor',budget::text,'accrued_minor',accrued::text,'reserved_minor',reserved::text,'paid_minor',paid::text,'refund_reserved_minor',r.liability_held::text,'returned_liability_minor',r.liability_returned::text,'eligible',eligible) FROM kepler_payments.settlement_positions s JOIN kepler_payments.refund_capacity r USING(tenant_id,plan_id,component_id,currency) WHERE tenant_id=$1 AND plan_id=$2 ORDER BY component_id").bind(tenant).bind(plan).fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().map(|Json(v)| v).collect())
}
pub async fn get_plan(pool: &PgPool, p: Principal, id: Uuid) -> Result<PlanView, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    // Serialize the multi-query view against writes, to avoid a mixed-revision read.
    sqlx::query("SELECT kepler_payments.settlement_lock($1)")
        .bind(p.tenant_id)
        .execute(&mut *tx)
        .await?;
    let plan = load(&mut tx, p.tenant_id, PLAN, id).await?;
    let positions = positions(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(PlanView { plan, positions })
}
pub async fn get_plan_by_intent(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
) -> Result<PlanView, StoreError> {
    reader(p)?;
    let mut tx = locked(pool, p).await?;
    let Json(plan) = sqlx::query_scalar::<_, Json<Plan>>(
        "SELECT document FROM kepler_payments.settlement_plans WHERE tenant_id=$1 AND intent_id=$2",
    )
    .bind(p.tenant_id)
    .bind(intent)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    let positions = positions(&mut tx, p.tenant_id, plan.id).await?;
    tx.commit().await?;
    Ok(PlanView { plan, positions })
}
pub async fn create_plan(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    key: &str,
    req: &CreatePlan,
    trace: Trace,
) -> Result<(Plan, bool), StoreError> {
    operator(p)?;
    key_check(key, trace)?;
    let req = req.canonical();
    let d = digest(&(intent, &req))?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, PLAN, key, &d).await? {
        return finish(tx, v, true).await;
    }
    crate::lifecycle::lock(&mut tx, tenant, intent).await?;
    let (booking_id,Json(money))=sqlx::query_as::<_,(Uuid,Json<Money>)>("SELECT booking_id,jsonb_build_object('amount_minor',amount_minor::text,'currency',currency) FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND id=$2").bind(tenant).bind(intent).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
    let captured:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND captured>0)").bind(tenant).bind(intent).fetch_one(&mut *tx).await?;
    if captured {
        return Err(StoreError::StateConflict);
    }
    let components = req
        .calculate(money.amount_minor)
        .map_err(|_| StoreError::Invalid)?;
    let plan = Plan {
        id: Uuid::new_v4(),
        intent_id: intent,
        booking_id,
        money,
        collection_account_id: req.collection_account_id,
        components,
        audit: stamp(&mut tx, p, trace).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_plans(tenant_id,id,intent_id,currency,total_minor,collection_account_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(tenant).bind(plan.id).bind(intent).bind(money.currency.code()).bind(money.amount_minor.get()).bind(plan.collection_account_id).bind(Json(&plan)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(plan.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    for c in &plan.components {
        let v = &c.definition;
        sqlx::query("INSERT INTO kepler_payments.settlement_components(tenant_id,plan_id,id,currency,reference_id,kind,partner_id,payable_account_id,due_at,initial_budget,definition) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(tenant).bind(plan.id).bind(v.id).bind(money.currency.code()).bind(v.reference_id).bind(v.kind.code()).bind(v.partner_id).bind(v.payable_account_id).bind(v.due_at).bind(c.initial_budget_minor.get()).bind(Json(v)).execute(&mut *tx).await.map_err(ledger::db_error)?;
    }
    finish(tx, plan, false).await
}
fn journal(id: Uuid, money: Money, lines: Vec<Line>) -> PostJournal {
    PostJournal {
        currency: money.currency,
        source_system: JOURNAL_SOURCE.into(),
        source_event_id: id.to_string(),
        reference_id: Some(id),
        reversal_of: None,
        lines,
    }
}
fn line(account_id: Uuid, side: Side, amount_minor: MinorUnits) -> Line {
    Line {
        account_id,
        side,
        amount_minor,
    }
}
fn component(plan: &Plan, id: Uuid) -> Result<&ComponentInput, StoreError> {
    plan.components
        .iter()
        .find(|v| v.definition.id == id)
        .map(|v| &v.definition)
        .ok_or(StoreError::NotFound)
}
#[derive(sqlx::FromRow)]
struct CaptureRow {
    capture_event_id: Uuid,
    operation_id: Uuid,
    sequence: i64,
    observed_at: chrono::DateTime<chrono::Utc>,
    snapshot: Json<Snapshot>,
    registered: bool,
    funding_id: Option<Uuid>,
    journal_id: Option<Uuid>,
    funding_plan_id: Option<Uuid>,
    funding_currency: Option<String>,
    funding_amount: Option<i64>,
}
impl CaptureRow {
    fn evidence(self, plan: &Plan) -> Result<CaptureEvidence, StoreError> {
        let snapshot = self.snapshot.0;
        let op = snapshot
            .last_operation
            .filter(|o| {
                snapshot.intent_id == plan.intent_id
                    && snapshot.revision == self.sequence
                    && o.id == self.operation_id
                    && o.kind == OperationKind::Capture
                    && o.phase == Phase::Succeeded
                    && o.money.currency == plan.money.currency
            })
            .ok_or(StoreError::Database)?;
        let allocation = if self.funding_id.is_some() {
            if !self.registered
                || self.funding_plan_id != Some(plan.id)
                || self.funding_currency.as_deref() != Some(op.money.currency.code())
                || self.funding_amount != Some(op.money.amount_minor.get())
            {
                return Err(StoreError::Database);
            }
            CaptureAllocation::Allocated
        } else if self.registered {
            CaptureAllocation::Unallocated
        } else {
            CaptureAllocation::Unregistered
        };
        let evidence = CaptureEvidence {
            capture_event_id: self.capture_event_id,
            operation_id: self.operation_id,
            sequence: self.sequence,
            observed_at: self.observed_at,
            money: op.money,
            allocation,
            funding_id: self.funding_id,
            journal_id: self.journal_id,
        };
        if !evidence.valid() {
            return Err(StoreError::Database);
        }
        Ok(evidence)
    }
}
/// Shared predicate for discovery and the actual funding command. No provider
/// secrets/references leave the service. The persisted dispatch and recovery
/// job must belong to the same tenant, intent, operation and pinned route.
async fn capture_rows(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    plan: &Plan,
    event: Option<Uuid>,
    after: i64,
    limit: i64,
) -> Result<Vec<CaptureEvidence>, StoreError> {
    let rows = sqlx::query_as::<_,CaptureRow>(
        "SELECT e.id AS capture_event_id,e.operation_id,e.sequence,e.created_at AS observed_at,e.snapshot,
           EXISTS(SELECT 1 FROM kepler_payments.provider_intent_bindings b
             JOIN kepler_payments.reconciliation_jobs j ON j.tenant_id=b.tenant_id AND j.intent_id=b.intent_id AND j.route_id=b.route_id
             JOIN kepler_payments.payment_lifecycle_events c ON c.tenant_id=b.tenant_id AND c.intent_id=b.intent_id
               AND c.operation_id=j.operation_id AND c.provider_route=b.route_id::text AND c.event_type='dispatch_claimed'
             WHERE b.tenant_id=e.tenant_id AND b.intent_id=e.intent_id AND b.route_id::text=e.provider_route
               AND j.operation_id=e.operation_id AND c.sequence<e.sequence) AS registered,
           f.id AS funding_id,f.journal_id,f.plan_id AS funding_plan_id,f.currency AS funding_currency,f.amount_minor AS funding_amount
         FROM kepler_payments.payment_lifecycle_events e
         LEFT JOIN kepler_payments.settlement_funding f ON f.tenant_id=e.tenant_id AND f.capture_event_id=e.id
         WHERE e.tenant_id=$1 AND e.intent_id=$2 AND ($3::uuid IS NULL OR e.id=$3)
          AND e.sequence>$4 AND e.event_type='provider_evidence'
          AND e.snapshot#>>'{last_operation,kind}'='capture' AND e.snapshot#>>'{last_operation,phase}'='succeeded'
         ORDER BY e.sequence LIMIT $5"
    ).bind(tenant).bind(plan.intent_id).bind(event).bind(after).bind(limit).fetch_all(&mut **tx).await?;
    rows.into_iter().map(|row| row.evidence(plan)).collect()
}

pub async fn capture_evidence(
    pool: &PgPool,
    p: Principal,
    plan_id: Uuid,
    after: i64,
    limit: u32,
) -> Result<CaptureEvidencePage, StoreError> {
    reader(p)?;
    if plan_id.is_nil() || after < 0 || !(1..=100).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    // Same lock order as create_plan/fund. No claims, journal writes, bank I/O,
    // or changes to delivery state. The next command revalidates independently.
    let mut tx = locked(pool, p).await?;
    let plan: Plan = load(&mut tx, p.tenant_id, PLAN, plan_id).await?;
    let mut entries = capture_rows(
        &mut tx,
        p.tenant_id,
        &plan,
        None,
        after,
        i64::from(limit) + 1,
    )
    .await?;
    let has_more = entries.len() > limit as usize;
    if has_more {
        entries.pop();
    }
    let page = CaptureEvidencePage {
        plan_id: plan.id,
        intent_id: plan.intent_id,
        currency: plan.money.currency,
        next_after: if has_more {
            entries.last().map(|e| e.sequence)
        } else {
            None
        },
        entries,
    };
    if !page.valid(plan_id, after, limit) {
        return Err(StoreError::Database);
    }
    tx.commit().await?;
    Ok(page)
}

pub async fn fund(
    pool: &PgPool,
    p: Principal,
    plan_id: Uuid,
    key: &str,
    req: &FundingRequest,
    trace: Trace,
) -> Result<(Funding, bool), StoreError> {
    operator(p)?;
    key_check(key, trace)?;
    if req.capture_event_id.is_nil() {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(plan_id, req))?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, FUND, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let plan: Plan = load(&mut tx, tenant, PLAN, plan_id).await?;
    let capture = capture_rows(&mut tx, tenant, &plan, Some(req.capture_event_id), 0, 1)
        .await?
        .pop()
        .ok_or(StoreError::StateConflict)?;
    match capture.allocation {
        CaptureAllocation::Allocated => return Err(StoreError::Conflict),
        CaptureAllocation::Unregistered => return Err(StoreError::StateConflict),
        CaptureAllocation::Unallocated => {}
    }
    let out_of_order:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events e JOIN kepler_payments.payment_lifecycle_events n ON n.tenant_id=e.tenant_id AND n.intent_id=e.intent_id WHERE n.tenant_id=$1 AND n.id=$2 AND e.sequence<n.sequence AND e.event_type='provider_evidence' AND e.snapshot#>>'{last_operation,kind}'='capture' AND e.snapshot#>>'{last_operation,phase}'='succeeded' AND NOT EXISTS(SELECT 1 FROM kepler_payments.settlement_funding f WHERE f.tenant_id=e.tenant_id AND f.capture_event_id=e.id))").bind(tenant).bind(req.capture_event_id).fetch_one(&mut *tx).await?;
    if out_of_order {
        return Err(StoreError::StateConflict);
    }
    let shares = allocate(
        capture.money.amount_minor,
        &positions(&mut tx, tenant, plan_id).await?,
    )
    .map_err(|_| StoreError::StateConflict)?;
    let funding = Funding {
        id: Uuid::new_v4(),
        plan_id,
        capture_event_id: req.capture_event_id,
        money: capture.money,
        shares,
        journal_id: Uuid::new_v4(),
        audit: stamp(&mut tx, p, trace).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_funding(tenant_id,id,plan_id,capture_event_id,currency,amount_minor,journal_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(tenant).bind(funding.id).bind(plan_id).bind(funding.capture_event_id).bind(funding.money.currency.code()).bind(funding.money.amount_minor.get()).bind(funding.journal_id).bind(Json(&funding)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(funding.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    let mut lines = vec![line(
        plan.collection_account_id,
        Side::Debit,
        funding.money.amount_minor,
    )];
    for s in &funding.shares {
        sqlx::query("INSERT INTO kepler_payments.settlement_funding_lines(tenant_id,funding_id,plan_id,component_id,amount_minor) VALUES($1,$2,$3,$4,$5)").bind(tenant).bind(funding.id).bind(plan_id).bind(s.component_id).bind(s.amount_minor.get()).execute(&mut *tx).await.map_err(ledger::db_error)?;
        lines.push(line(
            component(&plan, s.component_id)?.payable_account_id,
            Side::Credit,
            s.amount_minor,
        ));
    }
    ledger::post_settlement(
        &mut tx,
        p,
        funding.journal_id,
        &journal(funding.id, funding.money, lines),
        trace,
    )
    .await?;
    finish(tx, funding, false).await
}
pub async fn adjust(
    pool: &PgPool,
    p: Principal,
    plan_id: Uuid,
    key: &str,
    req: &AdjustmentRequest,
    trace: Trace,
) -> Result<(Adjustment, bool), StoreError> {
    operator(p)?;
    key_check(key, trace)?;
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(plan_id, req))?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, ADJUST, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let plan: Plan = load(&mut tx, tenant, PLAN, plan_id).await?;
    let from = component(&plan, req.from_component_id)?;
    let to = component(&plan, req.to_component_id)?;
    let pos = positions(&mut tx, tenant, plan_id).await?;
    let x = pos
        .iter()
        .find(|v| v.component_id == from.id)
        .ok_or(StoreError::NotFound)?;
    let moved = moved_accrued(req, x).map_err(|_| StoreError::StateConflict)?;
    let a = Adjustment {
        id: Uuid::new_v4(),
        plan_id,
        request: req.clone(),
        moved_accrued_minor: moved,
        journal_id: if moved.get() > 0 {
            Some(Uuid::new_v4())
        } else {
            None
        },
        audit: stamp(&mut tx, p, trace).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_adjustments(tenant_id,id,plan_id,from_component_id,to_component_id,amount_minor,moved_accrued,evidence_ref,journal_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
        .bind(tenant).bind(a.id).bind(plan_id).bind(from.id).bind(to.id).bind(req.amount_minor.get()).bind(moved.get()).bind(&req.evidence_ref).bind(a.journal_id).bind(Json(&a)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(a.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    if let Some(j) = a.journal_id {
        ledger::post_settlement(
            &mut tx,
            p,
            j,
            &journal(
                a.id,
                Money {
                    currency: plan.money.currency,
                    amount_minor: moved,
                },
                vec![
                    line(from.payable_account_id, Side::Debit, moved),
                    line(to.payable_account_id, Side::Credit, moved),
                ],
            ),
            trace,
        )
        .await?;
    }
    finish(tx, a, false).await
}
pub async fn release(
    pool: &PgPool,
    p: Principal,
    plan_id: Uuid,
    key: &str,
    req: &ReleaseRequest,
    trace: Trace,
) -> Result<(Release, bool), StoreError> {
    if !p.role.can_approve_settlement() {
        return Err(StoreError::Forbidden);
    }
    key_check(key, trace)?;
    if req.component_id.is_nil() || !valid_idempotency_key(&req.evidence_ref) {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(plan_id, req))?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, RELEASE, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let plan: Plan = load(&mut tx, tenant, PLAN, plan_id).await?;
    if !component(&plan, req.component_id)?.kind.payable() {
        return Err(StoreError::StateConflict);
    }
    let rev:i64=sqlx::query_scalar("SELECT coalesce(max(revision),0)+1 FROM kepler_payments.settlement_releases WHERE tenant_id=$1 AND plan_id=$2 AND component_id=$3").bind(tenant).bind(plan_id).bind(req.component_id).fetch_one(&mut *tx).await?;
    let v = Release {
        id: Uuid::new_v4(),
        plan_id,
        request: req.clone(),
        audit: stamp(&mut tx, p, trace).await?,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_releases(tenant_id,id,plan_id,component_id,revision,eligible,evidence_ref,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(tenant).bind(v.id).bind(plan_id).bind(req.component_id).bind(rev).bind(req.eligible).bind(&req.evidence_ref).bind(Json(&v)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(v.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    finish(tx, v, false).await
}
pub async fn prepare(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &BatchRequest,
    trace: Trace,
) -> Result<(Batch, bool), StoreError> {
    operator(p)?;
    key_check(key, trace)?;
    let req = req.canonical();
    let total = req.total().map_err(|_| StoreError::Invalid)?;
    let d = digest(&req)?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, BATCH, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let a = stamp(&mut tx, p, trace).await?;
    for l in &req.lines {
        let plan: Plan = load(&mut tx, tenant, PLAN, l.plan_id).await?;
        let c = component(&plan, l.component_id)?;
        if c.partner_id != Some(req.partner_id)
            || plan.money.currency != req.currency
            || c.due_at.is_none_or(|v| v > a.created_at)
        {
            return Err(StoreError::StateConflict);
        }
        let pos = positions(&mut tx, tenant, l.plan_id).await?;
        let v = pos
            .iter()
            .find(|v| v.component_id == c.id)
            .ok_or(StoreError::NotFound)?;
        if !v.eligible || v.free().map_err(|_| StoreError::Database)? < l.amount_minor.get() {
            return Err(StoreError::StateConflict);
        }
    }
    let b = Batch {
        id: Uuid::new_v4(),
        money: Money {
            currency: req.currency,
            amount_minor: total,
        },
        request: req,
        audit: a,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_batches(tenant_id,id,partner_id,currency,total_minor,disbursement_account_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(tenant).bind(b.id).bind(b.request.partner_id).bind(b.request.currency.code()).bind(total.get()).bind(b.request.disbursement_account_id).bind(Json(&b)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(b.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    for l in &b.request.lines {
        sqlx::query("INSERT INTO kepler_payments.settlement_batch_lines(tenant_id,batch_id,plan_id,component_id,partner_id,currency,amount_minor) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(tenant).bind(b.id).bind(l.plan_id).bind(l.component_id).bind(b.request.partner_id).bind(b.money.currency.code()).bind(l.amount_minor.get()).execute(&mut *tx).await.map_err(ledger::db_error)?;
    }
    finish(tx, b, false).await
}
async fn batch_view(tx: &mut Tx<'_>, tenant: Uuid, id: Uuid) -> Result<BatchView, StoreError> {
    let batch = load(tx, tenant, BATCH, id).await?;
    let events:Vec<BatchEvent>=sqlx::query_scalar::<_,Json<BatchEvent>>("SELECT document FROM kepler_payments.settlement_batch_events WHERE tenant_id=$1 AND batch_id=$2 ORDER BY revision").bind(tenant).bind(id).fetch_all(&mut **tx).await?.into_iter().map(|Json(v)|v).collect();
    let status = events.last().map_or(BatchStatus::Prepared, |e| e.status);
    Ok(BatchView {
        batch,
        status,
        events,
    })
}
pub async fn get_batch(pool: &PgPool, p: Principal, id: Uuid) -> Result<BatchView, StoreError> {
    reader(p)?;
    let mut tx = locked(pool, p).await?;
    let b = batch_view(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(b)
}
pub async fn list_batches(
    pool: &PgPool,
    p: Principal,
    partner: Uuid,
    currency: kepler_payments_domain::Currency,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<BatchView>, StoreError> {
    reader(p)?;
    if partner.is_nil() || !(1..=25).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = locked(pool, p).await?;
    let ids=sqlx::query_scalar::<_,Uuid>("SELECT id FROM kepler_payments.settlement_batches WHERE tenant_id=$1 AND partner_id=$2 AND currency=$3 AND ($4::uuid IS NULL OR id>$4) ORDER BY id LIMIT $5")
        .bind(p.tenant_id).bind(partner).bind(currency.code()).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(batch_view(&mut tx, p.tenant_id, id).await?);
    }
    tx.commit().await?;
    Ok(rows)
}
pub async fn batch_command(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
    key: &str,
    cmd: &BatchCommand,
    trace: Trace,
) -> Result<(BatchEvent, bool), StoreError> {
    match cmd {
        BatchCommand::Approve { .. } | BatchCommand::CancelUnexecuted { .. }
            if p.role.can_approve_settlement() => {}
        BatchCommand::MarkUnknown { .. } | BatchCommand::Confirm { .. }
            if p.role.can_record_settlement() => {}
        _ => return Err(StoreError::Forbidden),
    }
    key_check(key, trace)?;
    let d = digest(&(id, cmd))?;
    let tenant = p.tenant_id;
    let mut tx = locked(pool, p).await?;
    if let Some(v) = replay(&mut tx, tenant, EVENT, key, &d).await? {
        return finish(tx, v, true).await;
    }
    let view = batch_view(&mut tx, tenant, id).await?;
    let next = cmd
        .next(view.status)
        .map_err(|_| StoreError::StateConflict)?;
    let audit = stamp(&mut tx, p, trace).await?;
    let (evidence_ref, source, occurred_at) = match cmd {
        BatchCommand::Approve { evidence_ref } => {
            if p.actor_id == view.batch.audit.actor_id {
                return Err(StoreError::Forbidden);
            }
            for l in &view.batch.request.lines {
                let plan: Plan = load(&mut tx, tenant, PLAN, l.plan_id).await?;
                let c = component(&plan, l.component_id)?;
                if c.due_at.is_none_or(|v| v > audit.created_at)
                    || !positions(&mut tx, tenant, l.plan_id)
                        .await?
                        .iter()
                        .any(|v| v.component_id == c.id && v.eligible)
                {
                    return Err(StoreError::StateConflict);
                }
            }
            (evidence_ref, None, None)
        }
        BatchCommand::MarkUnknown { evidence_ref }
        | BatchCommand::CancelUnexecuted { evidence_ref } => (evidence_ref, None, None),
        BatchCommand::Confirm {
            evidence_source,
            evidence_ref,
            actual,
            occurred_at,
        } => {
            let approved = view
                .events
                .iter()
                .find(|e| e.status == BatchStatus::Approved)
                .ok_or(StoreError::StateConflict)?;
            if *actual != view.batch.money {
                return Err(StoreError::Invalid);
            }
            if *occurred_at < approved.audit.created_at || *occurred_at > audit.created_at {
                return Err(StoreError::StateConflict);
            }
            (
                evidence_ref,
                Some(evidence_source.as_str()),
                Some(*occurred_at),
            )
        }
    };
    let v = BatchEvent {
        id: Uuid::new_v4(),
        batch_id: id,
        revision: view.events.last().map_or(1, |v| v.revision + 1),
        command: cmd.clone(),
        status: next,
        journal_id: (next == BatchStatus::Settled).then(Uuid::new_v4),
        audit,
    };
    sqlx::query("INSERT INTO kepler_payments.settlement_batch_events(tenant_id,id,batch_id,revision,status,evidence_ref,evidence_source,occurred_at,journal_id,document,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
        .bind(tenant).bind(v.id).bind(id).bind(v.revision).bind(next.code()).bind(evidence_ref).bind(source).bind(occurred_at).bind(v.journal_id).bind(Json(&v)).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(v.audit.created_at).execute(&mut *tx).await.map_err(ledger::db_error)?;
    if let Some(j) = v.journal_id {
        let mut debits = BTreeMap::<Uuid, MinorUnits>::new();
        for l in &view.batch.request.lines {
            let plan: Plan = load(&mut tx, tenant, PLAN, l.plan_id).await?;
            let account = component(&plan, l.component_id)?.payable_account_id;
            let total = debits
                .entry(account)
                .or_insert(MinorUnits::new(0).map_err(|_| StoreError::Database)?);
            *total = total
                .checked_add(l.amount_minor)
                .map_err(|_| StoreError::Invalid)?;
        }
        let mut lines: Vec<Line> = debits
            .into_iter()
            .map(|(a, m)| line(a, Side::Debit, m))
            .collect();
        lines.push(line(
            view.batch.request.disbursement_account_id,
            Side::Credit,
            view.batch.money.amount_minor,
        ));
        ledger::post_settlement(
            &mut tx,
            p,
            j,
            &journal(v.id, view.batch.money, lines),
            trace,
        )
        .await?;
    }
    finish(tx, v, false).await
}
/// Immutable operation records are independently retrievable for audit.
pub enum RecordKind {
    Funding,
    Adjustment,
    Release,
}
pub async fn get_record(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
    kind: RecordKind,
) -> Result<serde_json::Value, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let value = match kind {
        RecordKind::Funding => {
            serde_json::to_value(load::<Funding>(&mut tx, p.tenant_id, FUND, id).await?)
        }
        RecordKind::Adjustment => {
            serde_json::to_value(load::<Adjustment>(&mut tx, p.tenant_id, ADJUST, id).await?)
        }
        RecordKind::Release => {
            serde_json::to_value(load::<Release>(&mut tx, p.tenant_id, RELEASE, id).await?)
        }
    }
    .map_err(|_| StoreError::Database)?;
    tx.commit().await?;
    Ok(value)
}
