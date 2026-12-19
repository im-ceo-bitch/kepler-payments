use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    merchant,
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
use chrono::NaiveDate;
use kepler_payments_domain::{merchant::*, valid_idempotency_key};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

fn error(ctx: Context, e: StoreError) -> ApiError {
    if matches!(e, StoreError::StateConflict) {
        ApiError::new(
            ctx,
            StatusCode::CONFLICT,
            "merchant_state_conflict",
            "Organization state, policy or review does not permit this operation",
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
        .ok_or_else(|| error(ctx, StoreError::Invalid))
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
fn query<T>(q: Result<Query<T>, QueryRejection>, ctx: Context) -> Result<T, ApiError> {
    q.map(|Query(v)| v)
        .map_err(|_| error(ctx, StoreError::Invalid))
}
fn trace(ctx: Context) -> Trace {
    Trace {
        correlation_id: ctx.correlation_id,
        request_id: ctx.request_id,
    }
}
fn written<T: Serialize>((v, replay): (T, bool)) -> Response {
    let mut res = (
        if replay {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(v),
    )
        .into_response();
    res.headers_mut().insert(
        "idempotency-replayed",
        HeaderValue::from_static(if replay { "true" } else { "false" }),
    );
    res
}
async fn register_merchant(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<Registration>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::register(
        &s.pool,
        p,
        Kind::Merchant,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn register_partner(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<Registration>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::register(
        &s.pool,
        p,
        Kind::Partner,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn command_merchant(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<Command>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::command(
        &s.pool,
        p,
        Kind::Merchant,
        p.tenant_id,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn command_partner(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<Command>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::command(
        &s.pool,
        p,
        Kind::Partner,
        id(&value, ctx)?,
        key(&headers, ctx)?,
        &payload(body, ctx)?,
        trace(ctx),
    )
    .await
    .map(written)
    .map_err(|e| error(ctx, e))
}
async fn get_merchant(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<Organization>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::get(&s.pool, p, Kind::Merchant, p.tenant_id)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn get_partner(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<Organization>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::get(&s.pool, p, Kind::Partner, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    after: Option<i64>,
    limit: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    after: Option<Uuid>,
    limit: Option<i64>,
}
async fn history_merchant(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<Cursor>, QueryRejection>,
) -> Result<Json<Vec<Organization>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let q = query(q, ctx)?;
    merchant::history(
        &s.pool,
        p,
        Kind::Merchant,
        p.tenant_id,
        q.after.unwrap_or(0),
        q.limit.unwrap_or(8),
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
async fn history_partner(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    q: Result<Query<Cursor>, QueryRejection>,
) -> Result<Json<Vec<Organization>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let q = query(q, ctx)?;
    merchant::history(
        &s.pool,
        p,
        Kind::Partner,
        id(&value, ctx)?,
        q.after.unwrap_or(0),
        q.limit.unwrap_or(8),
    )
    .await
    .map(Json)
    .map_err(|e| error(ctx, e))
}
async fn list_partners(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<List>, QueryRejection>,
) -> Result<Json<Vec<Organization>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let q = query(q, ctx)?;
    merchant::partners(&s.pool, p, q.after, q.limit.unwrap_or(8))
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Period {
    from: NaiveDate,
    until: NaiveDate,
}
async fn report_merchant(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<Period>, QueryRejection>,
) -> Result<Json<MerchantReport>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let q = query(q, ctx)?;
    merchant::report_merchant(&s.pool, p, q.from, q.until)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn report_partner(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<PartnerReport>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::report_partner(&s.pool, p, Some(id(&value, ctx)?))
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn self_identity(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<PartnerIdentity>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::identity(&s.pool, p)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn self_report(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<PartnerReport>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    merchant::report_partner(&s.pool, p, None)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
async fn self_events(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    q: Result<Query<Cursor>, QueryRejection>,
) -> Result<Json<PartnerFeed>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let q = query(q, ctx)?;
    merchant::events(&s.pool, p, q.after.unwrap_or(0), q.limit.unwrap_or(20))
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/merchants", post(register_merchant).get(get_merchant))
        .route("/v1/merchants/commands", post(command_merchant))
        .route("/v1/merchants/history", get(history_merchant))
        .route("/v1/merchants/report", get(report_merchant))
        .route("/v1/partners", post(register_partner).get(list_partners))
        .route("/v1/partners/{id}", get(get_partner))
        .route("/v1/partners/{id}/commands", post(command_partner))
        .route("/v1/partners/{id}/history", get(history_partner))
        .route("/v1/partners/{id}/report", get(report_partner))
        .route("/v1/partners/self", get(self_identity))
        .route("/v1/partners/self/report", get(self_report))
        .route("/v1/partners/self/events", get(self_events))
}
