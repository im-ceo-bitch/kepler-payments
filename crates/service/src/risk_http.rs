use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    risk,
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
use kepler_payments_domain::valid_idempotency_key;
use kepler_payments_protocol::risk::{
    DraftAuditView, ImportRequest, Report, ReviewEvent, ReviewRequest, RiskView,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
fn id(value: &str, ctx: Context) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value)
        .ok()
        .filter(|v| !v.is_nil())
        .ok_or_else(|| ApiError::store(ctx, StoreError::Invalid))
}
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
fn body<T>(value: Result<Json<T>, JsonRejection>, ctx: Context) -> Result<T, ApiError> {
    value.map(|Json(v)| v).map_err(|e| {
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
fn write<T: Serialize>(value: T, replayed: bool) -> Response {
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
async fn view(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
) -> Result<Json<RiskView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        risk::view(&s.pool, p, id(&intent, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<i64>,
}
async fn history(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Vec<ReviewEvent>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(page) = query.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    Ok(Json(
        risk::history(&s.pool, p, id(&intent, ctx)?, page.after.unwrap_or(0))
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn review(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
    req: Result<Json<ReviewRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let (v, r) = risk::review(
        &s.pool,
        p,
        id(&intent, ctx)?,
        key(&headers, ctx)?,
        &body(req, ctx)?,
        trace(ctx),
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    Ok(write(v, r))
}
async fn import(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    req: Result<Json<ImportRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let (v, r) = risk::import(
        &s.pool,
        p,
        key(&headers, ctx)?,
        &body(req, ctx)?,
        trace(ctx),
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    Ok(write(v, r))
}
async fn report(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<Report>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        risk::report(&s.pool, p, id(&value, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn audit(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
) -> Result<Json<DraftAuditView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        risk::audit(&s.pool, p, id(&intent, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/payment-intents/{id}/risk", get(view))
        .route(
            "/v1/payment-intents/{id}/risk/reviews",
            get(history).post(review),
        )
        .route("/v1/reconciliation/captures", post(import))
        .route("/v1/reconciliation/captures/{id}", get(report))
        .route("/v1/audit/payment-intents/{id}", get(audit))
}
