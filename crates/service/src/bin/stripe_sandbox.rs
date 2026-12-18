//! Explicit offline Stripe sandbox operator. Never included in the production image.
#![forbid(unsafe_code)]
use anyhow::{bail, Context, Result};
use kepler_payments_domain::lifecycle::{OperationKind, Phase};
use kepler_payments_protocol::{InstrumentRef, Method};
use kepler_payments_service::{
    adapter_engine::{self, Execution},
    auth, config, db,
    lifecycle::{self, Trace},
    providers,
};
use kepler_payments_stripe::{self as stripe, StripeSandbox};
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

    let [cmd, route, intent, operation, correlation] = args.as_slice() else {
        bail!("usage: route-json TENANT_UUID ROUTE_UUID STRIPE_ACCOUNT_ID | dispatch ROUTE_UUID INTENT_UUID OPERATION_UUID CORRELATION_UUID | lookup ROUTE_UUID INTENT_UUID OPERATION_UUID CORRELATION_UUID");
    };
    if !matches!(cmd.as_str(), "dispatch" | "lookup") {
        bail!("unknown command");
    }
    let route_id = parse_id(route)?;
    let intent_id = parse_id(intent)?;
    let operation_id = parse_id(operation)?;
    let correlation_id = parse_id(correlation)?;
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
    drop(token);
    if !principal.role.can_execute_payment() {
        bail!("payment_executor credential required");
    }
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
        let pm = config::secret("KEPLER_STRIPE_PAYMENT_METHOD")?;
        if !stripe::valid_payment_method(&pm) {
            bail!("a Stripe PaymentMethod reference is required");
        }
        Some(
            InstrumentRef::new(pm)
                .map_err(|_| anyhow::anyhow!("invalid PaymentMethod reference"))?,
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
