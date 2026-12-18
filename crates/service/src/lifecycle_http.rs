use crate::{
    db::StoreError,
    http::{one_header, principal, ApiError, AppState, Context},
    lifecycle::{self, HistoryEvent, Trace},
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
    lifecycle::{Command, Snapshot},
    valid_idempotency_key,
};
use serde::Deserialize;
use uuid::Uuid;
fn id(value: &str, ctx: Context) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value)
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
async fn read(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
) -> Result<Json<Snapshot>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    Ok(Json(
        lifecycle::get(&s.pool, p, id(&intent, ctx)?)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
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
    Path(intent): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Vec<HistoryEvent>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(page) = query.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    Ok(Json(
        lifecycle::history(
            &s.pool,
            p,
            id(&intent, ctx)?,
            page.after.unwrap_or(0),
            page.limit.unwrap_or(50),
        )
        .await
        .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn command(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(intent): Path<String>,
    body: Result<Json<Command>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    if !p.role.can_command_payment() {
        return Err(ApiError::store(ctx, StoreError::Forbidden));
    }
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
    let (snapshot, replayed) = lifecycle::command(
        &s.pool,
        p,
        id(&intent, ctx)?,
        key,
        &req,
        Trace {
            correlation_id: ctx.correlation_id,
            request_id: ctx.request_id,
        },
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    let mut response = (
        if replayed {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        },
        Json(snapshot),
    )
        .into_response();
    response.headers_mut().insert(
        "idempotency-replayed",
        HeaderValue::from_static(if replayed { "true" } else { "false" }),
    );
    Ok(response)
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/payment-intents/{id}/lifecycle", get(read))
        .route("/v1/payment-intents/{id}/lifecycle/history", get(history))
        .route("/v1/payment-intents/{id}/lifecycle/commands", post(command))
}
