use crate::{
    checkout,
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    intelligence,
    lifecycle::Trace,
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
use kepler_payments_protocol::checkout::{
    CreateSession, FinancialReport, PaymentMethods, ReportPeriod, SessionView,
};
use uuid::Uuid;
fn id(value: &str, ctx: Context) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value)
        .ok()
        .filter(|v| !v.is_nil())
        .ok_or_else(|| ApiError::store(ctx, StoreError::Invalid))
}
async fn create(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateSession>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let key = one_header(&headers, "idempotency-key")
        .filter(|v| valid_idempotency_key(v))
        .ok_or_else(|| {
            ApiError::new(
                ctx,
                StatusCode::BAD_REQUEST,
                "invalid_idempotency_key",
                "Expected one valid Idempotency-Key",
            )
        })?;
    let Json(req) = body.map_err(|e| {
        let status = match e.status() {
            StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::UNSUPPORTED_MEDIA_TYPE => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            _ => StatusCode::BAD_REQUEST,
        };
        ApiError::new(ctx, status, "invalid_body", "Invalid JSON request")
    })?;
    let (value, replayed) = checkout::create(
        &s.pool,
        p,
        key,
        &req,
        Trace {
            correlation_id: ctx.correlation_id,
            request_id: ctx.request_id,
        },
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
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
    Ok(res)
}
async fn read(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<SessionView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        checkout::get(&s.pool, p, id(&value, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn methods(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<PaymentMethods>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        checkout::methods(&s.pool, p, id(&value, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn report(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    query: Result<Query<ReportPeriod>, QueryRejection>,
) -> Result<Json<FinancialReport>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(period) = query.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    Ok(Json(
        intelligence::report(&s.pool, p, period)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/checkout-sessions", post(create))
        .route("/v1/checkout-sessions/{id}", get(read))
        .route("/v1/checkout-sessions/{id}/payment-methods", get(methods))
        .route("/v1/financial-intelligence/summary", get(report))
}
