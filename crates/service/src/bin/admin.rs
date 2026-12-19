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
            if role == Role::PartnerReader { bail!("use partner-credential-issue with explicit partner UUID"); }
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
        [cmd,tenant,partner,days] if cmd == "partner-credential-issue" => {
            let tenant=Uuid::parse_str(tenant)?;
            let partner=Uuid::parse_str(partner)?;
            let days:i32=days.parse()?;
            if tenant.is_nil()||partner.is_nil()||!(1..=90).contains(&days) { bail!("invalid partner credential scope or duration"); }
            let id=Uuid::new_v4();
            let (token,digest)=auth::issue_secret(id);
            let n=sqlx::query("INSERT INTO kepler_payments.service_credentials(id,tenant_id,role,secret_digest,expires_at,partner_id) SELECT $1,id,'partner_reader',$4,clock_timestamp()+make_interval(days=>$5),$3 FROM kepler_payments.tenants WHERE id=$2 AND enabled").bind(id).bind(tenant).bind(partner).bind(digest.as_slice()).bind(days).execute(&pool).await?.rows_affected();
            if n!=1 { bail!("enabled tenant not found"); }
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
        [cmd,tenant,route,file] if cmd=="routing-policy-publish" => {
            let bytes=std::fs::read(file)?;
            if bytes.len()>16*1024 {bail!("policy too large");}
            let policy:kepler_payments_protocol::routing::Policy=serde_json::from_slice(&bytes)?;
            let result=kepler_payments_service::routing::publish_policy(&pool,Uuid::parse_str(tenant)?,Uuid::parse_str(route)?,&policy).await.map_err(|e|anyhow::anyhow!("policy publication failed: {e:?}"))?;
            println!("{}",serde_json::to_string(&result)?);
        }
        [cmd,tenant,route,file] if cmd=="routing-health-report" => {
            let bytes=std::fs::read(file)?;
            if bytes.len()>16*1024 {bail!("health report too large");}
            let health:kepler_payments_protocol::routing::HealthReport=serde_json::from_slice(&bytes)?;
            let result=kepler_payments_service::routing::report_health(&pool,Uuid::parse_str(tenant)?,Uuid::parse_str(route)?,&health).await.map_err(|e|anyhow::anyhow!("health report failed: {e:?}"))?;
            println!("{}",serde_json::to_string(&result)?);
        }
        [cmd,tenant,file] if cmd=="fx-rate-publish" => {
            let bytes=std::fs::read(file)?;
            if bytes.len()>16*1024 {bail!("rate publication too large");}
            let rate:kepler_payments_domain::fx::RatePublication=serde_json::from_slice(&bytes)?;
            let (result,replayed)=kepler_payments_service::fx::publish_rate(&pool,Uuid::parse_str(tenant)?,&rate).await.map_err(|e|anyhow::anyhow!("FX rate publication failed: {e:?}"))?;
            println!("{}",serde_json::to_string(&serde_json::json!({"rate":result,"replayed":replayed}))?);
        }
        [cmd,tenant,currency,account] if cmd=="fx-clearing-register" => {
            let currency:kepler_payments_domain::Currency=serde_json::from_value(serde_json::json!(currency))?;
            kepler_payments_service::fx::register_clearing(&pool,Uuid::parse_str(tenant)?,currency,Uuid::parse_str(account)?).await.map_err(|e|anyhow::anyhow!("FX clearing registration failed: {e:?}"))?;
            println!("FX clearing account registered");
        }
        [cmd,tenant,file] if cmd=="risk-policy-publish" => {
            let bytes=std::fs::read(file)?;
            if bytes.len()>16*1024 {bail!("risk policy too large");}
            let policy:kepler_payments_protocol::risk::Policy=serde_json::from_slice(&bytes)?;
            let id=kepler_payments_service::risk::publish_policy(&pool,Uuid::parse_str(tenant)?,&policy).await.map_err(|e|anyhow::anyhow!("risk policy publication failed: {e:?}"))?;
            println!("risk policy published: {id}");
        }
        _ => bail!("usage: migrate | tenant-create UUID | credential-issue TENANT_UUID intent_reader|intent_writer|ledger_reader|ledger_writer|payment_reader|payment_operator|payment_executor|event_consumer|fx_reader|fx_quoter|fx_poster|settlement_reader|settlement_operator|settlement_approver|settlement_recorder|travel_reader|travel_operator|refund_reader|refund_operator|refund_approver|refund_recorder|merchant_reader|merchant_operator|merchant_reviewer|checkout_reader|checkout_operator|financial_analyst|risk_reviewer|risk_approver|reconciliation_importer|financial_auditor DAYS | partner-credential-issue TENANT_UUID PARTNER_UUID DAYS | credential-revoke UUID | provider-register MANIFEST_JSON | provider-disable TENANT_UUID ROUTE_UUID | routing-policy-publish TENANT_UUID ROUTE_UUID POLICY_JSON | routing-health-report TENANT_UUID ROUTE_UUID HEALTH_JSON | fx-rate-publish TENANT_UUID RATE_JSON | fx-clearing-register TENANT_UUID CURRENCY ACCOUNT_UUID | risk-policy-publish TENANT_UUID POLICY_JSON"),
    }
    Ok(())
}
