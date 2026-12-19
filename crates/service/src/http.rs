use crate::{
    auth::{self, AuthError, Principal},
    db::{self, StoreError},
};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use kepler_payments_domain::{valid_idempotency_key, CreateIntent};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
}
#[derive(Clone, Copy)]
pub(crate) struct Context {
    pub(crate) correlation_id: Uuid,
    pub(crate) request_id: Uuid,
}
pub(crate) struct ApiError {
    ctx: Context,
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}
impl ApiError {
    pub(crate) fn new(
        ctx: Context,
        status: StatusCode,
        code: &'static str,
        message: &'static str,
    ) -> Self {
        Self {
            ctx,
            status,
            code,
            message,
        }
    }
    pub(crate) fn store(ctx: Context, e: StoreError) -> Self {
        match e {
            StoreError::Conflict => Self::new(
                ctx,
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "Key already used with a different request",
            ),
            StoreError::StateConflict => Self::new(
                ctx,
                StatusCode::CONFLICT,
                "payment_state_conflict",
                "Operation not allowed in current payment state",
            ),
            StoreError::NotFound => Self::new(
                ctx,
                StatusCode::NOT_FOUND,
                "not_found",
                "Resource not found",
            ),
            StoreError::Forbidden => {
                Self::new(ctx, StatusCode::FORBIDDEN, "forbidden", "Permission denied")
            }
            StoreError::Invalid => Self::new(
                ctx,
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "Invalid request",
            ),
            StoreError::Database => Self::new(
                ctx,
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "Retry with the same idempotency key",
            ),
        }
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(json!({"error":{"code":self.code,"message":self.message},"correlation_id":self.ctx.correlation_id,"request_id":self.ctx.request_id}))).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert("www-authenticate", HeaderValue::from_static("Bearer"));
        }
        if self.status == StatusCode::TOO_MANY_REQUESTS {
            response
                .headers_mut()
                .insert("retry-after", HeaderValue::from_static("60"));
        }
        response
    }
}
pub(crate) fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let all = headers.get_all(name);
    let mut vals = all.iter();
    let value = vals.next()?.to_str().ok()?;
    if vals.next().is_some() {
        return None;
    }
    Some(value)
}
async fn context(mut req: Request, next: Next) -> Response {
    let request_id = Uuid::new_v4();
    let given = req.headers().contains_key("x-correlation-id");
    let parsed = one_header(req.headers(), "x-correlation-id")
        .and_then(|v| Uuid::parse_str(v).ok())
        .filter(|v| !v.is_nil());
    let ctx = Context {
        correlation_id: parsed.unwrap_or(request_id),
        request_id,
    };
    let started = std::time::Instant::now();
    let mut response = if given && parsed.is_none() {
        ApiError::new(
            ctx,
            StatusCode::BAD_REQUEST,
            "invalid_correlation_id",
            "Expected one non-nil UUID",
        )
        .into_response()
    } else {
        req.extensions_mut().insert(ctx);
        next.run(req).await
    };
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&request_id.to_string()).expect("UUID header"),
    );
    response.headers_mut().insert(
        "x-correlation-id",
        HeaderValue::from_str(&ctx.correlation_id.to_string()).expect("UUID header"),
    );
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    tracing::info!(%request_id, correlation_id=%ctx.correlation_id, status=response.status().as_u16(), elapsed_ms=started.elapsed().as_millis() as u64, "http_request");
    response
}
pub(crate) async fn principal(
    pool: &PgPool,
    headers: &HeaderMap,
    ctx: Context,
) -> Result<Principal, ApiError> {
    let invalid = || {
        ApiError::new(
            ctx,
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Valid service credential required",
        )
    };
    let token = one_header(headers, "authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(invalid)?;
    let p = auth::authenticate(pool, token).await.map_err(|e| match e {
        AuthError::Invalid => invalid(),
        AuthError::Database => ApiError::store(ctx, StoreError::Database),
    })?;
    if !auth::consume_request_budget(pool, p)
        .await
        .map_err(|_| ApiError::store(ctx, StoreError::Database))?
    {
        return Err(ApiError::new(
            ctx,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Authenticated request budget exhausted",
        ));
    }
    Ok(p)
}
async fn live() -> Json<serde_json::Value> {
    Json(json!({"status":"ok"}))
}
async fn ready(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
) -> Result<Json<serde_json::Value>, ApiError> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        db::verify_migration_history(&s.pool),
    )
    .await
    {
        Ok(Ok(())) => Ok(Json(json!({"status":"ok"}))),
        _ => Err(ApiError::store(ctx, StoreError::Database)),
    }
}
async fn context_info(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let capabilities = p.role.capabilities();
    Ok(Json(
        json!({"tenant_id":p.tenant_id,"role":p.role.as_str(),"api_version":"v1","capabilities":capabilities,"money_movement_enabled":false}),
    ))
}
async fn create(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    body: Result<Json<CreateIntent>, JsonRejection>,
) -> Result<Response, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    if !p.role.can_write() {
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
    let (intent, replayed) = db::create(&s.pool, p, key, &req, ctx.correlation_id, ctx.request_id)
        .await
        .map_err(|e| ApiError::store(ctx, e))?;
    let mut response = (
        if replayed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(intent),
    )
        .into_response();
    response.headers_mut().insert(
        "idempotency-replayed",
        HeaderValue::from_static(if replayed { "true" } else { "false" }),
    );
    Ok(response)
}
async fn read(
    State(s): State<AppState>,
    Extension(ctx): Extension<Context>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<kepler_payments_domain::Intent>, ApiError> {
    let p = principal(&s.pool, &headers, ctx).await?;
    let id = Uuid::parse_str(&id)
        .map_err(|_| ApiError::new(ctx, StatusCode::BAD_REQUEST, "invalid_id", "Expected UUID"))?;
    Ok(Json(
        db::get(&s.pool, p, id)
            .await
            .map_err(|e| ApiError::store(ctx, e))?,
    ))
}
async fn not_found(Extension(ctx): Extension<Context>) -> ApiError {
    ApiError::new(
        ctx,
        StatusCode::NOT_FOUND,
        "not_found",
        "Resource not found",
    )
}
async fn method_not_allowed(Extension(ctx): Extension<Context>) -> ApiError {
    ApiError::new(
        ctx,
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "Method not allowed",
    )
}
pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .route("/v1/context", get(context_info))
        .route("/v1/payment-intents", axum::routing::post(create))
        .route("/v1/payment-intents/{id}", get(read))
        .merge(crate::ledger_http::routes())
        .merge(crate::lifecycle_http::routes())
        .merge(crate::providers_http::routes())
        .merge(crate::reliability_http::routes())
        .merge(crate::routing_http::routes())
        .merge(crate::fx_http::routes())
        .merge(crate::settlement_http::routes())
        .merge(crate::travel_http::routes())
        .merge(crate::refund_http::routes())
        .merge(crate::merchant_http::routes())
        .merge(crate::checkout_http::routes())
        .merge(crate::risk_http::routes())
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn(context))
        .with_state(AppState { pool })
}
