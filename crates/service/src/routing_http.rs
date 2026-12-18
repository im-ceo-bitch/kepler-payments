use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::Trace,
    routing,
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
use kepler_payments_protocol::routing::{Decision, PlanRequest};
use serde::Deserialize;
use uuid::Uuid;

async fn plan(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<PlanRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    let key = one_header(&headers, "idempotency-key")
        .ok_or_else(|| ApiError::store(ctx, StoreError::Invalid))?;
    let Json(req) = body.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    let (decision, replayed) = routing::plan(
        &s.pool,
        p,
        id,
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
        Json(decision),
    )
        .into_response();
    res.headers_mut().insert(
        "idempotency-replayed",
        HeaderValue::from_static(if replayed { "true" } else { "false" }),
    );
    Ok(res)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<i64>,
    limit: Option<i64>,
}
async fn history(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
    page: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Vec<Decision>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    let Query(page) = page.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    routing::history(
        &s.pool,
        p,
        id,
        page.after.unwrap_or(0),
        page.limit.unwrap_or(1),
    )
    .await
    .map(Json)
    .map_err(|e| ApiError::store(ctx, e))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/payment-intents/{id}/routing/plan", post(plan))
        .route("/v1/payment-intents/{id}/routing/decisions", get(history))
}
