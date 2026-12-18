//! Durable outbox delivery and provider recovery. No path in this module invokes execute().
use crate::{
    adapter_engine::{self, Execution},
    auth::Principal,
    db::{self, StoreError},
    lifecycle::{self, Trace},
};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{lifecycle::Phase, Role};
use kepler_payments_protocol::{Method, PaymentAdapter, VerifiedEvent};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Delivery {
    pub tenant_id: Uuid,
    pub id: Uuid,
    pub lease_id: Uuid,
    pub lease_until: DateTime<Utc>,
    pub attempts: i64,
    pub correlation_id: Uuid,
    pub event_type: String,
    pub resource_id: Uuid,
    pub payload: serde_json::Value,
    pub created_at: DateTime<Utc>,
}
fn consumer(p: Principal) -> Result<(), StoreError> {
    if p.role != Role::EventConsumer {
        return Err(StoreError::Forbidden);
    }
    Ok(())
}
/// One lease per call; concurrent consumers skip locked rows. A lost response is
/// recoverable by expiry, never by deleting the event. Stable id is the dedup key.
pub async fn claim(
    pool: &PgPool,
    p: Principal,
) -> Result<Option<kepler_payments_protocol::outbox::Delivery>, StoreError> {
    consumer(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let result = sqlx::query_as::<_, Delivery>(
        "WITH candidate AS (
           SELECT event_id FROM kepler_payments.outbox_delivery
           WHERE tenant_id=$1 AND delivered_at IS NULL AND available_at<=clock_timestamp()
             AND (lease_until IS NULL OR lease_until<=clock_timestamp())
           ORDER BY available_at,event_id LIMIT 1 FOR UPDATE SKIP LOCKED
         ), leased AS (
           UPDATE kepler_payments.outbox_delivery d
           SET lease_id=$2,lease_actor=$3,lease_until=clock_timestamp()+interval '60 seconds',attempts=attempts+1
           FROM candidate c WHERE d.tenant_id=$1 AND d.event_id=c.event_id
           RETURNING d.*
         ) SELECT e.tenant_id,e.id,l.lease_id,l.lease_until,l.attempts,e.correlation_id,e.event_type,e.resource_id,e.payload,e.created_at
           FROM leased l JOIN kepler_payments.outbox_events e ON e.tenant_id=l.tenant_id AND e.id=l.event_id",
    ).bind(p.tenant_id).bind(Uuid::new_v4()).bind(p.actor_id).fetch_optional(&mut *tx).await?;
    let result = result
        .map(|row| {
            let value = serde_json::to_value(row).map_err(|_| StoreError::Database)?;
            let delivery: kepler_payments_protocol::outbox::Delivery =
                serde_json::from_value(value).map_err(|_| StoreError::Database)?;
            delivery
                .validate(p.tenant_id)
                .map_err(|_| StoreError::Database)?;
            Ok::<_, StoreError>(delivery)
        })
        .transpose()?;
    tx.commit().await?;
    Ok(result)
}
#[derive(sqlx::FromRow)]
struct LeaseState {
    lease_id: Option<Uuid>,
    lease_actor: Option<Uuid>,
    lease_until: Option<DateTime<Utc>>,
    delivered_at: Option<DateTime<Utc>>,
}
/// Lease token plus actor fences old workers. A replay of the same accepted ACK
/// or retry is idempotent until that retry is leased again.
pub async fn finish(
    pool: &PgPool,
    p: Principal,
    event: Uuid,
    lease: Uuid,
    acknowledge: bool,
) -> Result<(), StoreError> {
    consumer(p)?;
    if event.is_nil() || lease.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    let row: Option<LeaseState> =
        sqlx::query_as("SELECT lease_id,lease_actor,lease_until,delivered_at FROM kepler_payments.outbox_delivery WHERE tenant_id=$1 AND event_id=$2 FOR UPDATE")
        .bind(p.tenant_id).bind(event).fetch_optional(&mut *tx).await?;
    let LeaseState {
        lease_id: id,
        lease_actor: actor,
        lease_until: until,
        delivered_at: done,
    } = row.ok_or(StoreError::NotFound)?;
    if id != Some(lease) || actor != Some(p.actor_id) {
        return Err(StoreError::StateConflict);
    }
    if until.is_none() {
        if acknowledge != done.is_some() {
            return Err(StoreError::StateConflict);
        }
    } else {
        let n = if acknowledge {
            sqlx::query("UPDATE kepler_payments.outbox_delivery SET delivered_at=clock_timestamp(),lease_until=NULL WHERE tenant_id=$1 AND event_id=$2 AND lease_until>clock_timestamp()")
            .bind(p.tenant_id).bind(event).execute(&mut *tx).await?.rows_affected()
        } else {
            sqlx::query("UPDATE kepler_payments.outbox_delivery SET lease_until=NULL,available_at=clock_timestamp()+LEAST(3600,5*(1::bigint<<LEAST(attempts,10)::int))*interval '1 second' WHERE tenant_id=$1 AND event_id=$2 AND lease_until>clock_timestamp()")
            .bind(p.tenant_id).bind(event).execute(&mut *tx).await?.rows_affected()
        };
        if n != 1 {
            return Err(StoreError::StateConflict);
        }
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Receipt {
    pub duplicate: bool,
    pub matched: bool,
}
/// Only a cryptographically verified adapter event is accepted. No raw body,
/// signature, card data, or provider state is stored. Unmatched events are audit
/// evidence; they cannot create a payment or alter any financial state.
pub async fn receive(
    pool: &PgPool,
    p: Principal,
    adapter: &dyn PaymentAdapter,
    raw: &[u8],
    headers: &[(&str, &[u8])],
    correlation: Uuid,
) -> Result<Receipt, StoreError> {
    if !p.role.can_execute_payment() || adapter.route().tenant_id != p.tenant_id {
        return Err(StoreError::Forbidden);
    }
    // Reject a sandbox adapter in a live process, even if a caller links it.
    let expected = if crate::config::production().map_err(|_| StoreError::Forbidden)? {
        kepler_payments_protocol::Environment::Live
    } else {
        kepler_payments_protocol::Environment::Sandbox
    };
    if adapter.route().manifest.environment != expected || raw.len() > 256 * 1024 {
        return Err(StoreError::Forbidden);
    }
    let verified = adapter
        .verify_webhook(raw, headers)
        .await
        .map_err(|_| StoreError::Forbidden)?;
    persist_verified(
        pool,
        p,
        adapter,
        &verified,
        correlation,
        Sha256::digest(raw).into(),
    )
    .await
}
async fn persist_verified(
    pool: &PgPool,
    p: Principal,
    adapter: &dyn PaymentAdapter,
    e: &VerifiedEvent,
    correlation: Uuid,
    hash: [u8; 32],
) -> Result<Receipt, StoreError> {
    if e.route_id != adapter.route().id
        || e.intent_id.is_nil()
        || e.operation_id.is_nil()
        || correlation.is_nil()
        || !kepler_payments_domain::lifecycle::valid_reference(&e.provider_event_ref)
    {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    if crate::providers::load(&mut tx, p.tenant_id, e.route_id)
        .await?
        .route()
        != *adapter.route()
    {
        return Err(StoreError::Forbidden);
    }
    let matched:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.payment_lifecycle_events l JOIN kepler_payments.provider_intent_bindings b ON b.tenant_id=l.tenant_id AND b.intent_id=l.intent_id WHERE l.tenant_id=$1 AND l.intent_id=$2 AND l.operation_id=$3 AND l.event_type='dispatch_claimed' AND b.route_id=$4)")
        .bind(p.tenant_id).bind(e.intent_id).bind(e.operation_id).bind(e.route_id).fetch_one(&mut *tx).await?;
    let n=sqlx::query("INSERT INTO kepler_payments.webhook_events(tenant_id,route_id,provider_event_ref,operation_id,intent_id,occurred_at,correlation_id,actor_id,event_hash,matched) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING")
        .bind(p.tenant_id).bind(e.route_id).bind(&e.provider_event_ref).bind(e.operation_id).bind(e.intent_id).bind(e.occurred_at).bind(correlation).bind(p.actor_id).bind(&hash[..]).bind(matched).execute(&mut *tx).await?.rows_affected();
    if n == 0 {
        let (old_hash,old_matched):(Vec<u8>,bool)=sqlx::query_as("SELECT event_hash,matched FROM kepler_payments.webhook_events WHERE tenant_id=$1 AND route_id=$2 AND provider_event_ref=$3")
            .bind(p.tenant_id).bind(e.route_id).bind(&e.provider_event_ref).fetch_one(&mut *tx).await?;
        if old_hash.as_slice() != &hash[..] {
            return Err(StoreError::Conflict);
        }
        tx.commit().await?;
        return Ok(Receipt {
            duplicate: true,
            matched: old_matched,
        });
    }
    if matched {
        // A callback is a hint, not success. No new claim or write to the provider.
        sqlx::query("UPDATE kepler_payments.reconciliation_jobs SET available_at=LEAST(available_at,clock_timestamp()) WHERE tenant_id=$1 AND route_id=$2 AND intent_id=$3 AND completed_at IS NULL")
            .bind(p.tenant_id).bind(e.route_id).bind(e.intent_id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Receipt {
        duplicate: false,
        matched,
    })
}

#[derive(sqlx::FromRow)]
struct RecoveryJob {
    intent_id: Uuid,
    operation_id: Uuid,
    lease_id: Uuid,
    method: String,
}
/// Poll a single persisted claim. Takes no instrument and only invokes lookup.
pub async fn recover_one(
    pool: &PgPool,
    p: Principal,
    adapter: &dyn PaymentAdapter,
) -> Result<bool, StoreError> {
    if !p.role.can_execute_payment() || adapter.route().tenant_id != p.tenant_id {
        return Err(StoreError::Forbidden);
    }
    let expected = if crate::config::production().map_err(|_| StoreError::Forbidden)? {
        kepler_payments_protocol::Environment::Live
    } else {
        kepler_payments_protocol::Environment::Sandbox
    };
    if adapter.route().manifest.environment != expected {
        return Err(StoreError::Forbidden);
    }
    let mut tx = db::scoped(pool, p).await?;
    if crate::providers::load(&mut tx, p.tenant_id, adapter.route().id)
        .await?
        .route()
        != *adapter.route()
    {
        return Err(StoreError::Forbidden);
    }
    let job=sqlx::query_as::<_,RecoveryJob>(
        "WITH candidate AS (
          SELECT operation_id FROM kepler_payments.reconciliation_jobs WHERE tenant_id=$1 AND route_id=$2
            AND completed_at IS NULL AND available_at<=clock_timestamp() AND (lease_until IS NULL OR lease_until<=clock_timestamp())
          ORDER BY available_at,operation_id LIMIT 1 FOR UPDATE SKIP LOCKED
         ), leased AS (
          UPDATE kepler_payments.reconciliation_jobs j SET lease_id=$3,lease_until=clock_timestamp()+interval '90 seconds',attempts=attempts+1
          FROM candidate c WHERE j.tenant_id=$1 AND j.operation_id=c.operation_id RETURNING j.*
         ) SELECT j.intent_id,j.operation_id,j.lease_id,b.method FROM leased j JOIN kepler_payments.provider_intent_bindings b ON b.tenant_id=j.tenant_id AND b.intent_id=j.intent_id AND b.route_id=j.route_id"
    ).bind(p.tenant_id).bind(adapter.route().id).bind(Uuid::new_v4()).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let Some(job) = job else { return Ok(false) };
    let method: Method = serde_json::from_value(serde_json::Value::String(job.method))
        .map_err(|_| StoreError::Database)?;
    let current = lifecycle::get(pool, p, job.intent_id).await?;
    let active = |s: &kepler_payments_domain::lifecycle::Snapshot| {
        s.last_operation.as_ref().is_some_and(|o| {
            o.id == job.operation_id
                && matches!(
                    o.phase,
                    Phase::InFlight | Phase::Unknown | Phase::RequiresAction
                )
        })
    };
    if active(&current) {
        // Transport errors and races cannot authorize a retry of execute.
        if adapter_engine::reconcile(
            pool,
            adapter,
            Execution {
                principal: p,
                intent: job.intent_id,
                operation: job.operation_id,
                method,
                routing_decision_id: None,
                trace: Trace {
                    correlation_id: job.operation_id,
                    request_id: Uuid::new_v4(),
                },
            },
        )
        .await
        .is_err()
        {
            tracing::warn!(operation_id=%job.operation_id,"reconciliation remains pending");
        }
    }
    let done = !active(&lifecycle::get(pool, p, job.intent_id).await?);
    let mut tx = db::scoped(pool, p).await?;
    sqlx::query("UPDATE kepler_payments.reconciliation_jobs SET lease_id=NULL,lease_until=NULL,completed_at=CASE WHEN $4 THEN clock_timestamp() ELSE NULL END,available_at=clock_timestamp()+LEAST(3600,5*(1::bigint<<LEAST(attempts,10)::int))*interval '1 second' WHERE tenant_id=$1 AND operation_id=$2 AND lease_id=$3 AND lease_until>clock_timestamp()")
        .bind(p.tenant_id).bind(job.operation_id).bind(job.lease_id).bind(done).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}
