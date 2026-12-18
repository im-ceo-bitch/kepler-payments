use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    ledger,
};
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        Path, Query, State,
    },
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use kepler_payments_domain::{
    ledger::{Account, Balance, CreateAccount, Journal, PostJournal, TrialBalance},
    valid_idempotency_key,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn key(headers: &HeaderMap, ctx: Context) -> Result<&str, ApiError> {
    one_header(headers, "idempotency-key")
        .filter(|v| valid_idempotency_key(v))
        .ok_or_else(|| {
            ApiError::new(
                ctx,
                StatusCode::BAD_REQUEST,
                "invalid_idempotency_key",
                "Expected one valid Idempotency-Key",
            )
        })
}
fn payload<T>(body: Result<Json<T>, JsonRejection>, ctx: Context) -> Result<T, ApiError> {
    body.map(|Json(v)| v).map_err(|e| {
        let status = match e.status() {
            StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::UNSUPPORTED_MEDIA_TYPE => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            _ => StatusCode::BAD_REQUEST,
        };
        ApiError::new(ctx, status, "invalid_body", "Invalid JSON request")
    })
}
fn uuid(id: &str, ctx: Context) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id)
        .ok()
        .filter(|v| !v.is_nil())
        .ok_or_else(|| {
            ApiError::new(
                ctx,
                StatusCode::BAD_REQUEST,
                "invalid_id",
                "Expected non-nil UUID",
            )
        })
}
fn write_response<T: Serialize>(value: T, replayed: bool) -> Response {
    let mut res = (
        if replayed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(value),
    )
        .into_response();
    res.headers_mut().insert(
        "idempotency-replayed",
        HeaderValue::from_static(if replayed { "true" } else { "false" }),
    );
    res
}
async fn create_account(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateAccount>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    if !p.role.can_write_ledger() {
        return Err(ApiError::store(ctx, StoreError::Forbidden));
    }
    let (value, replayed) = ledger::create_account(
        &s.pool,
        p,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        ctx.correlation_id,
        ctx.request_id,
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    Ok(write_response(value, replayed))
}
async fn post_journal(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<PostJournal>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    if !p.role.can_write_ledger() {
        return Err(ApiError::store(ctx, StoreError::Forbidden));
    }
    let (value, replayed) = ledger::post(
        &s.pool,
        p,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        ctx.correlation_id,
        ctx.request_id,
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    Ok(write_response(value, replayed))
}
async fn get_account(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Account>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::get_account(&s.pool, p, uuid(&id, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn get_journal(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Journal>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::get_journal(&s.pool, p, uuid(&id, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn balance(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Balance>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::balance(&s.pool, p, uuid(&id, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn trial_balance(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<Vec<TrialBalance>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::trial_balance(&s.pool, p)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    after: Option<Uuid>,
}
fn after(q: Result<Query<Cursor>, QueryRejection>, ctx: Context) -> Result<Option<Uuid>, ApiError> {
    q.map(|Query(v)| v.after).map_err(|_| {
        ApiError::new(
            ctx,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Invalid pagination cursor",
        )
    })
}
async fn list_accounts(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<Cursor>, QueryRejection>,
) -> Result<Json<Vec<Account>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::list_accounts(&s.pool, p, after(q, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn list_journals(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<Cursor>, QueryRejection>,
) -> Result<Json<Vec<Journal>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        ledger::list_journals(&s.pool, p, after(q, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/ledger/accounts",
            get(list_accounts).post(create_account),
        )
        .route("/v1/ledger/accounts/{id}", get(get_account))
        .route("/v1/ledger/accounts/{id}/balance", get(balance))
        .route("/v1/ledger/journals", get(list_journals).post(post_journal))
        .route("/v1/ledger/journals/{id}", get(get_journal))
        .route("/v1/ledger/trial-balance", get(trial_balance))
}
