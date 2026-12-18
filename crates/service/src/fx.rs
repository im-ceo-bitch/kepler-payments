//! Tenant-scoped immutable FX publications, quotes, paired accounting postings and corrections.
//! No bank execution, exchange trading, balance reservation or payment lifecycle confirmation.
use crate::{
    auth::Principal,
    db::{self, StoreError},
    ledger,
    lifecycle::Trace,
};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{
    fx::*,
    ledger::{Line, PostJournal, Side},
    valid_idempotency_key, Currency, Money,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{types::Json, PgPool, Postgres, Transaction};
use uuid::Uuid;
type Tx<'a> = Transaction<'a, Postgres>;
fn digest<T: Serialize>(value: &T) -> Result<[u8; 32], StoreError> {
    Ok(Sha256::digest(serde_json::to_vec(value).map_err(|_| StoreError::Invalid)?).into())
}
fn exact_timestamp(t: DateTime<Utc>) -> bool {
    t.timestamp_subsec_nanos().is_multiple_of(1000)
}
fn reader(p: Principal) -> Result<(), StoreError> {
    if p.role.can_read_fx() {
        Ok(())
    } else {
        Err(StoreError::Forbidden)
    }
}
fn check_key(key: &str, trace: Trace) -> Result<(), StoreError> {
    if !valid_idempotency_key(key) || trace.correlation_id.is_nil() || trace.request_id.is_nil() {
        Err(StoreError::Invalid)
    } else {
        Ok(())
    }
}
async fn now(tx: &mut Tx<'_>) -> Result<DateTime<Utc>, StoreError> {
    Ok(sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await?)
}
async fn lock(tx: &mut Tx<'_>, key: &str, namespace: i64) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,$2))")
        .bind(key)
        .bind(namespace)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
async fn pair_lock(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    source: Currency,
    target: Currency,
) -> Result<(), StoreError> {
    lock(
        tx,
        &format!("{tenant}:{}:{}", source.code(), target.code()),
        31008,
    )
    .await
}
async fn keyed(tx: &mut Tx<'_>, tenant: Uuid, op: &str, key: &str) -> Result<(), StoreError> {
    lock(tx, &format!("{tenant}:{op}:{key}"), 31009).await
}
macro_rules! audit_json {
    ($a:literal) => {
        concat!(
            "jsonb_build_object('actor_id',",
            $a,
            ".actor_id,'correlation_id',",
            $a,
            ".correlation_id,'request_id',",
            $a,
            ".request_id,'created_at',",
            $a,
            ".created_at)"
        )
    };
}
macro_rules! rate_json {()=>{"jsonb_build_object('id',r.id,'revision',r.revision,'terms',jsonb_build_object('source_currency',r.source_currency,'target_currency',r.target_currency,'rate',jsonb_build_object('numerator',r.numerator::text,'denominator',r.denominator::text),'observed_at',r.observed_at,'ttl_seconds',r.ttl_seconds,'source_system',r.source_system,'source_ref',r.source_ref),'published_at',r.published_at,'expires_at',r.expires_at)"};}
macro_rules! quote_json {()=>{concat!("jsonb_build_object('id',q.id,'request',jsonb_build_object('source',jsonb_build_object('amount_minor',q.source_minor::text,'currency',q.source_currency),'target_currency',q.target_currency,'rounding',q.rounding,'ttl_seconds',q.ttl_seconds,'reference_id',q.reference_id),'rate',",rate_json!(),",'calculation',jsonb_build_object('target',jsonb_build_object('amount_minor',q.target_minor::text,'currency',q.target_currency),'residual',jsonb_build_object('numerator',q.residual_numerator::text,'denominator',q.residual_denominator::text)),'expires_at',q.expires_at,'audit',",audit_json!("q"),")")};}
macro_rules! conversion_json {()=>{concat!("jsonb_build_object('id',c.id,'request',jsonb_build_object('quote_id',c.quote_id,'source_account_id',c.source_account_id,'target_account_id',c.target_account_id,'actual_source',jsonb_build_object('amount_minor',c.source_minor::text,'currency',c.source_currency),'actual_target',jsonb_build_object('amount_minor',c.target_minor::text,'currency',c.target_currency),'evidence_source',c.evidence_source,'evidence_ref',c.evidence_ref,'occurred_at',c.occurred_at),'source_clearing_id',c.source_clearing_id,'target_clearing_id',c.target_clearing_id,'source_journal_id',c.source_journal_id,'target_journal_id',c.target_journal_id,'audit',",audit_json!("c"),")")};}
macro_rules! reversal_json {()=>{concat!("jsonb_build_object('id',v.id,'conversion_id',v.conversion_id,'reason_ref',v.reason_ref,'source_journal_id',v.source_journal_id,'target_journal_id',v.target_journal_id,'audit',",audit_json!("v"),")")};}

async fn rate_by_id(tx: &mut Tx<'_>, tenant: Uuid, id: Uuid) -> Result<RateSnapshot, StoreError> {
    let Json(r) = sqlx::query_scalar::<_, Json<RateSnapshot>>(concat!(
        "SELECT ",
        rate_json!(),
        " FROM kepler_payments.fx_rates r WHERE tenant_id=$1 AND id=$2"
    ))
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    if !r.validate() {
        return Err(StoreError::Database);
    }
    Ok(r)
}
async fn latest(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    source: Currency,
    target: Currency,
) -> Result<Option<RateSnapshot>, StoreError> {
    let row=sqlx::query_scalar::<_,Json<RateSnapshot>>(concat!("SELECT ",rate_json!()," FROM kepler_payments.fx_rates r WHERE tenant_id=$1 AND source_currency=$2 AND target_currency=$3 ORDER BY revision DESC LIMIT 1"))
        .bind(tenant).bind(source.code()).bind(target.code()).fetch_optional(&mut **tx).await?;
    if row.as_ref().is_some_and(|r| !r.0.validate()) {
        return Err(StoreError::Database);
    }
    Ok(row.map(|Json(r)| r))
}
/// Protected owner publication. Same source/pair/reference is an immutable retry identity.
/// Reject stale/out-of-order observations; never invent inverse or cross rates.
pub async fn publish_rate(
    admin: &PgPool,
    tenant: Uuid,
    req: &RatePublication,
) -> Result<(RateSnapshot, bool), StoreError> {
    if tenant.is_nil() || !req.validate() || !exact_timestamp(req.observed_at) {
        return Err(StoreError::Invalid);
    }
    let mut tx = admin.begin().await?;
    pair_lock(&mut tx, tenant, req.source_currency, req.target_currency).await?;
    if let Some(id)=sqlx::query_scalar::<_,Uuid>("SELECT id FROM kepler_payments.fx_rates WHERE tenant_id=$1 AND source_currency=$2 AND target_currency=$3 AND source_system=$4 AND source_ref=$5")
        .bind(tenant).bind(req.source_currency.code()).bind(req.target_currency.code()).bind(&req.source_system).bind(&req.source_ref).fetch_optional(&mut *tx).await?{
        let existing=rate_by_id(&mut tx,tenant,id).await?;
        if existing.terms!=*req{return Err(StoreError::Conflict);}
        tx.commit().await?;return Ok((existing,true));
    }
    let time = now(&mut tx).await?;
    let expiry = req
        .observed_at
        .checked_add_signed(chrono::Duration::seconds(i64::from(req.ttl_seconds)))
        .ok_or(StoreError::Invalid)?;
    if req.observed_at > time || expiry <= time {
        return Err(StoreError::Invalid);
    }
    let revision =
        if let Some(r) = latest(&mut tx, tenant, req.source_currency, req.target_currency).await? {
            if req.observed_at <= r.terms.observed_at {
                return Err(StoreError::StateConflict);
            }
            r.revision.checked_add(1).ok_or(StoreError::Database)?
        } else {
            1
        };
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.fx_rates(tenant_id,id,source_currency,target_currency,revision,numerator,denominator,source_system,source_ref,observed_at,ttl_seconds,published_at,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(tenant).bind(id).bind(req.source_currency.code()).bind(req.target_currency.code()).bind(revision).bind(req.rate.numerator.get()).bind(req.rate.denominator.get()).bind(&req.source_system).bind(&req.source_ref).bind(req.observed_at).bind(req.ttl_seconds as i32).bind(time).bind(expiry).execute(&mut *tx).await.map_err(ledger::db_error)?;
    let rate = rate_by_id(&mut tx, tenant, id).await?;
    tx.commit().await.map_err(ledger::db_error)?;
    Ok((rate, false))
}
pub async fn register_clearing(
    admin: &PgPool,
    tenant: Uuid,
    currency: Currency,
    account: Uuid,
) -> Result<(), StoreError> {
    if tenant.is_nil() || account.is_nil() {
        return Err(StoreError::Invalid);
    }
    let mut tx = admin.begin().await?;
    sqlx::query("INSERT INTO kepler_payments.fx_clearing_accounts(tenant_id,currency,account_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(currency.code()).bind(account).execute(&mut *tx).await.map_err(ledger::db_error)?;
    if clearing(&mut tx, tenant, currency).await? != account {
        return Err(StoreError::Conflict);
    }
    tx.commit().await?;
    Ok(())
}
async fn clearing(tx: &mut Tx<'_>, tenant: Uuid, currency: Currency) -> Result<Uuid, StoreError> {
    sqlx::query_scalar("SELECT account_id FROM kepler_payments.fx_clearing_accounts WHERE tenant_id=$1 AND currency=$2")
        .bind(tenant).bind(currency.code()).fetch_optional(&mut **tx).await?.ok_or(StoreError::StateConflict)
}
pub async fn get_rate(pool: &PgPool, p: Principal, id: Uuid) -> Result<RateSnapshot, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let r = rate_by_id(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(r)
}
pub async fn current_rate(
    pool: &PgPool,
    p: Principal,
    source: Currency,
    target: Currency,
) -> Result<RateSnapshot, StoreError> {
    reader(p)?;
    if source == target {
        return Err(StoreError::Invalid);
    }
    let mut tx = db::scoped(pool, p).await?;
    let r = latest(&mut tx, p.tenant_id, source, target)
        .await?
        .ok_or(StoreError::NotFound)?;
    if r.expires_at <= now(&mut tx).await? {
        return Err(StoreError::StateConflict);
    }
    tx.commit().await?;
    Ok(r)
}
async fn quote_by_id(tx: &mut Tx<'_>, tenant: Uuid, id: Uuid) -> Result<Quote, StoreError> {
    let Json(q)=sqlx::query_scalar::<_,Json<Quote>>(concat!("SELECT ",quote_json!()," FROM kepler_payments.fx_quotes q JOIN kepler_payments.fx_rates r ON r.tenant_id=q.tenant_id AND r.id=q.rate_id WHERE q.tenant_id=$1 AND q.id=$2"))
        .bind(tenant).bind(id).fetch_optional(&mut **tx).await?.ok_or(StoreError::NotFound)?;
    if !q.validate() {
        return Err(StoreError::Database);
    }
    Ok(q)
}
pub async fn get_quote(pool: &PgPool, p: Principal, id: Uuid) -> Result<Quote, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let q = quote_by_id(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(q)
}
pub async fn quote(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &QuoteRequest,
    trace: Trace,
) -> Result<(Quote, bool), StoreError> {
    if !p.role.can_quote_fx() {
        return Err(StoreError::Forbidden);
    }
    check_key(key, trace)?;
    if !req.validate() {
        return Err(StoreError::Invalid);
    }
    let d = digest(req)?;
    let tenant = p.tenant_id;
    let mut tx = db::scoped(pool, p).await?;
    keyed(&mut tx, tenant, "quote", key).await?;
    if let Some((id,prior))=sqlx::query_as::<_,(Uuid,Vec<u8>)>("SELECT id,request_hash FROM kepler_payments.fx_quotes WHERE tenant_id=$1 AND idempotency_key=$2")
        .bind(tenant).bind(key).fetch_optional(&mut *tx).await?{
        if prior.as_slice()!=d.as_slice(){return Err(StoreError::Conflict);}
        let q=quote_by_id(&mut tx,tenant,id).await?;tx.commit().await?;return Ok((q,true));
    }
    pair_lock(&mut tx, tenant, req.source.currency, req.target_currency).await?;
    let rate = latest(&mut tx, tenant, req.source.currency, req.target_currency)
        .await?
        .ok_or(StoreError::StateConflict)?;
    let time = now(&mut tx).await?;
    if rate.expires_at <= time {
        return Err(StoreError::StateConflict);
    }
    let expiry =
        (time + chrono::Duration::seconds(i64::from(req.ttl_seconds))).min(rate.expires_at);
    let result = calculate(
        req.source,
        req.target_currency,
        rate.terms.rate,
        req.rounding,
    )
    .map_err(|_| StoreError::Invalid)?;
    let id = Uuid::new_v4();
    let residue = result
        .residual
        .numerator
        .parse::<i64>()
        .map_err(|_| StoreError::Invalid)?;
    let denominator = result
        .residual
        .denominator
        .parse::<i64>()
        .map_err(|_| StoreError::Invalid)?;
    sqlx::query("INSERT INTO kepler_payments.fx_quotes(tenant_id,id,rate_id,source_currency,target_currency,source_minor,target_minor,rounding,residual_numerator,residual_denominator,ttl_seconds,reference_id,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)")
        .bind(tenant).bind(id).bind(rate.id).bind(req.source.currency.code()).bind(req.target_currency.code()).bind(req.source.amount_minor.get()).bind(result.target.amount_minor.get()).bind(req.rounding.code()).bind(residue).bind(denominator).bind(req.ttl_seconds as i32).bind(req.reference_id).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(time).bind(expiry).execute(&mut *tx).await.map_err(ledger::db_error)?;
    let q = quote_by_id(&mut tx, tenant, id).await?;
    tx.commit().await.map_err(ledger::db_error)?;
    Ok((q, false))
}
async fn conversion_by_id(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Conversion, StoreError> {
    Ok(sqlx::query_scalar::<_, Json<Conversion>>(concat!(
        "SELECT ",
        conversion_json!(),
        " FROM kepler_payments.fx_conversions c WHERE tenant_id=$1 AND id=$2"
    ))
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?
    .0)
}
pub async fn get_conversion(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
) -> Result<Conversion, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let c = conversion_by_id(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(c)
}
fn leg(
    reference: Uuid,
    suffix: &str,
    money: Money,
    debit: Uuid,
    credit: Uuid,
    original: Option<Uuid>,
) -> PostJournal {
    PostJournal {
        currency: money.currency,
        source_system: JOURNAL_SOURCE.into(),
        source_event_id: format!("{reference}:{suffix}"),
        reference_id: Some(reference),
        reversal_of: original,
        lines: vec![
            Line {
                account_id: debit,
                side: Side::Debit,
                amount_minor: money.amount_minor,
            },
            Line {
                account_id: credit,
                side: Side::Credit,
                amount_minor: money.amount_minor,
            },
        ],
    }
}
pub async fn record(
    pool: &PgPool,
    p: Principal,
    key: &str,
    req: &RecordConversion,
    trace: Trace,
) -> Result<(Conversion, bool), StoreError> {
    if !p.role.can_post_fx() {
        return Err(StoreError::Forbidden);
    }
    check_key(key, trace)?;
    if !req.validate() || !exact_timestamp(req.occurred_at) {
        return Err(StoreError::Invalid);
    }
    let d = digest(req)?;
    let tenant = p.tenant_id;
    let mut tx = db::scoped(pool, p).await?;
    keyed(&mut tx, tenant, "record", key).await?;
    lock(&mut tx, &format!("{tenant}:{}", req.quote_id), 31010).await?;
    if let Some((id,prior))=sqlx::query_as::<_,(Uuid,Vec<u8>)>("SELECT id,request_hash FROM kepler_payments.fx_conversions WHERE tenant_id=$1 AND idempotency_key=$2")
        .bind(tenant).bind(key).fetch_optional(&mut *tx).await?{
        if prior.as_slice()!=d.as_slice(){return Err(StoreError::Conflict);}
        let c=conversion_by_id(&mut tx,tenant,id).await?;tx.commit().await?;return Ok((c,true));
    }
    let q = quote_by_id(&mut tx, tenant, req.quote_id).await?;
    let time = now(&mut tx).await?;
    if req.actual_source != q.request.source || req.actual_target != q.calculation.target {
        return Err(StoreError::Invalid);
    }
    if req.occurred_at < q.audit.created_at
        || req.occurred_at >= q.expires_at
        || req.occurred_at > time
    {
        return Err(StoreError::StateConflict);
    }
    let sc = clearing(&mut tx, tenant, req.actual_source.currency).await?;
    let tc = clearing(&mut tx, tenant, req.actual_target.currency).await?;
    if req.source_account_id == sc || req.target_account_id == tc {
        return Err(StoreError::Invalid);
    }
    let id = Uuid::new_v4();
    let sj = Uuid::new_v4();
    let tj = Uuid::new_v4();
    // Unique quote and external evidence fence every replay, including races with another key.
    // Parent and both ledger journals commit atomically; deferred checks independently verify them.
    sqlx::query("INSERT INTO kepler_payments.fx_conversions(tenant_id,id,quote_id,source_currency,target_currency,source_minor,target_minor,source_account_id,target_account_id,source_clearing_id,target_clearing_id,evidence_source,evidence_ref,occurred_at,source_journal_id,target_journal_id,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)")
        .bind(tenant).bind(id).bind(req.quote_id).bind(req.actual_source.currency.code()).bind(req.actual_target.currency.code()).bind(req.actual_source.amount_minor.get()).bind(req.actual_target.amount_minor.get()).bind(req.source_account_id).bind(req.target_account_id).bind(sc).bind(tc).bind(&req.evidence_source).bind(&req.evidence_ref).bind(req.occurred_at).bind(sj).bind(tj).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(time).execute(&mut *tx).await.map_err(ledger::db_error)?;
    ledger::post_fx_leg(
        &mut tx,
        p,
        sj,
        &leg(
            id,
            "source",
            req.actual_source,
            sc,
            req.source_account_id,
            None,
        ),
        trace,
    )
    .await?;
    ledger::post_fx_leg(
        &mut tx,
        p,
        tj,
        &leg(
            id,
            "target",
            req.actual_target,
            req.target_account_id,
            tc,
            None,
        ),
        trace,
    )
    .await?;
    let c = conversion_by_id(&mut tx, tenant, id).await?;
    tx.commit().await.map_err(ledger::db_error)?;
    Ok((c, false))
}
async fn reversal_by_conversion(
    tx: &mut Tx<'_>,
    tenant: Uuid,
    id: Uuid,
) -> Result<Reversal, StoreError> {
    Ok(sqlx::query_scalar::<_, Json<Reversal>>(concat!(
        "SELECT ",
        reversal_json!(),
        " FROM kepler_payments.fx_reversals v WHERE tenant_id=$1 AND conversion_id=$2"
    ))
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(StoreError::NotFound)?
    .0)
}
pub async fn get_reversal(pool: &PgPool, p: Principal, id: Uuid) -> Result<Reversal, StoreError> {
    reader(p)?;
    let mut tx = db::scoped(pool, p).await?;
    let v = reversal_by_conversion(&mut tx, p.tenant_id, id).await?;
    tx.commit().await?;
    Ok(v)
}
pub async fn reverse(
    pool: &PgPool,
    p: Principal,
    id: Uuid,
    key: &str,
    req: &ReverseConversion,
    trace: Trace,
) -> Result<(Reversal, bool), StoreError> {
    if !p.role.can_post_fx() {
        return Err(StoreError::Forbidden);
    }
    check_key(key, trace)?;
    if id.is_nil() || !valid_idempotency_key(&req.reason_ref) {
        return Err(StoreError::Invalid);
    }
    let d = digest(&(id, req))?;
    let tenant = p.tenant_id;
    let mut tx = db::scoped(pool, p).await?;
    keyed(&mut tx, tenant, "reverse", key).await?;
    lock(&mut tx, &format!("{tenant}:{id}"), 31011).await?;
    if let Some((original,prior))=sqlx::query_as::<_,(Uuid,Vec<u8>)>("SELECT conversion_id,request_hash FROM kepler_payments.fx_reversals WHERE tenant_id=$1 AND idempotency_key=$2")
        .bind(tenant).bind(key).fetch_optional(&mut *tx).await?{
        if original!=id||prior.as_slice()!=d.as_slice(){return Err(StoreError::Conflict);}
        let v=reversal_by_conversion(&mut tx,tenant,id).await?;tx.commit().await?;return Ok((v,true));
    }
    let c = conversion_by_id(&mut tx, tenant, id).await?;
    let time = now(&mut tx).await?;
    let rid = Uuid::new_v4();
    let sj = Uuid::new_v4();
    let tj = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.fx_reversals(tenant_id,id,conversion_id,reason_ref,source_journal_id,target_journal_id,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
        .bind(tenant).bind(rid).bind(id).bind(&req.reason_ref).bind(sj).bind(tj).bind(key).bind(d.as_slice()).bind(p.actor_id).bind(trace.correlation_id).bind(trace.request_id).bind(time).execute(&mut *tx).await.map_err(ledger::db_error)?;
    ledger::post_fx_leg(
        &mut tx,
        p,
        sj,
        &leg(
            rid,
            "source",
            c.request.actual_source,
            c.request.source_account_id,
            c.source_clearing_id,
            Some(c.source_journal_id),
        ),
        trace,
    )
    .await?;
    ledger::post_fx_leg(
        &mut tx,
        p,
        tj,
        &leg(
            rid,
            "target",
            c.request.actual_target,
            c.target_clearing_id,
            c.request.target_account_id,
            Some(c.target_journal_id),
        ),
        trace,
    )
    .await?;
    let v = reversal_by_conversion(&mut tx, tenant, id).await?;
    tx.commit().await.map_err(ledger::db_error)?;
    Ok((v, false))
}
