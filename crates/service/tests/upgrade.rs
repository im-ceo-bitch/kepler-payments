//! Isolated upgrade rehearsal; never point this at an existing environment.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use kepler_payments_domain::{CreateIntent, Currency, MinorUnits, Money, Role};
use kepler_payments_service::{auth, db, http};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn health(app: &Router, path: &str) -> StatusCode {
    app.clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
#[ignore = "requires a new isolated CI upgrade database; CI invokes explicitly"]
async fn upgrade_from_block_12_preserves_draft_and_outbox() {
    assert_eq!(std::env::var("KEPLER_ENV").as_deref(), Ok("test"));
    let url = std::env::var("ADMIN_UPGRADE_DATABASE_URL").expect("isolated upgrade URL");
    assert!(
        url.starts_with("postgres://kepler_owner:")
            && url.ends_with("@localhost:5432/kepler_upgrade_test")
    );
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let empty: bool = sqlx::query_scalar("SELECT current_database()='kepler_upgrade_test' AND to_regnamespace('kepler_payments') IS NULL AND to_regclass('public._sqlx_migrations') IS NULL")
        .fetch_one(&pool).await.unwrap();
    assert!(empty, "upgrade rehearsal must start with an empty database");
    db::MIGRATOR.run_to(12, &pool).await.unwrap();
    let tenant = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let (_, digest) = auth::issue_secret(actor);
    sqlx::query("INSERT INTO kepler_payments.tenants(id) VALUES($1)")
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO kepler_payments.service_credentials(id,tenant_id,role,secret_digest,expires_at) VALUES($1,$2,'intent_writer',$3,clock_timestamp()+interval '1 day')")
        .bind(actor).bind(tenant).bind(digest.as_slice()).execute(&pool).await.unwrap();
    let principal = auth::Principal {
        actor_id: actor,
        tenant_id: tenant,
        role: Role::IntentWriter,
    };
    let req = CreateIntent {
        booking_id: Uuid::new_v4(),
        money: Money {
            currency: Currency::Usd,
            amount_minor: MinorUnits::new(150000).unwrap(),
        },
    };
    let (before, replayed) = db::create(
        &pool,
        principal,
        "upgrade-fixture",
        &req,
        Uuid::new_v4(),
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    assert!(!replayed);
    let old_event: Uuid =
        sqlx::query_scalar("SELECT id FROM kepler_payments.outbox_events WHERE tenant_id=$1")
            .bind(tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(db::verify_migration_history(&pool).await.is_err());
    db::MIGRATOR.run(&pool).await.unwrap();
    db::MIGRATOR.run(&pool).await.unwrap();
    db::verify_migration_history(&pool).await.unwrap();
    let (after, replayed) = db::create(
        &pool,
        principal,
        "upgrade-fixture",
        &req,
        Uuid::new_v4(),
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    assert!(replayed);
    assert_eq!(before, after);
    let events: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM kepler_payments.outbox_events WHERE tenant_id=$1")
            .bind(tenant)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(events, vec![old_event]);
    let audits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM kepler_payments.audit_events WHERE tenant_id=$1")
            .bind(tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audits, 1);
    let journals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(journals, 0);
    let app = http::router(pool.clone());
    assert_eq!(health(&app, "/health/ready").await, StatusCode::OK);
    // Deliberately damage only this disposable migration metadata, then restore it.
    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM public._sqlx_migrations WHERE version=14")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("UPDATE public._sqlx_migrations SET checksum=decode('00','hex') WHERE version=14")
        .execute(&pool)
        .await
        .unwrap();
    let mismatch_rejected = db::verify_migration_history(&pool).await.is_err();
    let not_ready = health(&app, "/health/ready").await;
    let still_alive = health(&app, "/health/live").await;
    sqlx::query("UPDATE public._sqlx_migrations SET checksum=$1 WHERE version=14")
        .bind(checksum)
        .execute(&pool)
        .await
        .unwrap();
    assert!(mismatch_rejected);
    assert_eq!(not_ready, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(still_alive, StatusCode::OK);
    sqlx::query("UPDATE public._sqlx_migrations SET success=false WHERE version=14")
        .execute(&pool)
        .await
        .unwrap();
    let dirty_rejected = db::verify_migration_history(&pool).await.is_err();
    sqlx::query("UPDATE public._sqlx_migrations SET success=true WHERE version=14")
        .execute(&pool)
        .await
        .unwrap();
    assert!(dirty_rejected);
    db::verify_migration_history(&pool).await.unwrap();
    assert_eq!(health(&app, "/health/ready").await, StatusCode::OK);
}
