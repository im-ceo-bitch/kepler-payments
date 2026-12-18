use crate::{
    db::StoreError,
    http::{principal, ApiError, AppState, Context},
    reliability,
};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Extension, Json, Router,
};
use kepler_payments_protocol::outbox::{Completion, CompletionOutcome, Delivery};
use uuid::Uuid;

async fn claim(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<Option<Delivery>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    reliability::claim(&s.pool, p)
        .await
        .map(Json)
        .map_err(|e| ApiError::store(ctx, e))
}
async fn finish(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Completion>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    let Json(req) = body.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    reliability::finish(
        &s.pool,
        p,
        id,
        req.lease_id,
        matches!(req.outcome, CompletionOutcome::Acknowledge),
    )
    .await
    .map_err(|e| ApiError::store(ctx, e))?;
    Ok(StatusCode::NO_CONTENT)
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/outbox/claim", post(claim))
        .route("/v1/outbox/{id}/complete", post(finish))
}
