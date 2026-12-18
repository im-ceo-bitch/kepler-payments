use crate::auth::Principal;
use chrono::{DateTime, Utc};
use kepler_payments_domain::{CreateIntent, Currency, Intent, IntentStatus, MinorUnits, Money};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
const OP: &str = "payment_intents.create.v1";
const EVENT: &str = "payment_intent.draft_created.v1";
#[derive(Debug)]
pub enum StoreError {
    Database,
    Conflict,
    StateConflict,
    NotFound,
    Invalid,
    Forbidden,
}
impl From<sqlx::Error> for StoreError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}
#[derive(sqlx::FromRow)]
struct IntentRow {
    id: Uuid,
    booking_id: Uuid,
    amount_minor: i64,
    currency: String,
    status: String,
    created_at: DateTime<Utc>,
}
impl TryFrom<IntentRow> for Intent {
    type Error = StoreError;
    fn try_from(row: IntentRow) -> Result<Self, Self::Error> {
        let currency: Currency =
            serde_json::from_value(json!(row.currency)).map_err(|_| StoreError::Database)?;
        if row.status != "draft" || row.amount_minor <= 0 {
            return Err(StoreError::Database);
        }
        Ok(Self {
            id: row.id,
            booking_id: row.booking_id,
            money: Money {
                currency,
                amount_minor: MinorUnits::new(row.amount_minor)
                    .map_err(|_| StoreError::Database)?,
            },
            status: IntentStatus::Draft,
            created_at: row.created_at,
        })
    }
}

/// Reject privileged or table-owner-equivalent runtime accounts.
pub async fn verify_runtime(pool: &PgPool) -> anyhow::Result<()> {
    let safe: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM pg_roles WHERE pg_has_role(current_user,oid,'MEMBER') AND (rolsuper OR rolbypassrls OR rolcreaterole OR rolcreatedb OR rolreplication OR rolname IN ('pg_read_all_data','pg_write_all_data','pg_execute_server_program','pg_read_server_files','pg_write_server_files')))")
        .fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify runtime database role"))?;
    let (count, unsafe_owner): (i64, bool) = sqlx::query_as("SELECT count(*), coalesce(bool_or(pg_has_role(current_user,c.relowner,'MEMBER')),true) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND c.relkind='r'")
        .fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify runtime schema"))?;
    let rls_count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND c.relname IN ('payment_intents','idempotency_records','audit_events','outbox_events','ledger_accounts','ledger_journals','ledger_lines','payment_lifecycle_events','provider_routes','provider_intent_bindings','outbox_delivery','reconciliation_jobs','webhook_events','routing_policies','routing_health','routing_decisions','routing_attempt_measurements','fx_rates','fx_quotes','fx_clearing_accounts','fx_conversions','fx_reversals','settlement_plans','settlement_components','settlement_funding','settlement_funding_lines','settlement_adjustments','settlement_releases','settlement_batches','settlement_batch_lines','settlement_batch_events') AND c.relrowsecurity")
        .fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify row security"))?;
    // Fail closed if the account-isolation migration was not applied or its
    // unique index was removed/invalidated.
    let stripe_guard: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid=to_regclass('kepler_payments.provider_routes') AND conname='stripe_sandbox_route_identity' AND convalidated) AND EXISTS (SELECT 1 FROM pg_index WHERE indrelid=to_regclass('kepler_payments.provider_routes') AND indexrelid=to_regclass('kepler_payments.stripe_sandbox_account_unique') AND indisunique AND indisvalid)"
    ).fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify sandbox account isolation"))?;
    let reliability_guard: i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((c.relname='outbox_events' AND t.tgname IN ('outbox_delivery_enqueue','outbox_no_mutation')) OR (c.relname='payment_lifecycle_events' AND t.tgname='reconciliation_enqueue') OR (c.relname='webhook_events' AND t.tgname='webhook_no_mutation'))").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify reliability guards"))?;
    if reliability_guard != 4 {
        anyhow::bail!("missing or disabled reliability triggers");
    }
    let routing_guard: i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((c.relname='provider_intent_bindings' AND t.tgname='binding_requires_routing') OR (c.relname IN ('routing_policies','routing_health','routing_decisions','routing_attempt_measurements') AND t.tgname='routing_no_mutation'))").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify routing guards"))?;
    if routing_guard != 5 {
        anyhow::bail!("missing or disabled routing triggers");
    }
    let fx_guard: i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((c.relname IN ('fx_rates','fx_quotes','fx_clearing_accounts','fx_conversions','fx_reversals') AND t.tgname IN ('fx_no_mutation','fx_no_truncate')) OR (c.relname='fx_rates' AND t.tgname='fx_rate_guard') OR (c.relname='fx_quotes' AND t.tgname='fx_quote_guard') OR (c.relname='fx_clearing_accounts' AND t.tgname='fx_clearing_guard') OR (c.relname='fx_conversions' AND t.tgname IN ('fx_conversion_guard','fx_conversion_pair')) OR (c.relname='fx_reversals' AND t.tgname='fx_reversal_pair') OR (c.relname='ledger_journals' AND t.tgname='fx_journal_link'))").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify FX guards"))?;
    if fx_guard != 17 {
        anyhow::bail!("missing or disabled FX guards");
    }
    let settlement_guard:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((c.relname LIKE 'settlement_%' AND t.tgname IN ('settlement_no_mutation','settlement_no_truncate','settlement_header_guard','settlement_xid_stamp','settlement_child_guard','settlement_commit_guard','settlement_notify_commit')) OR (c.relname='ledger_journals' AND t.tgname='settlement_ledger_guard'))").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify settlement guards"))?;
    if settlement_guard != 42 {
        anyhow::bail!("missing or disabled settlement guards");
    }
    if !safe || count < 33 || unsafe_owner || rls_count != 31 || !stripe_guard {
        anyhow::bail!("unsafe runtime role or missing financial/reliability migrations");
    }
    Ok(())
}
pub(crate) async fn scoped(
    pool: &PgPool,
    principal: Principal,
) -> Result<Transaction<'_, Postgres>, StoreError> {
    let mut tx = pool.begin().await?;
    // READ COMMITTED is needed for the idempotency conflict lookup after a concurrent commit.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL statement_timeout = '8s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(principal.tenant_id.to_string())
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
async fn load(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Intent, StoreError> {
    let row = sqlx::query_as::<_, IntentRow>("SELECT id,booking_id,amount_minor,currency,status,created_at FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND id=$2")
        .bind(tenant).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    row.try_into()
}
pub async fn get(pool: &PgPool, principal: Principal, id: Uuid) -> Result<Intent, StoreError> {
    if !principal.role.can_read_intent() {
        return Err(StoreError::Forbidden);
    }
    let mut tx = scoped(pool, principal).await?;
    let intent = load(&mut tx, principal.tenant_id, id).await?;
    tx.commit().await?;
    Ok(intent)
}
/// An immutable draft only. No authorizing, capturing, or booking confirmation.
/// An idempotency conflict cannot produce a second draft, audit event or outbox event.
pub async fn create(
    pool: &PgPool,
    principal: Principal,
    key: &str,
    req: &CreateIntent,
    correlation_id: Uuid,
    request_id: Uuid,
) -> Result<(Intent, bool), StoreError> {
    if !principal.role.can_write() {
        return Err(StoreError::Forbidden);
    }
    if req.validate().is_err() || !kepler_payments_domain::valid_idempotency_key(key) {
        return Err(StoreError::Invalid);
    }
    let serialized = serde_json::to_vec(req).map_err(|_| StoreError::Invalid)?;
    let hash: [u8; 32] = Sha256::digest(serialized).into();
    let candidate = Uuid::new_v4();
    let tenant = principal.tenant_id;
    let mut tx = scoped(pool, principal).await?;
    let reserved = sqlx::query("INSERT INTO kepler_payments.idempotency_records(tenant_id,operation,key,request_hash,intent_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(tenant_id,operation,key) DO NOTHING")
        .bind(tenant).bind(OP).bind(key).bind(hash.as_slice()).bind(candidate).execute(&mut *tx).await?.rows_affected() == 1;
    if !reserved {
        let (prior_hash, id): (Vec<u8>, Uuid) = sqlx::query_as("SELECT request_hash,intent_id FROM kepler_payments.idempotency_records WHERE tenant_id=$1 AND operation=$2 AND key=$3")
            .bind(tenant).bind(OP).bind(key).fetch_one(&mut *tx).await?;
        if prior_hash.as_slice() != hash.as_slice() {
            return Err(StoreError::Conflict);
        }
        let intent = load(&mut tx, tenant, id).await?;
        tx.commit().await?;
        return Ok((intent, true));
    }
    sqlx::query("INSERT INTO kepler_payments.payment_intents(tenant_id,id,booking_id,amount_minor,currency) VALUES($1,$2,$3,$4,$5)")
        .bind(tenant).bind(candidate).bind(req.booking_id).bind(req.money.amount_minor.get()).bind(req.money.currency.code()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO kepler_payments.audit_events(tenant_id,id,actor_id,correlation_id,request_id,event_type,resource_id) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(tenant).bind(Uuid::new_v4()).bind(principal.actor_id).bind(correlation_id).bind(request_id).bind(EVENT).bind(candidate).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO kepler_payments.outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(tenant).bind(Uuid::new_v4()).bind(correlation_id).bind(EVENT).bind(candidate).bind(json!({"intent_id":candidate,"booking_id":req.booking_id,"status":"draft"})).execute(&mut *tx).await?;
    let intent = load(&mut tx, tenant, candidate).await?;
    tx.commit().await?;
    Ok((intent, false))
}
