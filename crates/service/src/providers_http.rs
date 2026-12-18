use crate::{
    db::StoreError,
    http::{principal, ApiError, AppState, Context},
    providers::{self, ProviderView},
};
use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::HeaderMap,
    routing::get,
    Extension, Json, Router,
};
use serde::Deserialize;
use uuid::Uuid;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<Uuid>,
    limit: Option<i64>,
}
async fn list(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Vec<ProviderView>>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let Query(page) = query.map_err(|_| ApiError::store(ctx, StoreError::Invalid))?;
    Ok(Json(
        providers::list(&s.pool, p, page.after, page.limit.unwrap_or(2))
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
pub fn routes() -> Router<AppState> {
    Router::new().route("/v1/providers", get(list))
}
