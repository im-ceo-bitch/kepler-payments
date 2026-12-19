use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    travel,
};
use axum::{
    extract::{
        rejection::{JsonRejection, QueryRejection},
        DefaultBodyLimit, Path, Query, State,
    },
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use kepler_payments_domain::{travel::*, valid_idempotency_key};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
fn error(ctx: Context, e: StoreError) -> ApiError {
    if matches!(e, StoreError::StateConflict) {
        ApiError::new(
            ctx,
            StatusCode::CONFLICT,
            "travel_state_conflict",
            "Travel schedule or evidence state does not permit this operation",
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

async fn create(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateTravel>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    travel::create(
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

async fn issue(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<IssueRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    travel::issue(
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

async fn reduce(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<ReductionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    travel::reduce(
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

async fn report(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    body: Result<Json<ServiceReportRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    travel::report(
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

async fn booking(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
) -> Result<Json<TravelView>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    travel::get(&s.pool, p, id(&value, ctx)?)
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventQuery {
    after: Option<Uuid>,
    limit: Option<i64>,
}
async fn events(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(value): Path<String>,
    query: Result<Query<EventQuery>, QueryRejection>,
) -> Result<Json<Vec<TravelEvent>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(q) = query.map_err(|_| error(ctx, StoreError::Invalid))?;
    travel::events(&s.pool, p, id(&value, ctx)?, q.after, q.limit.unwrap_or(5))
        .await
        .map(Json)
        .map_err(|e| error(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/travel/contracts",
            post(create).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route("/v1/travel/bookings/{id}", get(booking))
        .route("/v1/travel/bookings/{id}/attempts", post(issue))
        .route("/v1/travel/bookings/{id}/reductions", post(reduce))
        .route("/v1/travel/bookings/{id}/service-reports", post(report))
        .route("/v1/travel/bookings/{id}/events", get(events))
}
