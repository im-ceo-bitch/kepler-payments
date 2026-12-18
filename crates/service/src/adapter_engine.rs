//! Internal adapter bridge. Not exposed through HTTP and not started by the server.
//! Only reviewed, account-bound adapters may be linked by Block 05.
use crate::{
    auth::Principal,
    db::StoreError,
    lifecycle::{self, Trace},
};
use kepler_payments_domain::lifecycle::{OperationKind, Snapshot};
use kepler_payments_protocol::{
    self as protocol, routing::RoutedInstrument, Environment, Method, Normalized, PaymentAdapter,
    Request,
};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;
const DEADLINE: Duration = Duration::from_secs(30);
fn environment(adapter: &dyn PaymentAdapter) -> Result<(), StoreError> {
    let expected = match std::env::var("KEPLER_ENV").as_deref() {
        Ok("production") => Environment::Live,
        Ok("local" | "test" | "staging") => Environment::Sandbox,
        _ => return Err(StoreError::Forbidden),
    };
    if adapter.route().manifest.environment != expected {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub struct Execution {
    pub principal: Principal,
    pub intent: Uuid,
    pub operation: Uuid,
    pub method: Method,
    /// Required only for initial authorization; never reused for a bound follow-up.
    pub routing_decision_id: Option<Uuid>,
    pub trace: Trace,
}
/// No retries, no fallback, no provider invocation unless commit of the unique claim succeeds.
/// Instrument acquisition is intentionally outside this bridge; it must use provider tokenization.
pub async fn dispatch(
    pool: &PgPool,
    adapter: &dyn PaymentAdapter,
    job: Execution,
    instrument: Option<RoutedInstrument>,
) -> Result<Snapshot, StoreError> {
    environment(adapter)?;
    if !job.principal.role.can_execute_payment()
        || adapter.route().tenant_id != job.principal.tenant_id
    {
        return Err(StoreError::Forbidden);
    }
    let before = lifecycle::get(pool, job.principal, job.intent).await?;
    let instrument = instrument
        .map(|token| token.into_inner(adapter.route().id, job.routing_decision_id))
        .transpose()
        .map_err(|_| StoreError::Invalid)?;
    let request = Request::from_snapshot(
        adapter.route(),
        &before,
        job.method,
        job.trace.correlation_id,
        instrument,
    )
    .map_err(|_| StoreError::Invalid)?;
    if request.identity.operation_id != job.operation
        || (request.identity.kind == OperationKind::Authorize && request.instrument.is_none())
    {
        return Err(StoreError::Invalid);
    }
    let claimed = lifecycle::claim_registered(pool, job, adapter.route()).await?;
    // Compare the claimed operation to the preflight request, before allowing network I/O.
    if claimed.last_operation.as_ref().is_none_or(|op| {
        op.id != request.identity.operation_id
            || op.money != request.identity.money
            || op.kind != request.identity.kind
    }) {
        return Err(StoreError::StateConflict);
    }
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(DEADLINE, adapter.execute(&request)).await;
    let elapsed = started.elapsed().as_millis().min(120000) as i64;
    let obs = result.ok().and_then(Result::ok);
    let fault = obs.as_ref().is_none_or(|o| {
        protocol::normalize(&request.identity, o).is_err()
            || o.status == protocol::ProviderStatus::Unknown
    });
    let outcome = apply(pool, job, &request, obs).await;
    // Operational measurements cannot change financial lifecycle or authorize retries.
    if crate::routing::measure(
        pool,
        job.principal,
        adapter.route(),
        job.operation,
        elapsed,
        fault,
    )
    .await
    .is_err()
    {
        tracing::warn!(operation_id=%job.operation,"routing measurement not recorded");
    }
    outcome
}
/// Reconciliation never invokes execute; an uncertain operation is looked up on the original route.
pub async fn reconcile(
    pool: &PgPool,
    adapter: &dyn PaymentAdapter,
    job: Execution,
) -> Result<Snapshot, StoreError> {
    environment(adapter)?;
    if !job.principal.role.can_execute_payment()
        || adapter.route().tenant_id != job.principal.tenant_id
    {
        return Err(StoreError::Forbidden);
    }
    let s = lifecycle::registered_lookup(
        pool,
        job.principal,
        job.intent,
        job.operation,
        adapter.route(),
        job.method,
        job.trace,
    )
    .await?;
    let req = Request::from_snapshot(
        adapter.route(),
        &s,
        job.method,
        job.trace.correlation_id,
        None,
    )
    .map_err(|_| StoreError::Invalid)?;
    let result = tokio::time::timeout(DEADLINE, adapter.lookup(&req)).await;
    apply(pool, job, &req, result.ok().and_then(Result::ok)).await
}
async fn apply(
    pool: &PgPool,
    job: Execution,
    req: &Request,
    observation: Option<protocol::Observation>,
) -> Result<Snapshot, StoreError> {
    if let Some(Normalized::Evidence(e)) = observation
        .as_ref()
        .and_then(|obs| protocol::normalize(&req.identity, obs).ok())
    {
        // A database failure after remote completion is not a retry permit. The durable claim remains.
        lifecycle::record_evidence(pool, job.principal, job.intent, &e, job.trace).await?;
        return lifecycle::get(pool, job.principal, job.intent).await;
    }
    lifecycle::mark_unknown(pool, job.principal, job.intent, job.operation, job.trace).await
}
