//! Provider capability registry; only the offline operator can register/disable routes.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    lifecycle::Trace,
};
use chrono::{DateTime, Utc};
use kepler_payments_protocol::{Manifest, Method, Route};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;
#[derive(Debug, sqlx::FromRow)]
pub struct RegisteredRoute {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub account_ref: String,
    pub manifest: Json<Manifest>,
    pub created_at: DateTime<Utc>,
    pub disabled_at: Option<DateTime<Utc>>,
}
impl RegisteredRoute {
    pub fn route(&self) -> Route {
        Route {
            id: self.id,
            tenant_id: self.tenant_id,
            account_ref: self.account_ref.clone(),
            manifest: self.manifest.0.clone(),
        }
    }
}
pub use kepler_payments_protocol::ProviderView;
fn view(r: RegisteredRoute) -> ProviderView {
    ProviderView {
        id: r.id,
        manifest: r.manifest.0,
        disabled: r.disabled_at.is_some(),
        created_at: r.created_at,
    }
}
pub async fn register(admin: &PgPool, route: &Route) -> Result<(), StoreError> {
    route.validate().map_err(|_| StoreError::Invalid)?;
    let n=sqlx::query("INSERT INTO kepler_payments.provider_routes(tenant_id,id,account_ref,manifest) SELECT id,$2,$3,$4 FROM kepler_payments.tenants WHERE id=$1 AND enabled ON CONFLICT DO NOTHING").bind(route.tenant_id).bind(route.id).bind(&route.account_ref).bind(Json(&route.manifest)).execute(admin).await?.rows_affected();
    if n != 1 {
        return Err(StoreError::Conflict);
    }
    Ok(())
}
pub async fn disable(admin: &PgPool, tenant: Uuid, id: Uuid) -> Result<(), StoreError> {
    let mut tx = admin.begin().await?;
    route_lock(&mut tx, tenant, id).await?;
    let n=sqlx::query("UPDATE kepler_payments.provider_routes SET disabled_at=clock_timestamp() WHERE tenant_id=$1 AND id=$2 AND disabled_at IS NULL").bind(tenant).bind(id).execute(&mut *tx).await?.rows_affected();
    if n != 1 {
        return Err(StoreError::Conflict);
    }
    tx.commit().await?;
    Ok(())
}
pub(crate) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<RegisteredRoute, StoreError> {
    let r=sqlx::query_as::<_,RegisteredRoute>("SELECT id,tenant_id,account_ref,manifest,created_at,disabled_at FROM kepler_payments.provider_routes WHERE tenant_id=$1 AND id=$2").bind(tenant).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    r.route().validate().map_err(|_| StoreError::Database)?;
    Ok(r)
}
pub async fn list(
    pool: &PgPool,
    p: Principal,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<ProviderView>, StoreError> {
    if !p.role.can_read_lifecycle() {
        return Err(StoreError::Forbidden);
    }
    if !(1..=2).contains(&limit) {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    let rows=sqlx::query_as::<_,RegisteredRoute>("SELECT id,tenant_id,account_ref,manifest,created_at,disabled_at FROM kepler_payments.provider_routes WHERE tenant_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT $3").bind(p.tenant_id).bind(after).bind(limit).fetch_all(&mut *tx).await?;
    for row in &rows {
        row.route().validate().map_err(|_| StoreError::Database)?;
    }
    tx.commit().await?;
    Ok(rows.into_iter().map(view).collect())
}
pub(crate) async fn bind(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    intent: Uuid,
    route: Uuid,
    method: Method,
    trace: Trace,
    decision: Option<Uuid>,
) -> Result<(), StoreError> {
    let method = serde_json::to_value(method).map_err(|_| StoreError::Invalid)?;
    let method = method.as_str().ok_or(StoreError::Invalid)?;
    let prior:Option<(Uuid,String)>=sqlx::query_as("SELECT route_id,method FROM kepler_payments.provider_intent_bindings WHERE tenant_id=$1 AND intent_id=$2").bind(p.tenant_id).bind(intent).fetch_optional(&mut **tx).await?;
    if let Some((r, m)) = prior {
        return if r == route && m == method {
            Ok(())
        } else {
            Err(StoreError::StateConflict)
        };
    }
    if decision.is_none() {
        return Err(StoreError::StateConflict);
    }
    sqlx::query("INSERT INTO kepler_payments.provider_intent_bindings(tenant_id,intent_id,route_id,method,actor_id,correlation_id,request_id,routing_decision_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8)").bind(p.tenant_id).bind(intent).bind(route).bind(method).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(decision).execute(&mut **tx).await?;
    Ok(())
}

pub(crate) async fn route_lock(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 31004))")
        .bind(format!("{tenant}:{id}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Offline executor uses the tenant-scoped registry, never a caller-substituted manifest.
pub async fn get_for_executor(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
) -> Result<RegisteredRoute, StoreError> {
    if !p.role.can_execute_payment() {
        return Err(StoreError::Forbidden);
    }
    let mut tx = db::scoped(pool, p).await?;
    let registered = load(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(registered)
}

/// Called under the intent lock before a follow-up lifecycle command is appended.
/// A draft/unbound authorization still chooses its first route at dispatch time.
pub(crate) async fn validate_bound_command(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    snapshot: &kepler_payments_domain::lifecycle::Snapshot,
    trace: Trace,
) -> Result<(), StoreError> {
    let binding: Option<(Uuid,String)> = sqlx::query_as(
        "SELECT route_id,method FROM kepler_payments.provider_intent_bindings WHERE tenant_id=$1 AND intent_id=$2"
    ).bind(p.tenant_id).bind(snapshot.intent_id).fetch_optional(&mut **tx).await?;
    let Some((route_id, method)) = binding else {
        return Ok(());
    };
    route_lock(tx, p.tenant_id, route_id).await?;
    let registered = load(tx, p.tenant_id, route_id).await?;
    if registered.disabled_at.is_some() {
        return Err(StoreError::StateConflict);
    }
    let method: Method = serde_json::from_value(serde_json::Value::String(method))
        .map_err(|_| StoreError::Database)?;
    kepler_payments_protocol::Request::from_snapshot(
        &registered.route(),
        snapshot,
        method,
        trace.correlation_id,
        None,
    )
    .map_err(|_| StoreError::Invalid)?;
    Ok(())
}
