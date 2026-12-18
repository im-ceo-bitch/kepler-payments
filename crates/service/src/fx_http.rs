use crate::{
    db::StoreError,
    fx,
    http::{one_header, principal, ApiError, AppState, Context},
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
use kepler_payments_domain::{
    fx::{
        Conversion, Quote, QuoteRequest, RateSnapshot, RecordConversion, Reversal,
        ReverseConversion,
    },
    valid_idempotency_key, Currency,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
fn error(ctx: Context, e: StoreError) -> ApiError {
    if matches!(e, StoreError::StateConflict) {
        ApiError::new(
            ctx,
            StatusCode::CONFLICT,
            "fx_state_conflict",
            "FX rate, quote or accounting state does not permit this operation",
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    source_currency: Currency,
    target_currency: Currency,
}
async fn rate(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    pair: Result<Query<Pair>, QueryRejection>,
) -> Result<Json<RateSnapshot>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(pair) = pair.map_err(|_| error(ctx, StoreError::Invalid))?;
    fx::current_rate(&s.pool, p, pair.source_currency, pair.target_currency)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn rate_id(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<RateSnapshot>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::get_rate(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn create_quote(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<QuoteRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::quote(
        &s.pool,
        p,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn quote_id(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<Quote>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::get_quote(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn record(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<RecordConversion>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::record(
        &s.pool,
        p,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn conversion(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<Conversion>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::get_conversion(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn reverse(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<ReverseConversion>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::reverse(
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
async fn reversal(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<Reversal>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    fx::get_reversal(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/fx/rates", get(rate))
        .route("/v1/fx/rates/{id}", get(rate_id))
        .route("/v1/fx/quotes", post(create_quote))
        .route("/v1/fx/quotes/{id}", get(quote_id))
        .route("/v1/fx/conversions", post(record))
        .route("/v1/fx/conversions/{id}", get(conversion))
        .route(
            "/v1/fx/conversions/{id}/reversal",
            post(reverse).get(reversal),
        )
}
