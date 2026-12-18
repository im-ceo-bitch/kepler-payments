//! Offline operator CLI. Never run with the public API's credentials.
use anyhow::{bail, Context, Result};
use kepler_payments_domain::Role;
use kepler_payments_service::{auth, config, db};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pool = config::pool("ADMIN_DATABASE_URL").await?;
    match args.as_slice() {
        [cmd] if cmd == "migrate" => { db::MIGRATOR.run(&pool).await.context("migration failed")?; println!("migrations applied"); }
        [cmd, tenant] if cmd == "tenant-create" => {
            let id = Uuid::parse_str(tenant)?;
            if id.is_nil() { bail!("nil tenant id"); }
            sqlx::query("INSERT INTO kepler_payments.tenants(id) VALUES($1) ON CONFLICT(id) DO NOTHING").bind(id).execute(&pool).await?;
            println!("tenant registered: {id}");
        }
        [cmd, tenant, role, days] if cmd == "credential-issue" => {
            let tenant = Uuid::parse_str(tenant)?;
            let role = Role::parse(role).context("invalid role")?;
            let days: i32 = days.parse()?;
            if !(1..=90).contains(&days) { bail!("credential duration must be 1 to 90 days"); }
            let id = Uuid::new_v4();
            let (token, digest) = auth::issue_secret(id);
            let n = sqlx::query("INSERT INTO kepler_payments.service_credentials(id,tenant_id,role,secret_digest,expires_at) SELECT $1,id,$3,$4,clock_timestamp()+make_interval(days=>$5) FROM kepler_payments.tenants WHERE id=$2 AND enabled")
                .bind(id).bind(tenant).bind(role.as_str()).bind(digest.as_slice()).bind(days).execute(&pool).await?.rows_affected();
            if n != 1 { bail!("enabled tenant not found"); }
            // stdout is the one-time secret delivery channel. Never send to CI logs.
            println!("{token}");
        }
        [cmd,id] if cmd == "credential-revoke" => {
            let id = Uuid::parse_str(id)?;
            let n = sqlx::query("UPDATE kepler_payments.service_credentials SET revoked_at=clock_timestamp() WHERE id=$1 AND revoked_at IS NULL").bind(id).execute(&pool).await?.rows_affected();
            println!("credentials revoked: {n}");
        }
        [cmd, file] if cmd == "provider-register" => {
            let bytes=std::fs::read(file)?;
            if bytes.len()>256*1024 { bail!("manifest too large"); }
            let route:kepler_payments_protocol::Route=serde_json::from_slice(&bytes)?;
            kepler_payments_service::providers::register(&pool,&route).await.map_err(|e|anyhow::anyhow!("provider registration failed: {e:?}"))?;
            println!("provider route registered: {}",route.id);
        }
        [cmd, tenant, route] if cmd == "provider-disable" => {
            kepler_payments_service::providers::disable(&pool,Uuid::parse_str(tenant)?,Uuid::parse_str(route)?).await.map_err(|e|anyhow::anyhow!("provider disable failed: {e:?}"))?;
            println!("provider route disabled");
        }
        _ => bail!("usage: migrate | tenant-create UUID | credential-issue TENANT_UUID intent_reader|intent_writer|ledger_reader|ledger_writer|payment_reader|payment_operator|payment_executor|event_consumer DAYS | credential-revoke UUID | provider-register MANIFEST_JSON | provider-disable TENANT_UUID ROUTE_UUID"),
    }
    Ok(())
}
