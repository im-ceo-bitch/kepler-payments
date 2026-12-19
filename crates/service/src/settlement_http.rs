use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    settlement,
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
use kepler_payments_domain::{settlement::*, valid_idempotency_key, Currency};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
fn error(ctx: Context, e: StoreError) -> ApiError {
    if matches!(e, StoreError::StateConflict) {
        ApiError::new(
            ctx,
            StatusCode::CONFLICT,
            "settlement_state_conflict",
            "Settlement accounting or evidence state does not permit this operation",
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
async fn create_plan(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<CreatePlan>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::create_plan(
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
async fn plan_by_intent(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<PlanView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_plan_by_intent(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn plan(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<PlanView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_plan(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureQuery {
    #[serde(default)]
    after: i64,
    #[serde(default = "capture_limit")]
    limit: u32,
}
fn capture_limit() -> u32 {
    25
}
async fn capture_evidence(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    query: Result<Query<CaptureQuery>, QueryRejection>,
) -> Result<Json<CaptureEvidencePage>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(q) = query.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    settlement::capture_evidence(&s.pool, p, id(&value, ctx)?, q.after, q.limit)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn fund(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<FundingRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::fund(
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
async fn adjust(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<AdjustmentRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::adjust(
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
async fn release(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<ReleaseRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::release(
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
async fn prepare(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<BatchRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::prepare(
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
async fn batch(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<BatchView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_batch(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn command(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<BatchCommand>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::batch_command(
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
async fn funding(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_record(
        &s.pool,
        p,
        id(&value, ctx)?,
        settlement::RecordKind::Funding,
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
async fn adjustment(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_record(
        &s.pool,
        p,
        id(&value, ctx)?,
        settlement::RecordKind::Adjustment,
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
async fn release_record(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    settlement::get_record(
        &s.pool,
        p,
        id(&value, ctx)?,
        settlement::RecordKind::Release,
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchQuery {
    partner_id: Uuid,
    currency: Currency,
    after: Option<Uuid>,
    limit: Option<i64>,
}
async fn batches(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    query: Result<Query<BatchQuery>, QueryRejection>,
) -> Result<Json<Vec<BatchView>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(q) = query.map_err(|_| error(ctx, StoreError::Invalid))?;
    if q.after.is_some_and(|v| v.is_nil()) {
        return Err(error(ctx, StoreError::Invalid));
    }
    settlement::list_batches(
        &s.pool,
        p,
        q.partner_id,
        q.currency,
        q.after,
        q.limit.unwrap_or(5),
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/payment-intents/{id}/settlement-plan",
            post(create_plan).get(plan_by_intent),
        )
        .route("/v1/settlement/plans/{id}", get(plan))
        .route("/v1/settlement/plans/{id}/funding", post(fund))
        .route(
            "/v1/settlement/plans/{id}/funding-evidence",
            get(capture_evidence),
        )
        .route("/v1/settlement/plans/{id}/adjustments", post(adjust))
        .route("/v1/settlement/plans/{id}/releases", post(release))
        .route("/v1/settlement/funding/{id}", get(funding))
        .route("/v1/settlement/adjustments/{id}", get(adjustment))
        .route("/v1/settlement/releases/{id}", get(release_record))
        .route("/v1/settlement/batches", post(prepare).get(batches))
        .route("/v1/settlement/batches/{id}", get(batch))
        .route("/v1/settlement/batches/{id}/commands", post(command))
}
