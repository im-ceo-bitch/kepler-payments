//! Database-backed routing decisions. A decision is not a dispatch permit;
//! claim_registered revalidates it under the same locks as the immutable binding.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::{self, Trace},
    providers,
};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{
    lifecycle::{OperationKind, Phase, Snapshot},
    valid_idempotency_key, Money,
};
use kepler_payments_protocol::{
    routing::{self as model, *},
    Action, Environment, Method, Route,
};
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;

fn environment() -> Result<Environment, StoreError> {
    Ok(
        if crate::config::production().map_err(|_| StoreError::Forbidden)? {
            Environment::Live
        } else {
            Environment::Sandbox
        },
    )
}
fn method_name(method: Method) -> Result<String, StoreError> {
    serde_json::to_value(method)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or(StoreError::Invalid)
}
/// Offline operator only: each publication creates a new immutable revision.
pub async fn publish_policy(
    admin: &PgPool,
    tenant: Uuid,
    route: Uuid,
    policy: &Policy,
) -> Result<PolicyVersion, StoreError> {
    policy.validate().map_err(|_| StoreError::Invalid)?;
    let mut tx = admin.begin().await?;
    providers::route_lock(&mut tx, tenant, route).await?;
    let r = providers::load(&mut tx, tenant, route).await?;
    if policy.enabled {
        if r.disabled_at.is_some() {
            return Err(StoreError::StateConflict);
        }
        for amount_minor in [policy.minimum, policy.maximum] {
            for action in [Action::Authorize, Action::Capture, Action::Cancel] {
                r.manifest
                    .require(
                        action,
                        policy.method,
                        Money {
                            amount_minor,
                            currency: policy.currency,
                        },
                        false,
                        true,
                    )
                    .map_err(|_| StoreError::Invalid)?;
            }
        }
    }
    let method = method_name(policy.method)?;
    let id = Uuid::new_v4();
    let revision: i64=sqlx::query_scalar("INSERT INTO kepler_payments.routing_policies(tenant_id,id,route_id,country,method,currency,revision,policy) SELECT $1,$2,$3,$4,$5,$6,coalesce(max(revision),0)+1,$7 FROM kepler_payments.routing_policies WHERE tenant_id=$1 AND route_id=$3 AND country=$4 AND method=$5 AND currency=$6 RETURNING revision")
        .bind(tenant).bind(id).bind(route).bind(&policy.country).bind(method).bind(policy.currency.code()).bind(Json(policy)).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(PolicyVersion {
        id,
        revision,
        policy: policy.clone(),
    })
}
/// Trusted operator/monitor report. An absent or expired report fails closed.
/// Reports do not claim actual provider connectivity until independently observed.
pub async fn report_health(
    admin: &PgPool,
    tenant: Uuid,
    route: Uuid,
    health: &HealthReport,
) -> Result<HealthVersion, StoreError> {
    health.validate().map_err(|_| StoreError::Invalid)?;
    let mut tx = admin.begin().await?;
    providers::route_lock(&mut tx, tenant, route).await?;
    providers::load(&mut tx, tenant, route).await?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    let expires_at = now + chrono::Duration::seconds(i64::from(health.ttl_seconds));
    let id = Uuid::new_v4();
    let revision:i64=sqlx::query_scalar("INSERT INTO kepler_payments.routing_health(tenant_id,id,route_id,revision,health,observed_at,expires_at) SELECT $1,$2,$3,coalesce(max(revision),0)+1,$4,$5,$6 FROM kepler_payments.routing_health WHERE tenant_id=$1 AND route_id=$3 RETURNING revision")
        .bind(tenant).bind(id).bind(route).bind(Json(health)).bind(now).bind(expires_at).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(HealthVersion {
        id,
        revision,
        observed_at: now,
        expires_at,
        health: health.clone(),
    })
}
async fn stats(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    route: Uuid,
    now: DateTime<Utc>,
) -> Result<Statistics, StoreError> {
    let (authorizations,confirmed):(i64,i64)=sqlx::query_as(
        "WITH recent AS (SELECT operation_id FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND provider_route=$2 AND event_type='dispatch_claimed' AND snapshot#>>'{last_operation,kind}'='authorize' AND created_at BETWEEN $3::timestamptz-interval '7 days' AND $3::timestamptz ORDER BY created_at DESC,id DESC LIMIT 1000)
        SELECT count(*),count(*) FILTER(WHERE EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events e WHERE e.tenant_id=$1 AND e.operation_id=recent.operation_id AND e.event_type='provider_evidence' AND e.snapshot#>>'{last_operation,phase}'='succeeded')) FROM recent")
        .bind(tenant).bind(route.to_string()).bind(now).fetch_one(&mut **tx).await?;
    let (mean_latency_ms,circuit_open):(Option<i64>,bool)=sqlx::query_as(
        "WITH recent AS (SELECT latency_ms,fault,observed_at,operation_id FROM kepler_payments.routing_attempt_measurements WHERE tenant_id=$1 AND route_id=$2 AND observed_at BETWEEN $3::timestamptz-interval '7 days' AND $3::timestamptz ORDER BY observed_at DESC,operation_id DESC LIMIT 100), last_three AS (SELECT fault FROM recent WHERE observed_at>=$3::timestamptz-interval '5 minutes' ORDER BY observed_at DESC,operation_id DESC LIMIT 3)
        SELECT (sum(latency_ms)::bigint/nullif(count(*),0)),(SELECT count(*)=3 AND coalesce(bool_and(fault),false) FROM last_three) FROM recent")
        .bind(tenant).bind(route).bind(now).fetch_one(&mut **tx).await?;
    Ok(Statistics {
        authorizations,
        confirmed,
        mean_latency_ms,
        circuit_open,
    })
}
#[derive(Clone, Copy)]
struct EvaluationContext<'a> {
    tenant: Uuid,
    request: &'a PlanRequest,
    money: Money,
    environment: Environment,
    now: DateTime<Utc>,
}
async fn candidate(
    tx: &mut Transaction<'_, Postgres>,
    r: &providers::RegisteredRoute,
    ctx: EvaluationContext<'_>,
) -> Result<Candidate, StoreError> {
    let method = method_name(ctx.request.method)?;
    let policy:Option<(Uuid,i64,Json<Policy>)>=sqlx::query_as("SELECT id,revision,policy FROM kepler_payments.routing_policies WHERE tenant_id=$1 AND route_id=$2 AND country=$3 AND method=$4 AND currency=$5 ORDER BY revision DESC LIMIT 1")
        .bind(ctx.tenant).bind(r.id).bind(&ctx.request.country).bind(method).bind(ctx.money.currency.code()).fetch_optional(&mut **tx).await?;
    let policy = policy.map(|(id, revision, Json(policy))| PolicyVersion {
        id,
        revision,
        policy,
    });
    type HealthRow = (Uuid, i64, DateTime<Utc>, DateTime<Utc>, Json<HealthReport>);
    let health:Option<HealthRow>=sqlx::query_as("SELECT id,revision,observed_at,expires_at,health FROM kepler_payments.routing_health WHERE tenant_id=$1 AND route_id=$2 ORDER BY revision DESC LIMIT 1")
        .bind(ctx.tenant).bind(r.id).fetch_optional(&mut **tx).await?;
    let health =
        health.map(
            |(id, revision, observed_at, expires_at, Json(health))| HealthVersion {
                id,
                revision,
                observed_at,
                expires_at,
                health,
            },
        );
    let statistics = stats(tx, ctx.tenant, r.id, ctx.now).await?;
    model::evaluate(Evaluation {
        route: &r.route(),
        disabled: r.disabled_at.is_some(),
        request: ctx.request,
        money: ctx.money,
        environment: ctx.environment,
        now: ctx.now,
        policy,
        health,
        statistics,
    })
    .map_err(|_| StoreError::Database)
}
/// Durable initial authorization decision. Payment inputs are derived from stored intent;
/// operator supplies verified country/method/risk constraints before provider tokenization.
pub async fn plan(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    key: &str,
    request: &PlanRequest,
    trace: Trace,
) -> Result<(Decision, bool), StoreError> {
    if !p.role.can_command_payment() {
        return Err(StoreError::Forbidden);
    }
    if !valid_idempotency_key(key)
        || intent.is_nil()
        || trace.correlation_id.is_nil()
        || trace.request_id.is_nil()
    {
        return Err(StoreError::Invalid);
    }
    request.validate().map_err(|_| StoreError::Invalid)?;
    let hash: [u8; 32] =
        Sha256::digest(serde_json::to_vec(request).map_err(|_| StoreError::Invalid)?).into();
    let mut tx = db::scoped(pool, p).await?;
    lifecycle::lock(&mut tx, p.tenant_id, intent).await?;
    // Idempotency replay remains valid even when the intent has since progressed.
    if let Some((prior,Json(value)))=sqlx::query_as::<_,(Vec<u8>,Json<Decision>)>("SELECT request_hash,decision FROM kepler_payments.routing_decisions WHERE tenant_id=$1 AND intent_id=$2 AND idempotency_key=$3")
        .bind(p.tenant_id).bind(intent).bind(key).fetch_optional(&mut *tx).await?{
        if prior.as_slice()!=hash.as_slice(){return Err(StoreError::Conflict)}
        tx.commit().await?;
        return Ok((value,true));
    }
    let s = lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let op = s
        .last_operation
        .as_ref()
        .filter(|o| {
            o.kind == OperationKind::Authorize
                && o.phase == Phase::Queued
                && o.provider_route.is_none()
        })
        .ok_or(StoreError::StateConflict)?;
    let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.provider_intent_bindings WHERE tenant_id=$1 AND intent_id=$2)").bind(p.tenant_id).bind(intent).fetch_one(&mut *tx).await?;
    if bound {
        return Err(StoreError::StateConflict);
    }
    let previous:Option<(i64,Json<PlanRequest>)>=sqlx::query_as("SELECT revision,request FROM kepler_payments.routing_decisions WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 ORDER BY revision DESC LIMIT 1")
        .bind(p.tenant_id).bind(intent).bind(op.id).fetch_optional(&mut *tx).await?;
    let revision = if let Some((r, Json(prior))) = previous {
        if !request.same_context(&prior) {
            return Err(StoreError::StateConflict);
        }
        r.checked_add(1).ok_or(StoreError::Database)?
    } else {
        1
    };
    let env = environment()?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    // Fetch all tenant routes up to an explicit bound; never silently truncate an eligible route.
    let routes=sqlx::query_as::<_,providers::RegisteredRoute>("SELECT id,tenant_id,account_ref,manifest,created_at,disabled_at FROM kepler_payments.provider_routes WHERE tenant_id=$1 ORDER BY id LIMIT 129")
        .bind(p.tenant_id).fetch_all(&mut *tx).await?;
    if routes.len() > MAX_ROUTES {
        return Err(StoreError::StateConflict);
    }
    let ctx = EvaluationContext {
        tenant: p.tenant_id,
        request,
        money: op.money,
        environment: env,
        now,
    };
    let mut candidates = Vec::with_capacity(routes.len());
    for r in &routes {
        candidates.push(candidate(&mut tx, r, ctx).await?)
    }
    let selected_route_id = model::select(&candidates);
    let decision = Decision {
        id: Uuid::new_v4(),
        intent_id: intent,
        operation_id: op.id,
        revision,
        request: request.clone(),
        money: op.money,
        environment: env,
        created_at: now,
        selected_route_id,
        candidates,
    };
    sqlx::query("INSERT INTO kepler_payments.routing_decisions(tenant_id,id,intent_id,operation_id,revision,idempotency_key,request_hash,request,decision,selected_route_id,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
        .bind(p.tenant_id).bind(decision.id).bind(intent).bind(op.id).bind(revision).bind(key).bind(hash.as_slice()).bind(Json(request)).bind(Json(&decision)).bind(selected_route_id).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((decision, false))
}
pub async fn history(
    pool: &PgPool,
    p: Principal,
    intent: Uuid,
    after: i64,
    limit: i64,
) -> Result<Vec<Decision>, StoreError> {
    if !p.role.can_read_lifecycle() {
        return Err(StoreError::Forbidden);
    }
    if after < 0 || !(1..=5).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    lifecycle::load(&mut tx, p.tenant_id, intent).await?;
    let rows=sqlx::query_scalar::<_,Json<Decision>>("SELECT decision FROM kepler_payments.routing_decisions WHERE tenant_id=$1 AND intent_id=$2 AND revision>$3 ORDER BY revision LIMIT $4").bind(p.tenant_id).bind(intent).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|Json(d)| d).collect())
}
/// Called under lifecycle intent lock AND registered route lock. Revalidation is
/// atomic with binding/unique dispatch claim; no provider request can precede it.
pub(crate) async fn verify_claim(
    tx: &mut Transaction<'_, Postgres>,
    job: crate::adapter_engine::Execution,
    r: &providers::RegisteredRoute,
    s: &Snapshot,
) -> Result<Uuid, StoreError> {
    let id = job.routing_decision_id.ok_or(StoreError::StateConflict)?;
    let Json(d)=sqlx::query_scalar::<_,Json<Decision>>("SELECT decision FROM kepler_payments.routing_decisions WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 ORDER BY revision DESC LIMIT 1")
        .bind(job.principal.tenant_id).bind(job.intent).bind(job.operation).fetch_optional(&mut **tx).await?.ok_or(StoreError::StateConflict)?;
    let env = environment()?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await?;
    let money = s
        .last_operation
        .as_ref()
        .ok_or(StoreError::StateConflict)?
        .money;
    if d.id != id
        || d.selected_route_id != Some(r.id)
        || d.request.method != job.method
        || d.money != money
        || d.environment != env
        || now < d.created_at
        || now - d.created_at > chrono::Duration::minutes(5)
    {
        return Err(StoreError::StateConflict);
    }
    let current = candidate(
        tx,
        r,
        EvaluationContext {
            tenant: job.principal.tenant_id,
            request: &d.request,
            money,
            environment: env,
            now,
        },
    )
    .await?;
    let original_policy = d
        .candidates
        .iter()
        .find(|c| c.route_id == r.id)
        .and_then(|c| c.policy.as_ref())
        .map(|p| p.id);
    if current.rejection.is_some()
        || current.score.is_none()
        || original_policy.is_none()
        || original_policy != current.policy.as_ref().map(|p| p.id)
    {
        return Err(StoreError::StateConflict);
    }
    Ok(id)
}
/// Best-effort telemetry after the real adapter call; never a source of funds/evidence.
pub(crate) async fn measure(
    pool: &PgPool,
    p: Principal,
    route: &Route,
    operation: Uuid,
    latency_ms: i64,
    fault: bool,
) -> Result<(), StoreError> {
    if !p.role.can_execute_payment() || route.tenant_id != p.tenant_id {
        return Err(StoreError::Forbidden);
    }
    let mut tx = db::scoped(pool, p).await?;
    providers::route_lock(&mut tx, p.tenant_id, route.id).await?;
    sqlx::query("INSERT INTO kepler_payments.routing_attempt_measurements(tenant_id,operation_id,route_id,latency_ms,fault) SELECT tenant_id,operation_id,route_id,$4,$5 FROM kepler_payments.reconciliation_jobs WHERE tenant_id=$1 AND operation_id=$2 AND route_id=$3 ON CONFLICT DO NOTHING")
        .bind(p.tenant_id).bind(operation).bind(route.id).bind(latency_ms.clamp(0,120000)).bind(fault).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Read-only checkout preview. Uses the same evaluation and safety gates as `plan`.
/// The result is not a route reservation and must never be used as a dispatch permit.
pub(crate) async fn checkout_methods(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    request: &kepler_payments_protocol::checkout::CreateSession,
    money: Money,
    now: DateTime<Utc>,
) -> Result<Vec<Method>, StoreError> {
    let env = environment()?;
    let routes = sqlx::query_as::<_, providers::RegisteredRoute>("SELECT id,tenant_id,account_ref,manifest,created_at,disabled_at FROM kepler_payments.provider_routes WHERE tenant_id=$1 ORDER BY id LIMIT 129")
        .bind(tenant).fetch_all(&mut **tx).await?;
    if routes.len() > MAX_ROUTES {
        return Err(StoreError::StateConflict);
    }
    let mut available = Vec::new();
    for method in [
        Method::Card,
        Method::Uzcard,
        Method::Humo,
        Method::ApplePay,
        Method::GooglePay,
        Method::BankTransfer,
    ] {
        let plan = PlanRequest {
            country: request.country.clone(),
            method,
            require_partial_capture: request.require_partial_capture,
            max_risk_bps: request.max_risk_bps,
            exclude_routes: Vec::new(),
        };
        let context = EvaluationContext {
            tenant,
            request: &plan,
            money,
            environment: env,
            now,
        };
        for route in &routes {
            if route.disabled_at.is_some()
                || route.manifest.environment != env
                || route
                    .manifest
                    .require(Action::Authorize, method, money, false, true)
                    .is_err()
            {
                continue;
            }
            if candidate(tx, route, context).await?.rejection.is_none() {
                available.push(method);
                break;
            }
        }
    }
    Ok(available)
}
