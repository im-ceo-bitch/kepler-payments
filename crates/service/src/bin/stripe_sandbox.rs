//! Explicit offline Stripe sandbox operator. Never included in the production image.
#![forbid(unsafe_code)]
use anyhow::{bail, Context, Result};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
    Router,
};
use kepler_payments_domain::lifecycle::{OperationKind, Phase};
use kepler_payments_protocol::{routing::RoutedInstrument, InstrumentRef, Method};
use kepler_payments_service::reliability;
use kepler_payments_service::{
    adapter_engine::{self, Execution},
    auth, config, db,
    lifecycle::{self, Trace},
    providers,
};
use kepler_payments_stripe::{self as stripe, StripeSandbox};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

fn parse_id(value: &str) -> Result<Uuid> {
    let id = Uuid::parse_str(value).context("invalid UUID")?;
    if id.is_nil() {
        bail!("nil UUID");
    }
    Ok(id)
}

#[tokio::main]
async fn main() -> Result<()> {
    if config::production()? {
        bail!("Stripe sandbox is forbidden in production");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [cmd, tenant, route, account] = args.as_slice() {
        if cmd == "route-json" {
            let route = stripe::route(parse_id(tenant)?, parse_id(route)?, account.clone())
                .map_err(|_| anyhow::anyhow!("invalid sandbox route"))?;
            println!("{}", serde_json::to_string_pretty(&route)?);
            return Ok(());
        }
    }

    if let [cmd, route] = args.as_slice() {
        if cmd == "preflight" {
            return preflight(parse_id(route)?).await;
        }
        if matches!(cmd.as_str(), "serve-webhooks" | "recover") {
            return run_reliability(cmd, parse_id(route)?).await;
        }
    }
    let [cmd, route, intent, operation, correlation, tail @ ..] = args.as_slice() else {
        bail!("usage: route-json TENANT_UUID ROUTE_UUID STRIPE_ACCOUNT_ID | dispatch ROUTE_UUID INTENT_UUID OPERATION_UUID CORRELATION_UUID [DECISION_UUID_FOR_AUTHORIZE] | lookup ROUTE_UUID INTENT_UUID OPERATION_UUID CORRELATION_UUID | preflight ROUTE_UUID | serve-webhooks ROUTE_UUID | recover ROUTE_UUID");
    };
    if !matches!(cmd.as_str(), "dispatch" | "lookup")
        || tail.len() > 1
        || (cmd == "lookup" && !tail.is_empty())
    {
        bail!("unknown command");
    }
    let routing_decision_id = tail.first().map(|id| parse_id(id)).transpose()?;
    let route_id = parse_id(route)?;
    let intent_id = parse_id(intent)?;
    let operation_id = parse_id(operation)?;
    let correlation_id = parse_id(correlation)?;
    let (pool, principal, token) = sandbox_operator().await?;
    drop(token);
    let registered = providers::get_for_executor(&pool, principal, route_id)
        .await
        .map_err(|e| anyhow::anyhow!("route unavailable: {e:?}"))?;
    if cmd == "dispatch" && registered.disabled_at.is_some() {
        bail!("route disabled");
    }
    let snapshot = lifecycle::get(&pool, principal, intent_id)
        .await
        .map_err(|e| anyhow::anyhow!("intent unavailable: {e:?}"))?;
    let op = snapshot
        .last_operation
        .as_ref()
        .filter(|op| op.id == operation_id)
        .context("operation not found")?;
    if cmd == "dispatch" && op.phase != Phase::Queued {
        bail!("only a queued operation may dispatch");
    }
    if cmd == "lookup"
        && !matches!(
            op.phase,
            Phase::InFlight | Phase::RequiresAction | Phase::Unknown
        )
    {
        bail!("only an active claimed operation may be looked up");
    }

    let instrument = if cmd == "dispatch" && op.kind == OperationKind::Authorize {
        if routing_decision_id.is_none() {
            bail!("initial authorization requires a routing decision UUID");
        }
        let pm = config::secret("KEPLER_STRIPE_PAYMENT_METHOD")?;
        if !stripe::valid_payment_method(&pm) {
            bail!("a Stripe PaymentMethod reference is required");
        }
        Some(
            RoutedInstrument::new(
                route_id,
                routing_decision_id.context("decision required")?,
                InstrumentRef::new(pm)
                    .map_err(|_| anyhow::anyhow!("invalid PaymentMethod reference"))?,
            )
            .map_err(|_| anyhow::anyhow!("invalid routed instrument"))?,
        )
    } else {
        if std::env::var_os("KEPLER_STRIPE_PAYMENT_METHOD").is_some()
            || std::env::var_os("KEPLER_STRIPE_PAYMENT_METHOD_FILE").is_some()
        {
            bail!("remove PaymentMethod configuration for capture, cancel, and lookup");
        }
        None
    };
    let secret = config::secret("KEPLER_STRIPE_SECRET")?;
    let adapter = StripeSandbox::connect(registered.route(), &secret)
        .await
        .map_err(|err| {
            anyhow::anyhow!("Stripe sandbox account verification failed: {:?}", err.code)
        })?;
    drop(secret);
    let job = Execution {
        principal,
        intent: intent_id,
        operation: operation_id,
        method: Method::Card,
        routing_decision_id,
        trace: Trace {
            correlation_id,
            request_id: Uuid::new_v4(),
        },
    };
    let snapshot = if cmd == "dispatch" {
        adapter_engine::dispatch(&pool, &adapter, job, instrument).await
    } else {
        adapter_engine::reconcile(&pool, &adapter, job).await
    }
    .map_err(|err| {
        anyhow::anyhow!(
            "operation not completed locally: {err:?}; read lifecycle before taking further action"
        )
    })?;
    println!("{}", serde_json::to_string_pretty(&snapshot)?);
    if snapshot
        .last_operation
        .as_ref()
        .is_some_and(|op| op.phase.active())
    {
        bail!("operation remains unresolved; do not repeat dispatch or switch providers");
    }
    Ok(())
}

/// All commands which may contact Stripe use the same least-privilege and
/// environment checks, including a read-only account preflight.
async fn sandbox_operator() -> Result<(PgPool, auth::Principal, String)> {
    if config::production()? {
        bail!("sandbox forbidden in production");
    }
    let pool = config::pool("DATABASE_URL").await?;
    db::verify_runtime(&pool).await?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .map_err(|_| anyhow::anyhow!("cannot verify sandbox database identity"))?;
    if !database.ends_with("_test") && !database.ends_with("_sandbox") {
        bail!("a dedicated *_test or *_sandbox database is mandatory");
    }
    let token = config::secret("KEPLER_EXECUTOR_TOKEN")?;
    let principal = auth::authenticate(&pool, &token)
        .await
        .map_err(|_| anyhow::anyhow!("executor authentication failed"))?;
    if !principal.role.can_execute_payment() {
        bail!("payment_executor credential required");
    }
    Ok((pool, principal, token))
}

/// Read-only account verification. This cannot claim an operation, post a
/// journal, probe write permissions or report live readiness. A failed check
/// produces no successful JSON report.
async fn preflight(route_id: Uuid) -> Result<()> {
    let (pool, principal, token) = sandbox_operator().await?;
    drop(token);
    let registered = providers::get_for_executor(&pool, principal, route_id)
        .await
        .map_err(|_| anyhow::anyhow!("sandbox route unavailable"))?;
    if registered.disabled_at.is_some() {
        bail!("route disabled");
    }
    let secret = config::secret("KEPLER_STRIPE_SECRET")?;
    // This is an authenticated GET /v1/account with a test-mode credential.
    let adapter = StripeSandbox::connect(registered.route(), &secret)
        .await
        .map_err(|err| anyhow::anyhow!("sandbox account preflight failed: {:?}", err.code))?;
    drop(secret);
    use kepler_payments_protocol::PaymentAdapter;
    // Re-read local configuration after network I/O. A concurrent disable is
    // a failed preflight, not a positive assertion about stale state.
    let current = providers::get_for_executor(&pool, principal, route_id)
        .await
        .map_err(|_| anyhow::anyhow!("sandbox route unavailable after account check"))?;
    if current.disabled_at.is_some() || current.route() != *adapter.route() {
        bail!("route changed during preflight");
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "tenant_id": principal.tenant_id,
            "route_id": route_id,
            "environment": "sandbox",
            "api_version": stripe::API_VERSION,
            "account_verified": true,
            "runtime_database_verified": true,
            "adapter_contract_verified": true,
            "write_permissions_verified": false,
            "external_payment_test_completed": false,
            "money_movement_enabled": false
        }))?
    );
    Ok(())
}

// Isolated sandbox listener: never mounted on the default service.
#[derive(Clone)]
struct Worker {
    pool: PgPool,
    adapter: Arc<StripeSandbox>,
    token: Arc<str>,
}
impl Worker {
    async fn principal(&self) -> std::result::Result<auth::Principal, auth::AuthError> {
        auth::authenticate(&self.pool, &self.token).await
    }
    async fn run(self) {
        loop {
            match self.principal().await {
                Ok(p) => {
                    if reliability::recover_one(&self.pool, p, self.adapter.as_ref())
                        .await
                        .is_err()
                    {
                        tracing::warn!("sandbox recovery poll failed; claims retained");
                    }
                }
                Err(_) => tracing::warn!("sandbox recovery credentials unavailable"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
async fn callback(State(w): State<Worker>, headers: HeaderMap, raw: Bytes) -> StatusCode {
    let p = match w.principal().await {
        Ok(p) => p,
        Err(auth::AuthError::Invalid) => return StatusCode::UNAUTHORIZED,
        Err(auth::AuthError::Database) => return StatusCode::SERVICE_UNAVAILABLE,
    };
    // Only the original signature field is forwarded. Duplicate header lines
    // are preserved so the verifier can reject ambiguous inputs.
    let signatures: Vec<(&str, &[u8])> = headers
        .get_all("stripe-signature")
        .iter()
        .map(|v| ("stripe-signature", v.as_bytes()))
        .collect();
    match reliability::receive(
        &w.pool,
        p,
        w.adapter.as_ref(),
        &raw,
        &signatures,
        Uuid::new_v4(),
    )
    .await
    {
        Ok(_) => StatusCode::OK,
        Err(db::StoreError::Database) => StatusCode::SERVICE_UNAVAILABLE,
        Err(db::StoreError::Conflict) => StatusCode::CONFLICT,
        Err(_) => StatusCode::BAD_REQUEST,
    }
}

async fn run_reliability(cmd: &str, route_id: Uuid) -> Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter("info")
        .init();
    let (pool, p, token) = sandbox_operator().await?;
    let registered = providers::get_for_executor(&pool, p, route_id)
        .await
        .map_err(|_| anyhow::anyhow!("route unavailable"))?;
    let secret = config::secret("KEPLER_STRIPE_SECRET")?;
    let mut adapter = StripeSandbox::connect(registered.route(), &secret)
        .await
        .map_err(|_| anyhow::anyhow!("sandbox account verification failed"))?;
    drop(secret);
    if cmd == "serve-webhooks" {
        let current = config::secret("KEPLER_STRIPE_WEBHOOK_SECRET")?;
        let previous = if std::env::var_os("KEPLER_STRIPE_PREVIOUS_WEBHOOK_SECRET").is_some()
            || std::env::var_os("KEPLER_STRIPE_PREVIOUS_WEBHOOK_SECRET_FILE").is_some()
        {
            Some(config::secret("KEPLER_STRIPE_PREVIOUS_WEBHOOK_SECRET")?)
        } else {
            None
        };
        adapter = adapter
            .with_webhook_secrets(&current, previous.as_deref())
            .map_err(|_| anyhow::anyhow!("invalid sandbox webhook signing secret"))?;
    }
    let worker = Worker {
        pool,
        adapter: Arc::new(adapter),
        token: Arc::from(token),
    };
    if cmd == "recover" {
        tokio::select! {_ = worker.run()=>{}, _ = tokio::signal::ctrl_c()=>{}}
    } else {
        let app = Router::new()
            .route("/v1/webhooks/stripe", post(callback))
            .layer(DefaultBodyLimit::max(256 * 1024))
            .with_state(worker.clone());
        let listener = tokio::net::TcpListener::bind(config::bind_addr()?).await?;
        tracing::info!("isolated Stripe sandbox webhook listener started");
        tokio::select! {
            _=worker.run()=>{},
            result=axum::serve(listener,app).with_graceful_shutdown(async {let _=tokio::signal::ctrl_c().await;})=>{result?;}
        }
    }
    Ok(())
}
