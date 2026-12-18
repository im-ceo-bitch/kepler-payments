use kepler_payments_service::{config, db, http};
use tracing_subscriber::EnvFilter;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::new("info"))
        .init();
    let pool = config::pool("DATABASE_URL").await?;
    db::verify_runtime(&pool).await?;
    let listener = tokio::net::TcpListener::bind(config::bind_addr()?).await?;
    tracing::info!("Kepler Payments lifecycle started; money movement disabled");
    axum::serve(listener, http::router(pool))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = sigterm.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
