use anyhow::{bail, Context, Result};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{ConnectOptions, PgPool};
use std::{env, fs, net::SocketAddr, time::Duration};

pub fn secret(name: &str) -> Result<String> {
    let direct = env::var_os(name);
    let file = env::var_os(format!("{name}_FILE"));
    let value = match (direct, file) {
        (Some(v), None) => v
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid secret encoding for {name}"))?,
        (None, Some(p)) => fs::read_to_string(p)
            .with_context(|| format!("cannot read {name}_FILE"))?
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
        _ => bail!("set exactly one of {name} or {name}_FILE"),
    };
    if value.is_empty() {
        bail!("empty {name}");
    }
    Ok(value)
}
pub fn production() -> Result<bool> {
    match env::var("KEPLER_ENV").as_deref() {
        Ok("local" | "test") if env::var_os("KEPLER_EDGE_DEPLOYMENT").is_some() => {
            bail!("edge deployment requires staging or production")
        }
        Ok("local" | "test" | "staging") => Ok(false),
        Ok("production") => Ok(true),
        _ => bail!("KEPLER_ENV must be local, test, staging or production"),
    }
}
pub fn bind_addr() -> Result<SocketAddr> {
    env::var("KEPLER_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".to_owned())
        .parse()
        .context("invalid KEPLER_BIND")
}
pub async fn pool(secret_name: &str) -> Result<PgPool> {
    let url = secret(secret_name)?;
    let mut opts: PgConnectOptions = url
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid database configuration"))?;
    if production()? || env::var("KEPLER_ENV").as_deref() == Ok("staging") {
        opts = opts.ssl_mode(PgSslMode::VerifyFull);
        if let Some(path) = env::var_os("KEPLER_DB_CA_FILE") {
            opts = opts.ssl_root_cert(path);
        }
    }
    opts = opts.disable_statement_logging();
    let max: u32 = env::var("KEPLER_DB_MAX_CONNECTIONS")
        .unwrap_or_else(|_| "10".into())
        .parse()
        .context("invalid pool size")?;
    if !(1..=100).contains(&max) {
        bail!("pool size must be between 1 and 100");
    }
    PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(opts)
        .await
        .map_err(|_| anyhow::anyhow!("database connection failed"))
}
