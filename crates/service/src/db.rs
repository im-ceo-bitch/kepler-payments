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

/// Read-only compatibility fence against the migrations embedded in this binary.
/// No migration is executed by the runtime; unknown, missing, dirty or altered rows fail closed.
pub async fn verify_migration_history(pool: &PgPool) -> anyhow::Result<()> {
    let rows: Vec<(i64, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT version, success, checksum FROM public._sqlx_migrations ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| anyhow::anyhow!("cannot read migration history"))?;
    let expected = MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration());
    if rows.len() != expected.clone().count()
        || !expected
            .zip(rows.iter())
            .all(|(m, (version, success, checksum))| {
                m.version == *version && *success && m.checksum.as_ref() == checksum.as_slice()
            })
    {
        anyhow::bail!("migration history does not match embedded release");
    }
    Ok(())
}

/// Reject privileged or table-owner-equivalent runtime accounts.
pub async fn verify_runtime(pool: &PgPool) -> anyhow::Result<()> {
    verify_migration_history(pool).await?;
    let safe: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM pg_roles WHERE pg_has_role(current_user,oid,'MEMBER') AND (rolsuper OR rolbypassrls OR rolcreaterole OR rolcreatedb OR rolreplication OR rolname IN ('pg_read_all_data','pg_write_all_data','pg_execute_server_program','pg_read_server_files','pg_write_server_files')))")
        .fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify runtime database role"))?;
    let (count, unsafe_owner): (i64, bool) = sqlx::query_as("SELECT count(*), coalesce(bool_or(pg_has_role(current_user,c.relowner,'MEMBER')),true) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND c.relkind='r'")
        .fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify runtime schema"))?;
    let rls_count: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND c.relname IN ('payment_intents','idempotency_records','audit_events','outbox_events','ledger_accounts','ledger_journals','ledger_lines','payment_lifecycle_events','provider_routes','provider_intent_bindings','outbox_delivery','reconciliation_jobs','webhook_events','routing_policies','routing_health','routing_decisions','routing_attempt_measurements','fx_rates','fx_quotes','fx_clearing_accounts','fx_conversions','fx_reversals','settlement_plans','settlement_components','settlement_funding','settlement_funding_lines','settlement_adjustments','settlement_releases','settlement_batches','settlement_batch_lines','settlement_batch_events','travel_records','refund_cases','refund_events','organization_records','merchant_plan_terms','partner_notifications','checkout_sessions','risk_policies','risk_reviews','capture_reconciliation_reports','request_rate_buckets') AND c.relrowsecurity")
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
    let travel_guard:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND t.tgname IN ('travel_no_mutation','travel_no_truncate','travel_record_guard','travel_attempt_integrity','travel_intent_guard','travel_plan_guard','travel_lifecycle_guard','travel_funding_guard','travel_adjustment_guard','travel_notify_record')").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify travel guards"))?;
    if travel_guard != 10 {
        anyhow::bail!("missing or disabled travel guards");
    }
    let refund_guard:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND t.tgname IN ('refund_no_mutation','refund_no_truncate','refund_case_guard','refund_event_guard','refund_case_commit','refund_event_commit','refund_ledger_guard','refund_travel_guard','refund_travel_lifecycle','refund_case_notify','refund_event_notify')").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify refund/dispute guards"))?;
    if refund_guard != 13 {
        anyhow::bail!("missing or disabled refund/dispute guards");
    }
    let merchant_guard:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND t.tgname IN ('merchant_organization_guard','merchant_credential_scope_guard','zz_merchant_draft_guard','zz_merchant_dispatch_guard','zz_merchant_plan_pin','zz_merchant_component_guard','merchant_plan_margin','merchant_adjustment_margin','merchant_partner_notify','merchant_terms_guard','merchant_no_mutation','merchant_no_truncate')").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify merchant guards"))?;
    let partner_scope:i64=sqlx::query_scalar("SELECT count(*) FROM pg_policies WHERE schemaname='kepler_payments' AND permissive='RESTRICTIVE' AND policyname IN ('partner_org_scope','partner_notice_scope','partner_terms_scope')").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify partner scope"))?;
    if merchant_guard != 16 || partner_scope != 3 {
        anyhow::bail!("missing merchant/partner isolation guards");
    }
    let checkout_guard: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND c.relname='checkout_sessions' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND t.tgname IN ('checkout_insert_guard','checkout_no_mutation','checkout_no_truncate')").fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify checkout guards"))?;
    if checkout_guard != 3 {
        anyhow::bail!("missing or disabled checkout guards");
    }
    let risk_guard: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((c.relname IN ('risk_policies','risk_reviews','capture_reconciliation_reports') AND t.tgname IN ('risk_no_mutation','risk_no_truncate','risk_policy_stamp','risk_review_guard','capture_reconciliation_guard')) OR (c.relname='payment_lifecycle_events' AND t.tgname='zzz_risk_dispatch_guard') OR (c.relname='audit_events' AND t.tgname IN ('audit_no_mutation','audit_no_truncate')))" ).fetch_one(pool).await.map_err(|_| anyhow::anyhow!("cannot verify risk guards"))?;
    let risk_policies: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_policies WHERE schemaname='kepler_payments' AND ((tablename IN ('risk_policies','risk_reviews','capture_reconciliation_reports') AND policyname='risk_tenant_scope') OR (tablename='request_rate_buckets' AND policyname='rate_actor_scope'))").fetch_one(pool).await.map_err(|_|anyhow::anyhow!("cannot verify risk isolation"))?;
    if risk_guard != 12 || risk_policies != 4 {
        anyhow::bail!("missing or disabled risk/reconciliation guards");
    }
    if !safe || count < 44 || unsafe_owner || rls_count != 42 || !stripe_guard {
        anyhow::bail!("unsafe runtime role or missing financial/reliability migrations");
    }
    let core_guard: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid
         JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname='kepler_payments' AND NOT t.tgisinternal AND t.tgenabled IN ('O','A')
         AND ((c.relname IN ('ledger_accounts','ledger_journals','ledger_lines') AND t.tgname IN ('ledger_no_mutation','ledger_no_truncate'))
           OR (c.relname='ledger_journals' AND t.tgname IN ('ledger_journal_stamp','ledger_journal_balanced'))
           OR (c.relname='ledger_lines' AND t.tgname IN ('ledger_line_insert_guard','ledger_line_balanced'))
           OR (c.relname='payment_lifecycle_events' AND t.tgname IN ('lifecycle_append_guard','lifecycle_no_mutation'))
           OR (c.relname='provider_routes' AND t.tgname='provider_route_guard')
           OR (c.relname='provider_intent_bindings' AND t.tgname='provider_binding_guard'))",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| anyhow::anyhow!("cannot verify core financial guards"))?;
    if core_guard != 14 {
        anyhow::bail!("missing or disabled core financial triggers");
    }
    // The runtime must never own financial data or obtain destructive privileges,
    // including grants inherited through a role or granted to PUBLIC.
    let least_privilege: bool = sqlx::query_scalar(
        "SELECT NOT has_schema_privilege(current_user,'kepler_payments','CREATE')
         AND NOT has_schema_privilege(current_user,'public','CREATE')
         AND NOT has_database_privilege(current_user,current_database(),'CREATE')
         AND NOT EXISTS (SELECT 1 FROM pg_database WHERE datname=current_database()
             AND pg_has_role(current_user,datdba,'MEMBER'))
         AND NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname IN ('kepler_payments','public')
             AND pg_has_role(current_user,nspowner,'MEMBER'))
         AND NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.oid=to_regclass('public._sqlx_migrations')
             AND (pg_has_role(current_user,c.relowner,'MEMBER')
               OR has_any_column_privilege(current_user,c.oid,'INSERT')
               OR has_any_column_privilege(current_user,c.oid,'UPDATE')
               OR has_table_privilege(current_user,c.oid,'DELETE')
               OR has_table_privilege(current_user,c.oid,'TRUNCATE')
               OR has_table_privilege(current_user,c.oid,'TRIGGER')))
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname='kepler_payments' AND c.relkind='r'
           AND (has_table_privilege(current_user,c.oid,'DELETE')
             OR has_table_privilege(current_user,c.oid,'TRUNCATE')
             OR has_table_privilege(current_user,c.oid,'TRIGGER')
             OR (c.relname NOT IN ('tenants','service_credentials') AND NOT c.relrowsecurity)
             OR (c.relname IN ('tenants','service_credentials','provider_routes','routing_policies','routing_health','fx_rates','fx_clearing_accounts','risk_policies')
                 AND has_any_column_privilege(current_user,c.oid,'INSERT'))))
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname='kepler_payments' AND c.relkind='v'
             AND NOT coalesce('security_invoker=true'=ANY(c.reloptions),false))
         AND NOT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
           JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped
           WHERE n.nspname='kepler_payments' AND c.relkind='r'
           AND has_column_privilege(current_user,c.oid,a.attnum,'UPDATE')
           AND NOT ((c.relname='outbox_delivery' AND a.attname IN ('available_at','attempts','lease_id','lease_actor','lease_until','delivered_at'))
             OR (c.relname='reconciliation_jobs' AND a.attname IN ('available_at','attempts','lease_id','lease_until','completed_at'))
             OR (c.relname='request_rate_buckets' AND a.attname IN ('minute_at','used'))))",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| anyhow::anyhow!("cannot verify runtime privileges"))?;
    if !least_privilege {
        anyhow::bail!("unsafe effective database grants or missing row security");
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
    let partner = if principal.role == kepler_payments_domain::Role::PartnerReader {
        let id: Uuid = sqlx::query_scalar("SELECT partner_id FROM kepler_payments.service_credentials WHERE tenant_id=$1 AND id=$2 AND role='partner_reader' AND partner_id IS NOT NULL AND revoked_at IS NULL AND expires_at>clock_timestamp()")
            .bind(principal.tenant_id).bind(principal.actor_id).fetch_optional(&mut *tx).await?.ok_or(StoreError::Forbidden)?;
        id.to_string()
    } else {
        String::new()
    };
    sqlx::query("SELECT set_config('kepler.partner_id',$1,true)")
        .bind(partner)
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
    insert_draft(
        &mut tx,
        principal,
        candidate,
        req,
        correlation_id,
        request_id,
    )
    .await?;
    let intent = load(&mut tx, tenant, candidate).await?;
    tx.commit().await?;
    Ok((intent, false))
}

pub(crate) async fn insert_draft(
    tx: &mut Transaction<'_, Postgres>,
    principal: Principal,
    candidate: Uuid,
    req: &CreateIntent,
    correlation_id: Uuid,
    request_id: Uuid,
) -> Result<(), StoreError> {
    let tenant = principal.tenant_id;
    sqlx::query("INSERT INTO kepler_payments.payment_intents(tenant_id,id,booking_id,amount_minor,currency) VALUES($1,$2,$3,$4,$5)")
        .bind(tenant).bind(candidate).bind(req.booking_id).bind(req.money.amount_minor.get()).bind(req.money.currency.code()).execute(&mut **tx).await.map_err(|e| if e.as_database_error().and_then(|v|v.code()).as_deref()==Some("23514") {StoreError::StateConflict} else {StoreError::Database})?;
    sqlx::query("INSERT INTO kepler_payments.audit_events(tenant_id,id,actor_id,correlation_id,request_id,event_type,resource_id) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(tenant).bind(Uuid::new_v4()).bind(principal.actor_id).bind(correlation_id).bind(request_id).bind(EVENT).bind(candidate).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO kepler_payments.outbox_events(tenant_id,id,correlation_id,event_type,resource_id,payload) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(tenant).bind(Uuid::new_v4()).bind(correlation_id).bind(EVENT).bind(candidate).bind(json!({"intent_id":candidate,"booking_id":req.booking_id,"status":"draft"})).execute(&mut **tx).await?;
    Ok(())
}
