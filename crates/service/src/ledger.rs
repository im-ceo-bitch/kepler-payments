//! Transactional append-only ledger. A posted journal is accounting evidence, not proof of cash receipt.
use crate::{
    auth::Principal,
    db::{self, StoreError},
};
use kepler_payments_domain::{
    ledger::{Account, Balance, CreateAccount, Journal, PostJournal, TrialBalance},
    valid_idempotency_key, Currency,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;

fn hash<T: Serialize>(value: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(value).map_err(|_| StoreError::Invalid)?).into())
}
pub(crate) fn db_error(err: sqlx::Error) -> StoreError {
    if err.as_database_error().and_then(|e| e.constraint()) == Some("merchant_policy_guard") {
        return StoreError::StateConflict;
    }
    match err.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("23503" | "23514" | "23502") => StoreError::Invalid,
        Some("23505") => StoreError::Conflict,
        _ => StoreError::Database,
    }
}
macro_rules! account_json { () => { "jsonb_build_object('id',a.id,'definition',jsonb_build_object('code',a.code,'class',a.class,'currency',a.currency,'counterparty_id',a.counterparty_id),'audit',jsonb_build_object('actor_id',a.actor_id,'correlation_id',a.correlation_id,'request_id',a.request_id,'created_at',a.created_at))" }; }
macro_rules! journal_json { () => { "jsonb_build_object('id',j.id,'audit',jsonb_build_object('actor_id',j.actor_id,'correlation_id',j.correlation_id,'request_id',j.request_id,'created_at',j.created_at),'posting',jsonb_build_object('currency',j.currency,'source_system',j.source_system,'source_event_id',j.source_event_id,'reference_id',j.reference_id,'reversal_of',j.reversal_of,'lines',(SELECT jsonb_agg(jsonb_build_object('account_id',l.account_id,'side',l.side,'amount_minor',l.amount_minor::text) ORDER BY l.account_id) FROM kepler_payments.ledger_lines l WHERE l.tenant_id=j.tenant_id AND l.journal_id=j.id)))" }; }
async fn account(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Account, StoreError> {
    let sql = concat!(
        "SELECT ",
        account_json!(),
        " FROM kepler_payments.ledger_accounts a WHERE tenant_id=$1 AND id=$2"
    );
    Ok(sqlx::query_scalar::<_, Json<Account>>(sql)
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?
        .0)
}
async fn journal(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Journal, StoreError> {
    let sql = concat!(
        "SELECT ",
        journal_json!(),
        " FROM kepler_payments.ledger_journals j WHERE tenant_id=$1 AND id=$2"
    );
    Ok(sqlx::query_scalar::<_, Json<Journal>>(sql)
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(StoreError::NotFound)?
        .0)
}
fn reader(p: Principal) -> Result<(), StoreError> {
    if p.role.can_read_ledger() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
fn writer(p: Principal, key: &str) -> Result<(), StoreError> {
    if !p.role.can_write_ledger() {
        return Err(StoreError::Forbidden);
    }
    if !valid_idempotency_key(key) {
        return Err(StoreError::Invalid);
    }
    Ok(())
}
pub async fn create_account(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &CreateAccount,
    correlation: Uuid,
    request: Uuid,
) -> Result<(Account, bool), StoreError> {
    writer(p, key)?;
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let digest = hash(req)?;
    let tenant = p.tenant_id;
    let candidate = Uuid::new_v4();
    let mut tx = db::scoped(pool, p).await?;
    let inserted=sqlx::query("INSERT INTO kepler_payments.ledger_accounts(tenant_id,id,code,class,currency,counterparty_id,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(candidate).bind(&req.code).bind(req.class.code()).bind(req.currency.code()).bind(req.counterparty_id).bind(key).bind(digest.as_slice()).bind(p.actor_id).bind(correlation).bind(request).execute(&mut *tx).await.map_err(db_error)?.rows_affected()==1;
    let id = if inserted {
        candidate
    } else {
        let rows=sqlx::query_as::<_,(Uuid,Vec<u8>,String)>("SELECT id,request_hash,idempotency_key FROM kepler_payments.ledger_accounts WHERE tenant_id=$1 AND (idempotency_key=$2 OR (code=$3 AND currency=$4))")
            .bind(tenant).bind(key).bind(&req.code).bind(req.currency.code()).fetch_all(&mut *tx).await?;
        match rows.as_slice() {
            [(id, prior, k)] if prior.as_slice() == digest.as_slice() && k == key => *id,
            _ => return Err(StoreError::Conflict),
        }
    };
    let value = account(&mut tx, tenant, id).await?;
    tx.commit().await.map_err(db_error)?;
    Ok((value, !inserted))
}
async fn insert_lines(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    id: Uuid,
    req: &PostJournal,
) -> Result<(), StoreError> {
    let accounts: Vec<Uuid> = req.lines.iter().map(|l| l.account_id).collect();
    let sides: Vec<String> = req.lines.iter().map(|l| l.side.code().to_owned()).collect();
    let amounts: Vec<i64> = req.lines.iter().map(|l| l.amount_minor.get()).collect();
    sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) SELECT $1,$2,u.account_id,$3,u.side,u.amount FROM unnest($4::uuid[],$5::text[],$6::bigint[]) AS u(account_id,side,amount)")
        .bind(tenant).bind(id).bind(req.currency.code()).bind(accounts).bind(sides).bind(amounts).execute(&mut **tx).await.map_err(db_error)?;
    Ok(())
}
/// Reserved paired FX journal, only callable within the transaction owned by FX.
pub(crate) async fn post_fx_leg(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    id: Uuid,
    req: &PostJournal,
    trace: crate::lifecycle::Trace,
) -> Result<(), StoreError> {
    if !p.role.can_post_fx()
        || req.source_system != kepler_payments_domain::fx::JOURNAL_SOURCE
        || !req.validate()
    {
        return Err(StoreError::Forbidden);
    }
    post_reserved(tx, p, id, req, trace, "fx").await
}
pub(crate) async fn post_settlement(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    id: Uuid,
    req: &PostJournal,
    trace: crate::lifecycle::Trace,
) -> Result<(), StoreError> {
    if !(p.role.can_operate_settlement() || p.role.can_record_settlement())
        || req.source_system != kepler_payments_domain::settlement::JOURNAL_SOURCE
        || !req.validate()
    {
        return Err(StoreError::Forbidden);
    }
    post_reserved(tx, p, id, req, trace, "settlement").await
}
pub(crate) async fn post_return(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    id: Uuid,
    req: &PostJournal,
    trace: crate::lifecycle::Trace,
) -> Result<(), StoreError> {
    if p.role != kepler_payments_domain::Role::RefundRecorder
        || req.source_system != kepler_payments_domain::refund::JOURNAL_SOURCE
        || !req.validate()
    {
        return Err(StoreError::Forbidden);
    }
    post_reserved(tx, p, id, req, trace, "returns").await
}
async fn post_reserved(
    tx: &mut Transaction<'_, Postgres>,
    p: Principal,
    id: Uuid,
    req: &PostJournal,
    trace: crate::lifecycle::Trace,
    namespace: &str,
) -> Result<(), StoreError> {
    let req = req.canonical();
    let digest = hash(&req)?;
    sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,reference_id,reversal_of,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(p.tenant_id).bind(id).bind(req.currency.code()).bind(&req.source_system).bind(&req.source_event_id).bind(req.reference_id).bind(req.reversal_of).bind(format!("{namespace}:{id}")).bind(digest.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).execute(&mut **tx).await.map_err(db_error)?;
    insert_lines(tx, p.tenant_id, id, &req).await
}
pub async fn post(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &PostJournal,
    correlation: Uuid,
    request: Uuid,
) -> Result<(Journal, bool), StoreError> {
    writer(p, key)?;
    if !req.validate()
        || req.source_system == kepler_payments_domain::fx::JOURNAL_SOURCE
        || req.source_system == kepler_payments_domain::settlement::JOURNAL_SOURCE
        || req.source_system == kepler_payments_domain::refund::JOURNAL_SOURCE
    {
        return Err(StoreError::Invalid);
    }
    let req = req.canonical();
    let digest = hash(&req)?;
    let tenant = p.tenant_id;
    let candidate = Uuid::new_v4();
    let mut tx = db::scoped(pool, p).await?;
    if let Some(original) = req.reversal_of {
        let paired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM kepler_payments.fx_conversions WHERE tenant_id=$1 AND $2 IN(source_journal_id,target_journal_id)) OR EXISTS(SELECT 1 FROM kepler_payments.settlement_funding WHERE tenant_id=$1 AND journal_id=$2) OR EXISTS(SELECT 1 FROM kepler_payments.settlement_adjustments WHERE tenant_id=$1 AND journal_id=$2) OR EXISTS(SELECT 1 FROM kepler_payments.settlement_batch_events WHERE tenant_id=$1 AND journal_id=$2)").bind(tenant).bind(original).fetch_one(&mut *tx).await?;
        if paired {
            return Err(StoreError::StateConflict);
        }
    }
    let inserted=sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,reference_id,reversal_of,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(candidate).bind(req.currency.code()).bind(&req.source_system).bind(&req.source_event_id).bind(req.reference_id).bind(req.reversal_of).bind(key).bind(digest.as_slice()).bind(p.actor_id).bind(correlation).bind(request).execute(&mut *tx).await.map_err(db_error)?.rows_affected()==1;
    let id = if inserted {
        insert_lines(&mut tx, tenant, candidate, &req).await?;
        candidate
    } else {
        let rows=sqlx::query_as::<_,(Uuid,Vec<u8>,String)>("SELECT id,request_hash,idempotency_key FROM kepler_payments.ledger_journals WHERE tenant_id=$1 AND (idempotency_key=$2 OR (source_system=$3 AND source_event_id=$4) OR reversal_of=$5)")
            .bind(tenant).bind(key).bind(&req.source_system).bind(&req.source_event_id).bind(req.reversal_of).fetch_all(&mut *tx).await?;
        match rows.as_slice() {
            [(id, prior, k)] if prior.as_slice() == digest.as_slice() && k == key => *id,
            _ => return Err(StoreError::Conflict),
        }
    };
    let value = journal(&mut tx, tenant, id).await?;
    // Deferred database constraints validate balance and exact reversal here. Never return before commit.
    tx.commit().await.map_err(db_error)?;
    Ok((value, !inserted))
}
pub async fn get_account(pool: &PgPool, p: Principal, id: Uuid) -> Result<Account, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let value = account(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn get_journal(pool: &PgPool, p: Principal, id: Uuid) -> Result<Journal, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let value = journal(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(value)
}
pub async fn balance(pool: &PgPool, p: Principal, id: Uuid) -> Result<Balance, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let (currency,side,d,c,n)=sqlx::query_as::<_,(String,String,String,String,String)>("SELECT a.currency, CASE WHEN a.class IN ('asset','expense') THEN 'debit' ELSE 'credit' END, t.d::text,t.c::text,(CASE WHEN a.class IN ('asset','expense') THEN t.d-t.c ELSE t.c-t.d END)::text FROM kepler_payments.ledger_accounts a CROSS JOIN LATERAL (SELECT coalesce(sum(amount_minor) FILTER(WHERE side='debit'),0) d, coalesce(sum(amount_minor) FILTER(WHERE side='credit'),0) c FROM kepler_payments.ledger_lines l WHERE l.tenant_id=a.tenant_id AND l.account_id=a.id) t WHERE a.tenant_id=$1 AND a.id=$2")
        .bind(p.tenant_id).bind(id).fetch_optional(&mut *tx).await?.ok_or(StoreError::NotFound)?;
    let value = Balance {
        account_id: id,
        currency: serde_json::from_value(serde_json::json!(currency))
            .map_err(|_| StoreError::Database)?,
        normal_side: serde_json::from_value(serde_json::json!(side))
            .map_err(|_| StoreError::Database)?,
        debit_minor: d,
        credit_minor: c,
        net_minor: n,
    };
    tx.commit().await?;
    Ok(value)
}
pub async fn trial_balance(pool: &PgPool, p: Principal) -> Result<Vec<TrialBalance>, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let rows=sqlx::query_as::<_,(String,String,String,bool)>("SELECT currency,d::text,c::text,d=c FROM (SELECT currency,coalesce(sum(amount_minor) FILTER(WHERE side='debit'),0) d,coalesce(sum(amount_minor) FILTER(WHERE side='credit'),0) c FROM kepler_payments.ledger_lines WHERE tenant_id=$1 GROUP BY currency) totals ORDER BY currency")
        .bind(p.tenant_id).fetch_all(&mut *tx).await?;
    let result = rows
        .into_iter()
        .map(|(currency, d, c, balanced)| {
            Ok(TrialBalance {
                currency: serde_json::from_value::<Currency>(serde_json::json!(currency))
                    .map_err(|_| StoreError::Database)?,
                debit_minor: d,
                credit_minor: c,
                balanced,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    tx.commit().await?;
    Ok(result)
}
/// Keyset enumeration (not a chronological or point-in-time export). No unbounded responses.
pub async fn list_accounts(
    pool: &PgPool,
    p: Principal,
    after: Option<Uuid>,
) -> Result<Vec<Account>, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let sql=concat!("SELECT ", account_json!(), " FROM kepler_payments.ledger_accounts a WHERE tenant_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 100");
    let rows = sqlx::query_scalar::<_, Json<Account>>(sql)
        .bind(p.tenant_id)
        .bind(after)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}
pub async fn list_journals(
    pool: &PgPool,
    p: Principal,
    after: Option<Uuid>,
) -> Result<Vec<Journal>, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let sql=concat!("SELECT ", journal_json!(), " FROM kepler_payments.ledger_journals j WHERE tenant_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 100");
    let rows = sqlx::query_scalar::<_, Json<Journal>>(sql)
        .bind(p.tenant_id)
        .bind(after)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}
