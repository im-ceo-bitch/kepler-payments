//! Read-only live probe. Does not create a payment or write to the database.
use kepler_payments_client::Client;
use std::{env, fs};
use uuid::Uuid;
fn secret(name: &str) -> Result<String, &'static str> {
    match (env::var_os(name), env::var_os(format!("{name}_FILE"))) {
        (Some(v), None) => v.into_string().map_err(|_| "invalid secret encoding"),
        (None, Some(path)) => fs::read_to_string(path)
            .map(|v| v.trim_end_matches(['\r', '\n']).to_owned())
            .map_err(|_| "cannot read secret file"),
        _ => Err("configure exactly one of the secret or its _FILE variant"),
    }
}
#[tokio::main]
async fn main() {
    if let Err(e) = check().await {
        eprintln!("edge check failed: {e}");
        std::process::exit(1);
    }
}
async fn check() -> Result<(), Box<dyn std::error::Error>> {
    let base = env::var("KEPLER_PAYMENTS_URL").map_err(|_| "KEPLER_PAYMENTS_URL missing")?;
    let tenant = env::var("KEPLER_PAYMENTS_TENANT_ID")
        .map_err(|_| "KEPLER_PAYMENTS_TENANT_ID missing")?
        .parse::<Uuid>()
        .map_err(|_| "invalid tenant ID")?;
    let client = Client::new(
        &base,
        tenant,
        &secret("CF_ACCESS_CLIENT_ID")?,
        &secret("CF_ACCESS_CLIENT_SECRET")?,
        &secret("KEPLER_PAYMENTS_TOKEN")?,
    )?;
    // Optional strict role check; the staging workflow always requires a read-only key.
    if let Ok(expected) = env::var("KEPLER_EDGE_EXPECT_ROLE") {
        if expected != "intent_reader" || client.context(Uuid::new_v4()).await?.role != expected {
            return Err("edge probe requires the expected intent_reader role".into());
        }
    }
    client.check_access_boundary().await?;
    println!("edge check passed: expected tenant and v1 context; both credential layers required; money movement disabled");
    Ok(())
}
