use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    refund,
};
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        Path, Query, State,
    },
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use kepler_payments_domain::{refund::*, valid_idempotency_key};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
fn error(ctx: Context, e: StoreError) -> ApiError {
    if matches!(e, StoreError::StateConflict) {
        ApiError::new(
            ctx,
            StatusCode::CONFLICT,
            "return_state_conflict",
            "Refund or dispute state does not permit this operation",
        )
    } else {
        ApiError::store(ctx, e)
    }
}
fn key(headers: &HeaderMap, ctx: Context) -> Result<&str, ApiError> {
    one_header(headers, "idempotency-key")
        .filter(|s| valid_idempotency_key(s))
        .ok_or_else(|| {
            ApiError::new(
                ctx,
                StatusCode::BAD_REQUEST,
                "invalid_idempotency_key",
                "Expected one valid Idempotency-Key",
            )
        })
}
fn id(value: &str, ctx: Context) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| ApiError::store(ctx, StoreError::Invalid))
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
fn trace(ctx: Context) -> Trace {
    Trace {
        correlation_id: ctx.correlation_id,
        request_id: ctx.request_id,
    }
}
fn written<T: Serialize>((value, replayed): (T, bool)) -> Response {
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

async fn create_refund(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateCase>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    refund::create(
        &s.pool,
        p,
        CaseKind::Refund,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}

async fn create_dispute(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateCase>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    refund::create(
        &s.pool,
        p,
        CaseKind::Dispute,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}

async fn command(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<Command>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    refund::command(
        &s.pool,
        p,
        id(&value, ctx)?,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn get_case(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<CaseView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    refund::get(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn capacity(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<CapacityView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    refund::capacity(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<i64>,
}
async fn events(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> Result<Json<Vec<CaseEvent>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(q) = query.map_err(|_| error(ctx, StoreError::Invalid))?;
    refund::events(
        &s.pool,
        p,
        id(&value, ctx)?,
        q.after.unwrap_or(0),
        q.limit.unwrap_or(10),
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    after: Option<Uuid>,
    limit: Option<i64>,
}
async fn list(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Vec<CaseView>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(q) = query.map_err(|_| error(ctx, StoreError::Invalid))?;
    refund::list(&s.pool, p, id(&value, ctx)?, q.after, q.limit.unwrap_or(5))
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/refunds", post(create_refund))
        .route("/v1/disputes", post(create_dispute))
        .route("/v1/returns/{id}", get(get_case))
        .route("/v1/returns/{id}/commands", post(command))
        .route("/v1/returns/{id}/events", get(events))
        .route("/v1/payment-intents/{id}/return-capacity", get(capacity))
        .route("/v1/payment-intents/{id}/returns", get(list))
}
