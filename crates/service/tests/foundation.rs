use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use kepler_payments_service::{auth, db, http};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt;
use uuid::Uuid;

async fn pool(name: &str) -> PgPool {
    assert_eq!(
        std::env::var("KEPLER_ENV").as_deref(),
        Ok("test"),
        "tests require KEPLER_ENV=test"
    );
    let pool = PgPoolOptions::new()
        .max_connections(if name == "ADMIN_DATABASE_URL" { 2 } else { 20 })
        .connect(&std::env::var(name).expect("integration DB URL required"))
        .await
        .unwrap();
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        db.ends_with("_test"),
        "integration tests require a disposable *_test database"
    );
    pool
}
async fn tenant(admin: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.tenants(id) VALUES($1)")
        .bind(id)
        .execute(admin)
        .await
        .unwrap();
    id
}
async fn credential(admin: &PgPool, tenant: Uuid, role: &str) -> (Uuid, String) {
    let id = Uuid::new_v4();
    let (token, digest) = auth::issue_secret(id);
    sqlx::query("INSERT INTO kepler_payments.service_credentials(id,tenant_id,role,secret_digest,expires_at) VALUES($1,$2,$3,$4,clock_timestamp()+interval '1 day')")
        .bind(id).bind(tenant).bind(role).bind(digest.as_slice()).execute(admin).await.unwrap();
    (id, token)
}
async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    key: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let body = if let Some(payload) = payload {
        request = request.header("content-type", "application/json");
        Body::from(payload.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 64 * 1024).await.unwrap();
    (
        parts.status,
        if parts.status == StatusCode::NO_CONTENT {
            assert!(bytes.is_empty());
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
        parts.headers,
    )
}
/// Exercise the real SQL-trigger-produced envelopes through HTTP, not a simulated queue.
async fn drain_all_outbox(admin: &PgPool, app: &Router, tenant: Uuid) -> Vec<Value> {
    use kepler_payments_protocol::outbox::Delivery;
    use std::collections::BTreeSet;
    let expected: BTreeSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM kepler_payments.outbox_events WHERE tenant_id=$1",
    )
    .bind(tenant)
    .fetch_all(admin)
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert!(!expected.is_empty());
    let (_, token) = credential(admin, tenant, "event_consumer").await;
    let mut received = BTreeSet::new();
    let mut envelopes = Vec::new();
    for _ in 0..expected.len() {
        let (status, body, _) =
            call(app, "POST", "/v1/outbox/claim", Some(&token), None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let event: Delivery = serde_json::from_value(body.clone()).unwrap();
        envelopes.push(body);
        event.validate(tenant).unwrap();
        assert!(received.insert(event.id));
        let (status, body, _) = call(
            app,
            "POST",
            &format!("/v1/outbox/{}/complete", event.id),
            Some(&token),
            None,
            Some(json!({"lease_id":event.lease_id,"outcome":"acknowledge"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    assert_eq!(received, expected);
    let (status, body, _) = call(app, "POST", "/v1/outbox/claim", Some(&token), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_null());
    envelopes
}
#[tokio::test]
async fn foundation_contract_and_concurrency() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    assert!(db::verify_runtime(&admin).await.is_err());
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let (actor, writer) = credential(&admin, a, "intent_writer").await;
    let (_, reader) = credential(&admin, a, "intent_reader").await;
    let (_, other) = credential(&admin, b, "intent_writer").await;
    let path = "/v1/payment-intents";
    let body =
        json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"150000","currency":"USD"}});
    let result = call(&app, "GET", "/health/ready", None, None, None).await;
    assert_eq!(result.0, StatusCode::OK);
    assert!(result.2.contains_key("x-request-id"));
    assert_eq!(
        call(&app, "POST", path, None, Some("key"), Some(body.clone()))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&reader),
            Some("key"),
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "POST", path, Some(&writer), None, Some(body.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let mut invalid = body.clone();
    invalid["money"]["amount_minor"] = json!("0");
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&writer),
            Some("invalid"),
            Some(invalid)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let app = app.clone();
        let writer = writer.clone();
        let body = body.clone();
        jobs.spawn(async move {
            call(
                &app,
                "POST",
                path,
                Some(&writer),
                Some("concurrent"),
                Some(body),
            )
            .await
        });
    }
    let mut created = 0;
    let mut ids = Vec::new();
    while let Some(result) = jobs.join_next().await {
        let (status, data, headers) = result.unwrap();
        assert!(
            status == StatusCode::CREATED || status == StatusCode::OK,
            "{data}"
        );
        if status == StatusCode::CREATED {
            created += 1;
            assert_eq!(headers["idempotency-replayed"], "false");
        } else {
            assert_eq!(headers["idempotency-replayed"], "true");
        }
        assert_eq!(data["status"], "draft");
        assert_eq!(data["money"]["amount_minor"], "150000");
        ids.push(Uuid::parse_str(data["id"].as_str().unwrap()).unwrap());
    }
    assert_eq!(created, 1);
    assert_eq!(ids.len(), 12);
    assert!(ids.iter().all(|id| *id == ids[0]));
    let id = ids[0];
    let read_path = format!("{path}/{id}");
    assert_eq!(
        call(&app, "GET", &read_path, Some(&reader), None, None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &read_path, Some(&other), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let mut changed = body.clone();
    changed["money"]["amount_minor"] = json!("150001");
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&writer),
            Some("concurrent"),
            Some(changed)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&other),
            Some("concurrent"),
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::CREATED
    );
    for query in [
        "SELECT count(*) FROM kepler_payments.payment_intents WHERE tenant_id=$1",
        "SELECT count(*) FROM kepler_payments.idempotency_records WHERE tenant_id=$1",
        "SELECT count(*) FROM kepler_payments.audit_events WHERE tenant_id=$1",
        "SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(a)
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(count, 1, "{query}");
    }
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(b.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.payment_intents WHERE tenant_id=$1",
    )
    .bind(a)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(n, 0);
    tx.rollback().await.unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM kepler_payments.payment_intents")
        .fetch_one(&runtime)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let denied = sqlx::query("DELETE FROM kepler_payments.payment_intents WHERE tenant_id=$1")
        .bind(a)
        .execute(&runtime)
        .await;
    assert!(denied.is_err());
    // Simulate a process/router restart. Persistence is in PostgreSQL, not memory.
    let restarted = http::router(pool("DATABASE_URL").await);
    let replay = call(
        &restarted,
        "POST",
        path,
        Some(&writer),
        Some("concurrent"),
        Some(body),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1["id"], id.to_string());
    sqlx::query(
        "UPDATE kepler_payments.service_credentials SET revoked_at=clock_timestamp() WHERE id=$1",
    )
    .bind(actor)
    .execute(&admin)
    .await
    .unwrap();
    assert_eq!(
        call(&app, "GET", &read_path, Some(&writer), None, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let capabilities = call(&app, "GET", "/v1/context", Some(&reader), None, None).await;
    assert_eq!(capabilities.1["money_movement_enabled"], false);
    assert_eq!(
        capabilities.1["capabilities"],
        json!(["payment_intents.draft.read"])
    );
}
#[tokio::test]
async fn malformed_correlation_and_unsupported_endpoint() {
    let app = http::router(pool("DATABASE_URL").await);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health/live")
                .header("x-correlation-id", "bad")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        call(&app, "POST", "/v1/captures", None, None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "DELETE", "/health/live", None, None, None)
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn ledger_contract_concurrency_and_compensation() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let (actor, writer) = credential(&admin, a, "ledger_writer").await;
    let (_, reader) = credential(&admin, a, "ledger_reader").await;
    let (_, intent) = credential(&admin, a, "intent_writer").await;
    let (_, other) = credential(&admin, b, "ledger_writer").await;
    let accounts = "/v1/ledger/accounts";
    let journals = "/v1/ledger/journals";
    let cash = json!({"code":"provider-clearing","class":"asset","currency":"USD"});
    let liability = json!({"code":"supplier-payable","class":"liability","currency":"USD","counterparty_id":Uuid::new_v4()});
    assert_eq!(
        call(
            &app,
            "POST",
            accounts,
            Some(&intent),
            Some("a"),
            Some(cash.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            accounts,
            Some(&reader),
            Some("a"),
            Some(cash.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, cash_row, _) = call(
        &app,
        "POST",
        accounts,
        Some(&writer),
        Some("a"),
        Some(cash.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let cash_id = cash_row["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            accounts,
            Some(&writer),
            Some("a"),
            Some(cash.clone())
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            accounts,
            Some(&writer),
            Some("other-key"),
            Some(cash.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, liability_row, _) = call(
        &app,
        "POST",
        accounts,
        Some(&writer),
        Some("b"),
        Some(liability),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let liability_id = liability_row["id"].as_str().unwrap();
    let (status, other_row, _) = call(
        &app,
        "POST",
        accounts,
        Some(&other),
        Some("a"),
        Some(cash.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, sar_row, _) = call(
        &app,
        "POST",
        accounts,
        Some(&writer),
        Some("sar"),
        Some(json!({"code":"provider-clearing","class":"asset","currency":"SAR"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("{accounts}/{cash_id}"),
            Some(&other),
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "GET", accounts, Some(&intent), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let body = json!({"currency":"USD","source_system":"accounting-test","source_event_id":"event-1","lines":[{"account_id":cash_id,"side":"debit","amount_minor":"150000"},{"account_id":liability_id,"side":"credit","amount_minor":"150000"}]});
    for bad_id in [&other_row["id"], &sar_row["id"]] {
        let mut bad = body.clone();
        bad["lines"][0]["account_id"] = (*bad_id).clone();
        assert_eq!(
            call(
                &app,
                "POST",
                journals,
                Some(&writer),
                Some("bad"),
                Some(bad)
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut bad = body.clone();
    bad["lines"][0]["amount_minor"] = json!("149999");
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("bad"),
            Some(bad)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let app = app.clone();
        let token = writer.clone();
        let body = body.clone();
        tasks.spawn(async move {
            call(
                &app,
                "POST",
                journals,
                Some(&token),
                Some("post-1"),
                Some(body),
            )
            .await
        });
    }
    let mut ids = std::collections::HashSet::new();
    let mut created = 0;
    while let Some(result) = tasks.join_next().await {
        let (status, row, _) = result.unwrap();
        assert!(matches!(status, StatusCode::CREATED | StatusCode::OK));
        if status == StatusCode::CREATED {
            created += 1;
        }
        ids.insert(row["id"].as_str().unwrap().to_owned());
    }
    assert_eq!(created, 1);
    assert_eq!(ids.len(), 1);
    let jid = ids.into_iter().next().unwrap();
    let mut reordered = body.clone();
    reordered["lines"].as_array_mut().unwrap().reverse();
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("post-1"),
            Some(reordered)
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("different-key"),
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut changed = body.clone();
    changed["source_event_id"] = json!("event-2");
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("post-1"),
            Some(changed)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, third, _) = call(
        &app,
        "POST",
        accounts,
        Some(&writer),
        Some("third"),
        Some(json!({"code":"other-asset","class":"asset","currency":"USD"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let path = format!("{accounts}/{cash_id}/balance");
    assert_eq!(
        call(&app, "GET", &path, Some(&reader), None, None).await.1["net_minor"],
        "150000"
    );
    let trial = call(
        &app,
        "GET",
        "/v1/ledger/trial-balance",
        Some(&reader),
        None,
        None,
    )
    .await
    .1;
    assert_eq!(
        trial,
        json!([{"currency":"USD","debit_minor":"150000","credit_minor":"150000","balanced":true}])
    );
    let mut reverse = body.clone();
    reverse["source_event_id"] = json!("reversal-1");
    reverse["reversal_of"] = json!(jid);
    reverse["lines"][0]["side"] = json!("credit");
    reverse["lines"][1]["side"] = json!("debit");
    let mut wrong = reverse.clone();
    wrong["lines"][0]["amount_minor"] = json!("1");
    wrong["lines"][1]["amount_minor"] = json!("1");
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("reverse"),
            Some(wrong)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, reversal, _) = call(
        &app,
        "POST",
        journals,
        Some(&writer),
        Some("reverse"),
        Some(reverse.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    reverse["source_event_id"] = json!("reversal-2");
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("reverse2"),
            Some(reverse.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    reverse["source_event_id"] = json!("reversal-3");
    reverse["reversal_of"] = reversal["id"].clone();
    reverse["lines"][0]["side"] = json!("debit");
    reverse["lines"][1]["side"] = json!("credit");
    assert_eq!(
        call(
            &app,
            "POST",
            journals,
            Some(&writer),
            Some("reverse3"),
            Some(reverse)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let restarted = http::router(pool("DATABASE_URL").await);
    assert_eq!(
        call(&restarted, "GET", &path, Some(&reader), None, None)
            .await
            .1["net_minor"],
        "0"
    );
    assert_eq!(
        call(&restarted, "GET", journals, Some(&reader), None, None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Database-level guard, bypass HTTP validation intentionally on disposable database.
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let invalid = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,'USD','test','empty','empty',$3,$4,$5,$6)")
        .bind(a).bind(invalid).bind(vec![0u8;32]).bind(actor).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(&mut *tx).await.unwrap();
    // Insert two distinct, nonzero but unbalanced lines, then require deferred rejection.
    for (id, side, amount) in [(cash_id, "debit", 2i64), (liability_id, "credit", 1i64)] {
        sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) VALUES($1,$2,$3,'USD',$4,$5)").bind(a).bind(invalid).bind(Uuid::parse_str(id).unwrap()).bind(side).bind(amount).execute(&mut *tx).await.unwrap();
    }
    assert!(tx.commit().await.is_err());
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(a)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(n, 2);
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) VALUES($1,$2,$3,'USD','debit',1)").bind(a).bind(Uuid::parse_str(&jid).unwrap()).bind(Uuid::parse_str(third["id"].as_str().unwrap()).unwrap()).execute(&mut *tx).await.is_err());
    tx.rollback().await.unwrap();
    assert!(sqlx::query(
        "UPDATE kepler_payments.ledger_journals SET source_event_id='tampered' WHERE tenant_id=$1"
    )
    .bind(a)
    .execute(&admin)
    .await
    .is_err());
    assert!(
        sqlx::query("DELETE FROM kepler_payments.ledger_lines WHERE tenant_id=$1")
            .bind(a)
            .execute(&admin)
            .await
            .is_err()
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM kepler_payments.ledger_lines")
        .fetch_one(&runtime)
        .await
        .unwrap();
    assert_eq!(n, 0);
    // Lifetime totals beyond i64 remain exact.
    for i in 0..2 {
        let mut big = body.clone();
        big["source_event_id"] = json!(format!("large-{i}"));
        for l in big["lines"].as_array_mut().unwrap() {
            l["amount_minor"] = json!(i64::MAX.to_string());
        }
        assert_eq!(
            call(
                &app,
                "POST",
                journals,
                Some(&writer),
                Some(&format!("large-{i}")),
                Some(big)
            )
            .await
            .0,
            StatusCode::CREATED
        );
    }
    assert_eq!(
        call(&app, "GET", &path, Some(&reader), None, None).await.1["net_minor"],
        "18446744073709551614"
    );
}

#[tokio::test]
async fn lifecycle_concurrency_unknown_and_exactly_once_evidence() {
    use kepler_payments_domain::{
        lifecycle::{Evidence, Outcome, Phase, Status},
        Role,
    };
    use kepler_payments_service::{
        auth::Principal,
        lifecycle::{self, Trace},
    };
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, operator) = credential(&admin, a, "payment_operator").await;
    let (_, reader) = credential(&admin, a, "payment_reader").await;
    let (executor_id, executor_token) = credential(&admin, a, "payment_executor").await;
    let (_, other) = credential(&admin, b, "payment_operator").await;
    let p = Principal {
        tenant_id: a,
        actor_id: executor_id,
        role: Role::PaymentExecutor,
    };
    let trace = Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("draft"),
        Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"100","currency":"USD"}})),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED);
    let id = Uuid::parse_str(draft.1["id"].as_str().unwrap()).unwrap();
    let root = format!("/v1/payment-intents/{id}/lifecycle");
    let commands = format!("{root}/commands");
    assert_eq!(
        call(&app, "GET", &root, Some(&reader), None, None).await.1["status"],
        "draft"
    );
    assert_eq!(
        call(&app, "GET", &root, Some(&other), None, None).await.0,
        StatusCode::NOT_FOUND
    );
    for token in [&reader, &writer, &executor_token] {
        assert_eq!(
            call(
                &app,
                "POST",
                &commands,
                Some(token),
                Some("denied"),
                Some(json!({"kind":"authorize"}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let app = app.clone();
        let commands = commands.clone();
        let operator = operator.clone();
        jobs.spawn(async move {
            call(
                &app,
                "POST",
                &commands,
                Some(&operator),
                Some("auth-1"),
                Some(json!({"kind":"authorize"})),
            )
            .await
        });
    }
    let mut accepted = 0;
    let mut op_ids = Vec::new();
    while let Some(result) = jobs.join_next().await {
        let (status, value, _) = result.unwrap();
        assert!(
            matches!(status, StatusCode::OK | StatusCode::ACCEPTED),
            "{value}"
        );
        if status == StatusCode::ACCEPTED {
            accepted += 1;
        }
        op_ids.push(Uuid::parse_str(value["last_operation"]["id"].as_str().unwrap()).unwrap());
    }
    assert_eq!(accepted, 1);
    assert!(op_ids.iter().all(|x| *x == op_ids[0]));
    let op = op_ids[0];
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("auth-1"),
            Some(json!({"kind":"cancel"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("other-auth"),
            Some(json!({"kind":"authorize"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // Only one claim across concurrent processes can permit a provider dispatch.
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let runtime = runtime.clone();
        jobs.spawn(async move {
            lifecycle::claim(&runtime, p, id, op, "test-bank-account", trace).await
        });
    }
    let mut claimed = 0;
    while let Some(result) = jobs.join_next().await {
        match result.unwrap() {
            Ok(s) => {
                assert_eq!(s.last_operation.unwrap().phase, Phase::InFlight);
                claimed += 1;
            }
            Err(db::StoreError::StateConflict) => {}
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(claimed, 1);
    // A new connection after process restart still cannot claim or change the route.
    let restarted = pool("DATABASE_URL").await;
    assert!(
        lifecycle::claim(&restarted, p, id, op, "second-bank", trace)
            .await
            .is_err()
    );
    let unknown = lifecycle::mark_unknown(&restarted, p, id, op, trace)
        .await
        .unwrap();
    assert_eq!(unknown.status, Status::Unknown);
    assert_eq!(
        lifecycle::mark_unknown(&restarted, p, id, op, trace)
            .await
            .unwrap()
            .revision,
        unknown.revision
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("cancel-unknown"),
            Some(json!({"kind":"cancel"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let evidence = Evidence {
        provider_route: "test-bank-account".into(),
        provider_operation_id: "test-auth-ref".into(),
        evidence_id: "test-auth-event".into(),
        operation_id: op,
        money: unknown.money,
        outcome: Outcome::Confirmed,
    };
    let mut invalid = evidence.clone();
    invalid.provider_route = "wrong-bank".into();
    assert!(lifecycle::record_evidence(&runtime, p, id, &invalid, trace)
        .await
        .is_err());
    let mut wrong_amount = evidence.clone();
    wrong_amount.money.amount_minor = kepler_payments_domain::MinorUnits::new(99).unwrap();
    assert!(
        lifecycle::record_evidence(&runtime, p, id, &wrong_amount, trace)
            .await
            .is_err()
    );
    let (authorized, replayed) = lifecycle::record_evidence(&runtime, p, id, &evidence, trace)
        .await
        .unwrap();
    assert!(!replayed);
    assert_eq!(authorized.status, Status::Authorized);
    assert!(
        lifecycle::record_evidence(&runtime, p, id, &evidence, trace)
            .await
            .unwrap()
            .1
    );
    let mut conflict = evidence.clone();
    conflict.outcome = Outcome::Rejected;
    assert!(matches!(
        lifecycle::record_evidence(&runtime, p, id, &conflict, trace).await,
        Err(db::StoreError::Conflict)
    ));
    let capture_body = json!({"kind":"capture","money":{"amount_minor":"60","currency":"USD"}});
    let (first, second) = tokio::join!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("capture-1"),
            Some(capture_body.clone())
        ),
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("capture-2"),
            Some(capture_body)
        )
    );
    assert!(
        (first.0 == StatusCode::ACCEPTED && second.0 == StatusCode::CONFLICT)
            || (second.0 == StatusCode::ACCEPTED && first.0 == StatusCode::CONFLICT)
    );
    let capture = if first.0 == StatusCode::ACCEPTED {
        first
    } else {
        second
    };
    assert_eq!(capture.0, StatusCode::ACCEPTED);
    let cap = Uuid::parse_str(capture.1["last_operation"]["id"].as_str().unwrap()).unwrap();
    assert!(lifecycle::claim(&runtime, p, id, cap, "wrong-bank", trace)
        .await
        .is_err());
    let pending = lifecycle::claim(&runtime, p, id, cap, "test-bank-account", trace)
        .await
        .unwrap();
    let capture_evidence = Evidence {
        provider_route: "test-bank-account".into(),
        provider_operation_id: "test-capture-ref".into(),
        evidence_id: "test-capture-event".into(),
        operation_id: cap,
        money: pending.last_operation.unwrap().money,
        outcome: Outcome::Confirmed,
    };
    let (partial, _) = lifecycle::record_evidence(&runtime, p, id, &capture_evidence, trace)
        .await
        .unwrap();
    assert_eq!(partial.status, Status::PartiallyCaptured);
    assert_eq!(partial.captured_minor.get(), 60);
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("overcapture"),
            Some(json!({"kind":"capture","money":{"amount_minor":"41","currency":"USD"}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("wrong-currency"),
            Some(json!({"kind":"capture","money":{"amount_minor":"40","currency":"EUR"}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let cancel = call(
        &app,
        "POST",
        &commands,
        Some(&operator),
        Some("release-1"),
        Some(json!({"kind":"cancel"})),
    )
    .await;
    assert_eq!(cancel.0, StatusCode::ACCEPTED);
    let release = Uuid::parse_str(cancel.1["last_operation"]["id"].as_str().unwrap()).unwrap();
    let pending = lifecycle::claim(&runtime, p, id, release, "test-bank-account", trace)
        .await
        .unwrap();
    let release_evidence = Evidence {
        provider_route: "test-bank-account".into(),
        provider_operation_id: "test-release-ref".into(),
        evidence_id: "test-release-event".into(),
        operation_id: release,
        money: pending.last_operation.unwrap().money,
        outcome: Outcome::Confirmed,
    };
    let (closed, _) = lifecycle::record_evidence(&runtime, p, id, &release_evidence, trace)
        .await
        .unwrap();
    assert_eq!(closed.status, Status::PartiallyCapturedClosed);
    assert_eq!(closed.released_minor.get(), 40);
    let history = call(
        &app,
        "GET",
        &format!("{root}/history?after=0&limit=100"),
        Some(&reader),
        None,
        None,
    )
    .await;
    assert_eq!(history.0, StatusCode::OK);
    assert_eq!(history.1.as_array().unwrap().len() as i64, closed.revision);
    let replay = call(
        &app,
        "POST",
        &commands,
        Some(&operator),
        Some("auth-1"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1["status"], "awaiting_authorization");
    assert_eq!(
        call(&app, "GET", &root, Some(&reader), None, None).await.1["status"],
        "partially_captured_closed"
    );
    let events:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1 AND resource_id=$2 AND event_type='payment.lifecycle.changed.v1'").bind(a).bind(id).fetch_one(&admin).await.unwrap();
    assert_eq!(events, closed.revision);
    assert!(sqlx::query("UPDATE kepler_payments.payment_lifecycle_events SET sequence=99 WHERE tenant_id=$1 AND intent_id=$2").bind(a).bind(id).execute(&admin).await.is_err());
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("{root}/evidence"),
            Some(&executor_token),
            None,
            Some(json!({"outcome":"confirmed"}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM kepler_payments.payment_lifecycle_events")
            .fetch_one(&runtime)
            .await
            .unwrap();
    assert_eq!(visible, 0);
}

#[tokio::test]
async fn provider_registry_is_read_only_and_tenant_scoped() {
    use kepler_payments_domain::{Currency, MinorUnits};
    use kepler_payments_protocol::{
        Action, Capability, Environment, Manifest, Method, Route, VERSION,
    };
    use kepler_payments_service::providers;
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let (_, reader) = credential(&admin, a, "payment_reader").await;
    let (_, other) = credential(&admin, b, "payment_reader").await;
    let (_, denied) = credential(&admin, a, "intent_writer").await;
    let r = Route {
        id: Uuid::new_v4(),
        tenant_id: a,
        account_ref: "private-fixture".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "fixture-only".into(),
            environment: Environment::Sandbox,
            capabilities: vec![Capability {
                action: Action::Authorize,
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(10000).unwrap(),
                partial: false,
                lookup: true,
            }],
        },
    };
    providers::register(&admin, &r).await.unwrap();
    assert!(providers::register(&admin, &r).await.is_err());
    let path = "/v1/providers";
    let (status, rows, _) = call(&app, "GET", path, Some(&reader), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows[0]["id"], json!(r.id));
    assert_eq!(rows[0]["disabled"], false);
    assert!(rows[0].get("account_ref").is_none());
    assert_eq!(
        call(&app, "GET", path, Some(&other), None, None).await.1,
        json!([])
    );
    assert_eq!(
        call(&app, "GET", path, Some(&denied), None, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(sqlx::query("UPDATE kepler_payments.provider_routes SET account_ref='changed' WHERE tenant_id=$1 AND id=$2").bind(a).bind(r.id).execute(&admin).await.is_err());
    assert!(sqlx::query(
        "DELETE FROM kepler_payments.provider_routes WHERE tenant_id=$1 AND id=$2"
    )
    .bind(a)
    .bind(r.id)
    .execute(&admin)
    .await
    .is_err());
    providers::disable(&admin, a, r.id).await.unwrap();
    assert!(providers::disable(&admin, a, r.id).await.is_err());
    assert_eq!(
        call(&app, "GET", path, Some(&reader), None, None).await.1[0]["disabled"],
        true
    );
}

// The only adapter implementation in Block 04 is compiled into this disposable test binary.
async fn configure_routing(admin: &PgPool, route: &kepler_payments_protocol::Route, fee_bps: u16) {
    use kepler_payments_domain::{Currency, MinorUnits};
    use kepler_payments_protocol::{routing::*, Action, Method};
    let cap = route
        .manifest
        .capabilities
        .iter()
        .find(|c| {
            c.action == Action::Authorize && c.method == Method::Card && c.currency == Currency::Usd
        })
        .unwrap();
    kepler_payments_service::routing::publish_policy(
        admin,
        route.tenant_id,
        route.id,
        &Policy {
            country: "UZ".into(),
            method: Method::Card,
            currency: Currency::Usd,
            enabled: true,
            minimum: cap.minimum,
            maximum: cap.maximum,
            fixed_fee_minor: MinorUnits::new(0).unwrap(),
            fee_bps,
            risk_bps: 100,
            priority: 0,
            contract_ref: "test-policy".into(),
        },
    )
    .await
    .unwrap();
    kepler_payments_service::routing::report_health(
        admin,
        route.tenant_id,
        route.id,
        &HealthReport {
            availability: Availability::Available,
            latency_ms: 100,
            ttl_seconds: 900,
            source_ref: "test-health".into(),
        },
    )
    .await
    .unwrap();
}
async fn plan_test(
    app: &Router,
    intent: Uuid,
    operator: &str,
    key: &str,
    excluded: Vec<Uuid>,
) -> kepler_payments_protocol::routing::Decision {
    let response = call(app, "POST", &format!("/v1/payment-intents/{intent}/routing/plan"), Some(operator), Some(key),
        Some(json!({"country":"UZ","method":"card","require_partial_capture":false,"max_risk_bps":1000,"exclude_routes":excluded}))).await;
    assert_eq!(response.0, StatusCode::CREATED, "{}", response.1);
    serde_json::from_value(response.1).unwrap()
}

#[tokio::test]
async fn adapter_claim_prevents_redispatch_and_disabled_route_can_reconcile() {
    use kepler_payments_domain::{
        lifecycle::{OperationKind, Status},
        Currency, MinorUnits, Role,
    };
    use kepler_payments_protocol::*;
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        auth::Principal,
        lifecycle::Trace,
        providers,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Fixture {
        route: Route,
        calls: AtomicUsize,
        lookups: AtomicUsize,
        unavailable: std::sync::atomic::AtomicBool,
        verified: std::sync::Mutex<Option<VerifiedEvent>>,
    }
    impl PaymentAdapter for Fixture {
        fn route(&self) -> &Route {
            &self.route
        }
        fn execute<'a>(
            &'a self,
            _: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Err(AdapterError {
                    code: ErrorCode::Timeout,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                self.lookups.fetch_add(1, Ordering::SeqCst);
                if self.unavailable.load(Ordering::SeqCst) {
                    return Err(AdapterError {
                        code: ErrorCode::Unavailable,
                    });
                }
                Ok(Observation {
                    identity: r.identity.clone(),
                    evidence_id: "fixture-lookup-1".into(),
                    provider_operation_ref: "fixture-auth-1".into(),
                    status: ProviderStatus::Confirmed,
                    observed_at: chrono::Utc::now(),
                    fee: None,
                })
            })
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            headers: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async move {
                // Test fixture only; real HMAC is covered in the Stripe crate.
                if headers != [("fixture", b"verified".as_slice())] {
                    return Err(AdapterError {
                        code: ErrorCode::Authentication,
                    });
                }
                self.verified.lock().unwrap().clone().ok_or(AdapterError {
                    code: ErrorCode::Unknown,
                })
            })
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, operator) = credential(&admin, a, "payment_operator").await;
    let (actor, _) = credential(&admin, a, "payment_executor").await;
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("bridge-draft"),
        Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"100","currency":"USD"}})),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED);
    let intent = Uuid::parse_str(draft.1["id"].as_str().unwrap()).unwrap();
    let command = call(
        &app,
        "POST",
        &format!("/v1/payment-intents/{intent}/lifecycle/commands"),
        Some(&operator),
        Some("bridge-auth"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(command.0, StatusCode::ACCEPTED);
    let operation = Uuid::parse_str(command.1["last_operation"]["id"].as_str().unwrap()).unwrap();
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: a,
        account_ref: "fixture".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [
                OperationKind::Authorize,
                OperationKind::Capture,
                OperationKind::Cancel,
            ]
            .into_iter()
            .map(|kind| Capability {
                action: kind.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(1000).unwrap(),
                partial: false,
                lookup: true,
            })
            .collect(),
        },
    };
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let mut backup = route.clone();
    backup.id = Uuid::new_v4();
    backup.account_ref = "fixture-backup".into();
    providers::register(&admin, &backup).await.unwrap();
    configure_routing(&admin, &backup, 200).await;
    let mut missing = route.clone();
    missing.id = Uuid::new_v4();
    missing.account_ref = "fixture-unconfigured".into();
    providers::register(&admin, &missing).await.unwrap();
    let first = plan_test(&app, intent, &operator, "plan-first", vec![]).await;
    assert_eq!(first.selected_route_id, Some(route.id));
    assert_eq!(
        first
            .candidates
            .iter()
            .find(|c| c.route_id == missing.id)
            .unwrap()
            .rejection,
        Some(kepler_payments_protocol::routing::Rejection::PolicyMissing)
    );
    let plan_path = format!("/v1/payment-intents/{intent}/routing/plan");
    let history_path = format!("/v1/payment-intents/{intent}/routing/decisions?limit=5");
    let body = serde_json::to_value(&first.request).unwrap();
    let replay = call(
        &app,
        "POST",
        &plan_path,
        Some(&operator),
        Some("plan-first"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1, serde_json::to_value(&first).unwrap());
    let mut changed = body.clone();
    changed["max_risk_bps"] = json!(999);
    assert_eq!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&operator),
            Some("plan-first"),
            Some(changed.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&operator),
            Some("changed-context"),
            Some(changed)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&writer),
            Some("forbidden"),
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let other = tenant(&admin).await;
    let (_, foreign) = credential(&admin, other, "payment_operator").await;
    assert_eq!(
        call(&app, "GET", &history_path, Some(&foreign), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let fallback = plan_test(&app, intent, &operator, "plan-backup", vec![route.id]).await;
    assert_eq!(fallback.selected_route_id, Some(backup.id));
    let none = plan_test(
        &app,
        intent,
        &operator,
        "plan-none",
        vec![route.id, backup.id],
    )
    .await;
    assert_eq!(none.selected_route_id, None);
    let decision = plan_test(&app, intent, &operator, "plan", vec![]).await;
    assert_eq!(decision.selected_route_id, Some(route.id));
    let history = call(&app, "GET", &history_path, Some(&operator), None, None).await;
    assert_eq!(history.0, StatusCode::OK);
    assert_eq!(history.1.as_array().unwrap().len(), 4);
    assert!(sqlx::query(
        "UPDATE kepler_payments.routing_decisions SET revision=revision WHERE tenant_id=$1"
    )
    .bind(a)
    .execute(&admin)
    .await
    .is_err());
    let adapter = Arc::new(Fixture {
        route,
        calls: AtomicUsize::new(0),
        lookups: AtomicUsize::new(0),
        unavailable: std::sync::atomic::AtomicBool::new(true),
        verified: std::sync::Mutex::new(None),
    });
    let job = Execution {
        principal: Principal {
            actor_id: actor,
            tenant_id: a,
            role: Role::PaymentExecutor,
        },
        intent,
        operation,
        method: Method::Card,
        routing_decision_id: Some(decision.id),
        trace: Trace {
            correlation_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
        },
    };
    use kepler_payments_protocol::routing::{Availability, HealthReport, RoutedInstrument};
    let old = Execution {
        routing_decision_id: Some(first.id),
        ..job
    };
    assert!(adapter_engine::dispatch(
        &runtime,
        adapter.as_ref(),
        old,
        Some(
            RoutedInstrument::new(
                adapter.route.id,
                first.id,
                InstrumentRef::new("fixture-token".into()).unwrap()
            )
            .unwrap()
        )
    )
    .await
    .is_err());
    assert!(adapter_engine::dispatch(
        &runtime,
        adapter.as_ref(),
        job,
        Some(
            RoutedInstrument::new(
                backup.id,
                decision.id,
                InstrumentRef::new("fixture-token".into()).unwrap()
            )
            .unwrap()
        )
    )
    .await
    .is_err());
    kepler_payments_service::routing::report_health(
        &admin,
        a,
        adapter.route.id,
        &HealthReport {
            availability: Availability::Unavailable,
            latency_ms: 100,
            ttl_seconds: 900,
            source_ref: "test-unavailable".into(),
        },
    )
    .await
    .unwrap();
    assert!(adapter_engine::dispatch(
        &runtime,
        adapter.as_ref(),
        job,
        Some(
            RoutedInstrument::new(
                adapter.route.id,
                decision.id,
                InstrumentRef::new("fixture-token".into()).unwrap()
            )
            .unwrap()
        )
    )
    .await
    .is_err());
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
    kepler_payments_service::routing::report_health(
        &admin,
        a,
        adapter.route.id,
        &HealthReport {
            availability: Availability::Available,
            latency_ms: 100,
            ttl_seconds: 900,
            source_ref: "test-recovered".into(),
        },
    )
    .await
    .unwrap();
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let adapter = adapter.clone();
        let runtime = runtime.clone();
        jobs.spawn(async move {
            adapter_engine::dispatch(
                &runtime,
                adapter.as_ref(),
                job,
                Some(
                    kepler_payments_protocol::routing::RoutedInstrument::new(
                        adapter.route.id,
                        job.routing_decision_id.unwrap(),
                        InstrumentRef::new("fixture-token".into()).unwrap(),
                    )
                    .unwrap(),
                ),
            )
            .await
        });
    }
    let mut successes = 0;
    while let Some(r) = jobs.join_next().await {
        if let Ok(s) = r.unwrap() {
            assert_eq!(s.status, Status::Unknown);
            successes += 1;
        }
    }
    assert_eq!(successes, 1);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(call(&app,"POST",&plan_path,Some(&operator),Some("unsafe-fallback"),
        Some(json!({"country":"UZ","method":"card","require_partial_capture":false,"max_risk_bps":1000,"exclude_routes":[adapter.route.id]}))).await.0,StatusCode::CONFLICT);
    let measured: (i64,bool) = sqlx::query_as("SELECT count(*),coalesce(bool_and(fault),false) FROM kepler_payments.routing_attempt_measurements WHERE tenant_id=$1 AND operation_id=$2").bind(a).bind(operation).fetch_one(&admin).await.unwrap();
    assert_eq!(measured, (1, true));
    providers::disable(&admin, a, adapter.route.id)
        .await
        .unwrap();
    use kepler_payments_service::reliability;
    let event = VerifiedEvent {
        route_id: adapter.route.id,
        intent_id: intent,
        operation_id: operation,
        provider_event_ref: "evt_fixture".into(),
        occurred_at: chrono::Utc::now(),
    };
    *adapter.verified.lock().unwrap() = Some(event.clone());
    let headers = [("fixture", b"verified".as_slice())];
    assert!(reliability::receive(
        &runtime,
        job.principal,
        adapter.as_ref(),
        b"event",
        &[],
        Uuid::new_v4()
    )
    .await
    .is_err());
    let mut copies = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let adapter = adapter.clone();
        let runtime = runtime.clone();
        copies.spawn(async move {
            reliability::receive(
                &runtime,
                job.principal,
                adapter.as_ref(),
                b"event",
                &headers,
                Uuid::new_v4(),
            )
            .await
            .unwrap()
        });
    }
    let mut fresh = 0;
    while let Some(r) = copies.join_next().await {
        let r = r.unwrap();
        assert!(r.matched);
        fresh += usize::from(!r.duplicate);
    }
    assert_eq!(fresh, 1);
    assert!(reliability::receive(
        &runtime,
        job.principal,
        adapter.as_ref(),
        b"different",
        &headers,
        Uuid::new_v4()
    )
    .await
    .is_err());
    assert_eq!(
        kepler_payments_service::lifecycle::get(&runtime, job.principal, intent)
            .await
            .unwrap()
            .status,
        Status::Unknown
    );
    let mut unmatched = event.clone();
    unmatched.operation_id = Uuid::new_v4();
    unmatched.provider_event_ref = "evt_unmatched".into();
    *adapter.verified.lock().unwrap() = Some(unmatched);
    assert!(
        !reliability::receive(
            &runtime,
            job.principal,
            adapter.as_ref(),
            b"unmatched",
            &headers,
            Uuid::new_v4()
        )
        .await
        .unwrap()
        .matched
    );
    *adapter.verified.lock().unwrap() = Some(event.clone());
    // Bank API outage: lookup fails, retry scheduled, payment still unknown.
    assert!(
        reliability::recover_one(&runtime, job.principal, adapter.as_ref())
            .await
            .unwrap()
    );
    assert!(
        !reliability::recover_one(&runtime, job.principal, adapter.as_ref())
            .await
            .unwrap()
    );
    assert_eq!(
        kepler_payments_service::lifecycle::get(&runtime, job.principal, intent)
            .await
            .unwrap()
            .status,
        Status::Unknown
    );
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    adapter.unavailable.store(false, Ordering::SeqCst);
    sqlx::query("UPDATE kepler_payments.reconciliation_jobs SET available_at=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND operation_id=$2").bind(a).bind(operation).execute(&admin).await.unwrap();
    // A crashed recovery lease must become claimable, not trigger a provider execute.
    sqlx::query("UPDATE kepler_payments.reconciliation_jobs SET lease_id=$3,lease_until=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND operation_id=$2").bind(a).bind(operation).bind(Uuid::new_v4()).execute(&admin).await.unwrap();
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let adapter = adapter.clone();
        let runtime = runtime.clone();
        workers.spawn(async move {
            reliability::recover_one(&runtime, job.principal, adapter.as_ref())
                .await
                .unwrap()
        });
    }
    let mut claims = 0;
    while let Some(r) = workers.join_next().await {
        claims += usize::from(r.unwrap());
    }
    assert_eq!(claims, 1);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.lookups.load(Ordering::SeqCst), 2);
    let resolved = kepler_payments_service::lifecycle::get(&runtime, job.principal, intent)
        .await
        .unwrap();
    // A late or out-of-order callback cannot roll a terminal state back.
    let mut late = event;
    late.provider_event_ref = "evt_late".into();
    late.occurred_at -= chrono::Duration::seconds(60);
    *adapter.verified.lock().unwrap() = Some(late);
    assert!(
        reliability::receive(
            &runtime,
            job.principal,
            adapter.as_ref(),
            b"late",
            &headers,
            Uuid::new_v4()
        )
        .await
        .unwrap()
        .matched
    );
    assert!(
        !reliability::recover_one(&runtime, job.principal, adapter.as_ref())
            .await
            .unwrap()
    );
    assert_eq!(
        kepler_payments_service::lifecycle::get(&runtime, job.principal, intent)
            .await
            .unwrap(),
        resolved
    );
    assert!(
        sqlx::query("DELETE FROM kepler_payments.webhook_events WHERE tenant_id=$1")
            .bind(a)
            .execute(&admin)
            .await
            .is_err()
    );
    assert_eq!(resolved.status, Status::Authorized);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
    assert!(adapter_engine::dispatch(
        &runtime,
        adapter.as_ref(),
        job,
        Some(
            kepler_payments_protocol::routing::RoutedInstrument::new(
                adapter.route.id,
                job.routing_decision_id.unwrap(),
                InstrumentRef::new("fixture-token".into()).unwrap()
            )
            .unwrap()
        )
    )
    .await
    .is_err());
    // All revisions, including the resolved lifecycle snapshot, cross the typed
    // outbox contract without leaking bank identifiers.
    let (_, token) = credential(&admin, a, "event_consumer").await;
    let consumer = auth::authenticate(&runtime, &token).await.unwrap();
    let mut revisions = Vec::new();
    let mut drafts = 0;
    while let Some(delivery) = reliability::claim(&runtime, consumer).await.unwrap() {
        use kepler_payments_protocol::outbox::Payload;
        assert_eq!(delivery.resource_id, intent);
        match &delivery.payload {
            Payload::Draft(_) => drafts += 1,
            Payload::Lifecycle(l) => revisions.push(l.revision),
            _ => panic!("unexpected event for isolated lifecycle fixture"),
        }
        let wire = serde_json::to_string(&delivery).unwrap();
        assert!(!wire.contains("fixture-auth-1"));
        reliability::finish(&runtime, consumer, delivery.id, delivery.lease_id, true)
            .await
            .unwrap();
    }
    revisions.sort_unstable();
    assert_eq!(drafts, 1);
    assert_eq!(revisions, (1..=resolved.revision).collect::<Vec<_>>());
}

// Compiled and run in ordinary CI; no provider network or secrets.
#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
async fn stripe_account_cannot_be_reused_and_executor_is_tenant_bound() {
    use kepler_payments_service::providers;
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let account = format!("acct_{}", Uuid::new_v4().simple());
    let route = kepler_payments_stripe::route(a, Uuid::new_v4(), account.clone()).unwrap();
    providers::register(&admin, &route).await.unwrap();
    let duplicate = kepler_payments_stripe::route(b, Uuid::new_v4(), account).unwrap();
    assert!(providers::register(&admin, &duplicate).await.is_err());
    let (_, token_a) = credential(&admin, a, "payment_executor").await;
    let (_, token_b) = credential(&admin, b, "payment_executor").await;
    let (_, reader) = credential(&admin, a, "payment_reader").await;
    let p = auth::authenticate(&runtime, &token_a).await.unwrap();
    assert_eq!(
        providers::get_for_executor(&runtime, p, route.id)
            .await
            .unwrap()
            .route(),
        route
    );
    let p = auth::authenticate(&runtime, &token_b).await.unwrap();
    assert!(matches!(
        providers::get_for_executor(&runtime, p, route.id).await,
        Err(db::StoreError::NotFound)
    ));
    let p = auth::authenticate(&runtime, &reader).await.unwrap();
    assert!(matches!(
        providers::get_for_executor(&runtime, p, route.id).await,
        Err(db::StoreError::Forbidden)
    ));
    providers::disable(&admin, a, route.id).await.unwrap();
    assert!(providers::register(&admin, &duplicate).await.is_err());
}

#[cfg(feature = "stripe-sandbox")]
#[test]
fn stripe_operator_fails_closed_for_production() {
    for args in [
        vec![
            "route-json",
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "acct_fixture",
        ],
        vec!["preflight", "11111111-1111-4111-8111-111111111111"],
        vec!["recover", "11111111-1111-4111-8111-111111111111"],
        vec!["serve-webhooks", "11111111-1111-4111-8111-111111111111"],
    ] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_kepler-stripe-sandbox"))
            .env("KEPLER_ENV", "production")
            .args(args)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
    }
}

#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
async fn sandbox_preflight_refuses_wrong_role_before_provider_contact() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let tenant = tenant(&admin).await;
    let (_, token) = credential(&admin, tenant, "settlement_reader").await;
    let route = Uuid::new_v4();
    // No provider secret is passed. Wrong-role refusal must occur first.
    let db_url = std::env::var("DATABASE_URL").unwrap();
    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_kepler-stripe-sandbox"))
            .env_clear()
            .env("KEPLER_ENV", "test")
            .env("DATABASE_URL", db_url)
            .env("KEPLER_EXECUTOR_TOKEN", token)
            .args(["preflight", &route.to_string()])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("payment_executor credential required")
    );
}

#[path = "foundation/banking_activation.rs"]
mod banking_activation;

#[tokio::test]
async fn booking_to_capture_allocation_and_recovery_local() {
    banking_activation::local().await;
}

// Real external API, manual workflow only. The same complete scenario runs
// against the actual Stripe sandbox adapter; no test result is fabricated.
#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
#[ignore = "requires explicit Stripe test credentials, fresh dedicated account/database and network access"]
async fn stripe_provider_sandbox_end_to_end() {
    banking_activation::external().await;
}

// A synthetic authorization is constructed exclusively in the disposable database;
// capability validation must fail BEFORE creating an unexecutable queued operation.
#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
async fn stripe_partial_capture_is_rejected_before_queueing() {
    use kepler_payments_domain::lifecycle::{Snapshot, Status};
    use kepler_payments_protocol::*;
    use kepler_payments_service::adapter_engine::{self, Execution};
    use kepler_payments_service::{
        lifecycle::{self, Trace},
        providers,
    };
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, operator) = credential(&admin, a, "payment_operator").await;
    let (_, executor) = credential(&admin, a, "payment_executor").await;
    let p = auth::authenticate(&runtime, &executor).await.unwrap();
    let route = kepler_payments_stripe::route(
        a,
        Uuid::new_v4(),
        format!("acct_{}", Uuid::new_v4().simple()),
    )
    .unwrap();
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("draft"),
        Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"2000","currency":"USD"}})),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED);
    let intent = Uuid::parse_str(draft.1["id"].as_str().unwrap()).unwrap();
    let path = format!("/v1/payment-intents/{intent}/lifecycle/commands");
    let command = call(
        &app,
        "POST",
        &path,
        Some(&operator),
        Some("auth"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(command.0, StatusCode::ACCEPTED);
    let operation = Uuid::parse_str(command.1["last_operation"]["id"].as_str().unwrap()).unwrap();
    let trace = Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    struct Fixture(Route);
    impl PaymentAdapter for Fixture {
        fn route(&self) -> &Route {
            &self.0
        }
        fn execute<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                Ok(Observation {
                    identity: r.identity.clone(),
                    evidence_id: "fixture-authorized".into(),
                    provider_operation_ref: "pi_fixture".into(),
                    status: ProviderStatus::Confirmed,
                    observed_at: chrono::Utc::now(),
                    fee: None,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            self.execute(r)
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            _: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Authentication,
                })
            })
        }
    }
    let decision = plan_test(&app, intent, &operator, "plan", vec![]).await;
    let authorized = adapter_engine::dispatch(
        &runtime,
        &Fixture(route.clone()),
        Execution {
            principal: p,
            intent,
            operation,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace,
        },
        Some(
            kepler_payments_protocol::routing::RoutedInstrument::new(
                route.id,
                decision.id,
                InstrumentRef::new("pm_fixture".into()).unwrap(),
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(authorized.status, Status::Authorized);
    let partial = call(
        &app,
        "POST",
        &path,
        Some(&operator),
        Some("partial"),
        Some(json!({"kind":"capture","money":{"amount_minor":"1000","currency":"USD"}})),
    )
    .await;
    assert_eq!(partial.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        lifecycle::get(&runtime, p, intent).await.unwrap(),
        authorized
    );
    let full = call(
        &app,
        "POST",
        &path,
        Some(&operator),
        Some("full"),
        Some(json!({"kind":"capture","money":{"amount_minor":"2000","currency":"USD"}})),
    )
    .await;
    assert_eq!(full.0, StatusCode::ACCEPTED);
    let state: Snapshot = serde_json::from_value(full.1).unwrap();
    assert_eq!(state.status, Status::CapturePending);
}

#[tokio::test]
async fn outbox_leases_are_durable_tenant_scoped_and_fenced() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let b = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, consumer) = credential(&admin, a, "event_consumer").await;
    let (_, other_actor) = credential(&admin, a, "event_consumer").await;
    let (_, other_tenant) = credential(&admin, b, "event_consumer").await;
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("delivery-test"),
        Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"100","currency":"USD"}})),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED);
    let p = auth::authenticate(&runtime, &consumer).await.unwrap();
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let runtime = runtime.clone();
        workers.spawn(async move {
            kepler_payments_service::reliability::claim(&runtime, p)
                .await
                .unwrap()
        });
    }
    let mut deliveries = Vec::new();
    while let Some(r) = workers.join_next().await {
        if let Some(d) = r.unwrap() {
            deliveries.push(d);
        }
    }
    assert_eq!(deliveries.len(), 1);
    let d = deliveries.pop().unwrap();
    assert_eq!(d.tenant_id, a);
    assert_eq!(json!(d.resource_id), draft.1["id"]);
    let path = format!("/v1/outbox/{}/complete", d.id);
    let ack = json!({"lease_id":d.lease_id,"outcome":"acknowledge"});
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&other_tenant),
            None,
            Some(ack.clone())
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&other_actor),
            None,
            Some(ack.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&app, "POST", "/v1/outbox/claim", Some(&writer), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/outbox/claim",
            Some(&other_tenant),
            None,
            None
        )
        .await
        .1,
        Value::Null
    );
    // Simulate process loss without a wall-clock sleep; admin is test-only.
    sqlx::query("UPDATE kepler_payments.outbox_delivery SET lease_until=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND event_id=$2").bind(a).bind(d.id).execute(&admin).await.unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&consumer),
            None,
            Some(ack.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let restarted = http::router(runtime.clone());
    let fresh = call(
        &restarted,
        "POST",
        "/v1/outbox/claim",
        Some(&consumer),
        None,
        None,
    )
    .await;
    assert_eq!(fresh.0, StatusCode::OK);
    assert_eq!(fresh.1["id"], json!(d.id));
    assert_ne!(fresh.1["lease_id"], json!(d.lease_id));
    assert_eq!(fresh.1["attempts"], 2);
    let retry = json!({"lease_id":fresh.1["lease_id"],"outcome":"retry"});
    let c = call(
        &restarted,
        "POST",
        &path,
        Some(&consumer),
        None,
        Some(retry),
    )
    .await;
    assert_eq!(c.0, StatusCode::NO_CONTENT);
    assert!(kepler_payments_service::reliability::claim(&runtime, p)
        .await
        .unwrap()
        .is_none());
    sqlx::query("UPDATE kepler_payments.outbox_delivery SET available_at=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND event_id=$2").bind(a).bind(d.id).execute(&admin).await.unwrap();
    let last = kepler_payments_service::reliability::claim(&runtime, p)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last.attempts, 3);
    assert_eq!(last.id, d.id);
    kepler_payments_service::reliability::finish(&runtime, p, last.id, last.lease_id, true)
        .await
        .unwrap();
    kepler_payments_service::reliability::finish(&runtime, p, last.id, last.lease_id, true)
        .await
        .unwrap();
    assert!(kepler_payments_service::reliability::claim(&runtime, p)
        .await
        .unwrap()
        .is_none());
    assert!(
        sqlx::query("DELETE FROM kepler_payments.outbox_events WHERE tenant_id=$1 AND id=$2")
            .bind(a)
            .bind(d.id)
            .execute(&admin)
            .await
            .is_err()
    );
    assert!(sqlx::query(
        "UPDATE kepler_payments.outbox_events SET payload='{}'::jsonb WHERE tenant_id=$1 AND id=$2"
    )
    .bind(a)
    .bind(d.id)
    .execute(&admin)
    .await
    .is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM kepler_payments.outbox_delivery")
            .fetch_one(&runtime)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn routing_circuit_opens_after_three_real_fixture_faults_and_isolates_maintenance() {
    use kepler_payments_domain::{lifecycle::Status, Currency, MinorUnits};
    use kepler_payments_protocol::routing::{Rejection, RoutedInstrument};
    use kepler_payments_protocol::*;
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        lifecycle::Trace,
        providers,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Faulting(Route, AtomicUsize);
    impl PaymentAdapter for Faulting {
        fn route(&self) -> &Route {
            &self.0
        }
        fn execute<'a>(
            &'a self,
            _: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                self.1.fetch_add(1, Ordering::SeqCst);
                Err(AdapterError {
                    code: ErrorCode::Timeout,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            _: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Unavailable,
                })
            })
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            _: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Authentication,
                })
            })
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, operator) = credential(&admin, a, "payment_operator").await;
    let (_, executor) = credential(&admin, a, "payment_executor").await;
    let principal = auth::authenticate(&runtime, &executor).await.unwrap();
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: a,
        account_ref: "circuit-fixture".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [Action::Authorize, Action::Capture, Action::Cancel]
                .into_iter()
                .map(|action| Capability {
                    action,
                    method: Method::Card,
                    currency: Currency::Usd,
                    minimum: MinorUnits::new(1).unwrap(),
                    maximum: MinorUnits::new(10000).unwrap(),
                    partial: false,
                    lookup: true,
                })
                .collect(),
        },
    };
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let adapter = Faulting(route.clone(), AtomicUsize::new(0));
    for n in 0..4 {
        let draft=call(&app,"POST","/v1/payment-intents",Some(&writer),Some(&format!("circuit-{n}")),Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"1000","currency":"USD"}}))).await;
        assert_eq!(draft.0, StatusCode::CREATED);
        let intent = Uuid::parse_str(draft.1["id"].as_str().unwrap()).unwrap();
        let cmd = call(
            &app,
            "POST",
            &format!("/v1/payment-intents/{intent}/lifecycle/commands"),
            Some(&operator),
            Some("auth"),
            Some(json!({"kind":"authorize"})),
        )
        .await;
        assert_eq!(cmd.0, StatusCode::ACCEPTED);
        let operation = Uuid::parse_str(cmd.1["last_operation"]["id"].as_str().unwrap()).unwrap();
        let decision = plan_test(&app, intent, &operator, "plan", vec![]).await;
        assert_eq!(
            decision.candidates[0].statistics.authorizations,
            i64::from(n)
        );
        assert_eq!(decision.candidates[0].statistics.confirmed, 0);
        let job = Execution {
            principal,
            intent,
            operation,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: Trace {
                correlation_id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
        };
        let token = || {
            Some(
                RoutedInstrument::new(
                    route.id,
                    decision.id,
                    InstrumentRef::new("fixture-token".into()).unwrap(),
                )
                .unwrap(),
            )
        };
        if n < 3 {
            assert_eq!(decision.selected_route_id, Some(route.id));
            if n == 0 {
                // A new contract revision invalidates an otherwise eligible old plan.
                configure_routing(&admin, &route, 101).await;
                assert!(adapter_engine::dispatch(&runtime, &adapter, job, token())
                    .await
                    .is_err());
                let fresh = plan_test(&app, intent, &operator, "new-policy", vec![]).await;
                assert_eq!(
                    adapter_engine::dispatch(
                        &runtime,
                        &adapter,
                        Execution {
                            routing_decision_id: Some(fresh.id),
                            ..job
                        },
                        Some(
                            RoutedInstrument::new(
                                route.id,
                                fresh.id,
                                InstrumentRef::new("fixture-token".into()).unwrap()
                            )
                            .unwrap()
                        )
                    )
                    .await
                    .unwrap()
                    .status,
                    Status::Unknown
                );
            } else {
                assert_eq!(
                    adapter_engine::dispatch(&runtime, &adapter, job, token())
                        .await
                        .unwrap()
                        .status,
                    Status::Unknown
                );
            }
        } else {
            assert_eq!(decision.selected_route_id, None);
            assert_eq!(
                decision.candidates[0].rejection,
                Some(Rejection::CircuitOpen)
            );
            assert!(adapter_engine::dispatch(&runtime, &adapter, job, token())
                .await
                .is_err());
        }
    }
    assert_eq!(adapter.1.load(Ordering::SeqCst), 3);
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(a.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(sqlx::query(
        "UPDATE kepler_payments.routing_policies SET policy=policy WHERE tenant_id=$1"
    )
    .bind(a)
    .execute(&mut *tx)
    .await
    .is_err());
    tx.rollback().await.unwrap();
    let unscoped: i64 =
        sqlx::query_scalar("SELECT count(*) FROM kepler_payments.routing_decisions")
            .fetch_one(&runtime)
            .await
            .unwrap();
    assert_eq!(unscoped, 0);
}

async fn fx_asset(app: &Router, token: &str, code: &str, currency: &str) -> Uuid {
    let r = call(
        app,
        "POST",
        "/v1/ledger/accounts",
        Some(token),
        Some(code),
        Some(json!({"code":code,"currency":currency,"class":"asset","counterparty_id":null})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    Uuid::parse_str(r.1["id"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn fx_rate_publication_quote_history_and_access() {
    use kepler_payments_domain::{fx::*, Currency, MinorUnits};
    use kepler_payments_service::fx;
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let tenant_id = tenant(&admin).await;
    let foreign_id = tenant(&admin).await;
    let (_, q_token) = credential(&admin, tenant_id, "fx_quoter").await;
    let (_, read_token) = credential(&admin, tenant_id, "fx_reader").await;
    let (_, foreign) = credential(&admin, foreign_id, "fx_reader").await;
    let (_, ledger_writer) = credential(&admin, tenant_id, "ledger_writer").await;
    let pair = "/v1/fx/rates?source_currency=USD&target_currency=SAR";
    assert_eq!(
        call(&app, "GET", pair, Some(&read_token), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let observed: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT clock_timestamp()-interval '10 seconds'")
            .fetch_one(&admin)
            .await
            .unwrap();
    let initial = RatePublication {
        source_currency: Currency::Usd,
        target_currency: Currency::Sar,
        rate: RateValue {
            numerator: MinorUnits::new(15).unwrap(),
            denominator: MinorUnits::new(4).unwrap(),
        },
        observed_at: observed,
        ttl_seconds: 120,
        source_system: "test-rate-source".into(),
        source_ref: "fixture-1".into(),
    };
    let (r, replayed) = fx::publish_rate(&admin, tenant_id, &initial).await.unwrap();
    assert!(!replayed);
    assert_eq!(
        fx::publish_rate(&admin, tenant_id, &initial).await.unwrap(),
        (r.clone(), true)
    );
    let mut changed = initial.clone();
    changed.rate.numerator = MinorUnits::new(17).unwrap();
    assert!(matches!(
        fx::publish_rate(&admin, tenant_id, &changed).await,
        Err(db::StoreError::Conflict)
    ));
    changed.source_ref = "different-reference".into();
    assert!(matches!(
        fx::publish_rate(&admin, tenant_id, &changed).await,
        Err(db::StoreError::StateConflict)
    ));
    changed.observed_at = observed + chrono::Duration::hours(1);
    assert!(matches!(
        fx::publish_rate(&admin, tenant_id, &changed).await,
        Err(db::StoreError::Invalid)
    ));
    let fetched = call(&app, "GET", pair, Some(&read_token), None, None).await;
    assert_eq!(fetched.0, StatusCode::OK);
    assert_eq!(
        serde_json::from_value::<RateSnapshot>(fetched.1).unwrap(),
        r
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/fx/rates?source_currency=SAR&target_currency=USD",
            Some(&read_token),
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/fx/rates/{}", r.id),
            Some(&foreign),
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let body = json!({"source":{"amount_minor":"10001","currency":"USD"},"target_currency":"SAR","rounding":"half_even","ttl_seconds":60,"reference_id":Uuid::new_v4()});
    for token in [&read_token, &ledger_writer] {
        assert_eq!(
            call(
                &app,
                "POST",
                "/v1/fx/quotes",
                Some(token),
                Some("denied"),
                Some(body.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let mut copies = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (a, t, b) = (app.clone(), q_token.clone(), body.clone());
        copies.spawn(async move {
            call(
                &a,
                "POST",
                "/v1/fx/quotes",
                Some(&t),
                Some("quote-one"),
                Some(b),
            )
            .await
        });
    }
    let mut new = 0;
    let mut original = None;
    while let Some(result) = copies.join_next().await {
        let (status, value, headers) = result.unwrap();
        assert!(
            matches!(status, StatusCode::CREATED | StatusCode::OK),
            "{}",
            value
        );
        if status == StatusCode::CREATED {
            new += 1;
        }
        assert_eq!(
            headers["idempotency-replayed"],
            if status == StatusCode::OK {
                "true"
            } else {
                "false"
            }
        );
        let q: Quote = serde_json::from_value(value).unwrap();
        assert!(q.validate());
        assert_eq!(q.calculation.target.amount_minor.get(), 37504);
        assert_eq!(q.calculation.residual.numerator, "-100");
        assert_eq!(q.rate, r);
        if let Some(old) = &original {
            assert_eq!(old, &q);
        } else {
            original = Some(q);
        }
    }
    assert_eq!(new, 1);
    let q = original.unwrap();
    let mut other = body.clone();
    other["source"]["amount_minor"] = json!("10002");
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/fx/quotes",
            Some(&q_token),
            Some("quote-one"),
            Some(other)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut injected = body.clone();
    injected["rate"] = json!({"numerator":"1","denominator":"100"});
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/fx/quotes",
            Some(&q_token),
            Some("tamper"),
            Some(injected)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/fx/quotes/{}", q.id),
            Some(&foreign),
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let mut next = initial.clone();
    next.observed_at = observed + chrono::Duration::seconds(1);
    next.source_ref = "fixture-2".into();
    next.rate = RateValue {
        numerator: MinorUnits::new(4).unwrap(),
        denominator: MinorUnits::new(1).unwrap(),
    };
    let (new_rate, _) = fx::publish_rate(&admin, tenant_id, &next).await.unwrap();
    assert_eq!(new_rate.revision, 2);
    let replay = call(
        &app,
        "POST",
        "/v1/fx/quotes",
        Some(&q_token),
        Some("quote-one"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(serde_json::from_value::<Quote>(replay.1).unwrap(), q);
    let fresh = call(
        &app,
        "POST",
        "/v1/fx/quotes",
        Some(&q_token),
        Some("quote-two"),
        Some(body),
    )
    .await;
    assert_eq!(fresh.0, StatusCode::CREATED, "{}", fresh.1);
    let fresh: Quote = serde_json::from_value(fresh.1).unwrap();
    assert_eq!(fresh.calculation.target.amount_minor.get(), 40004);
    assert_eq!(fresh.rate, new_rate);
    // Direct SQL cannot insert a tampered quote even if application validation were bypassed.
    assert!(sqlx::query("INSERT INTO kepler_payments.fx_quotes(tenant_id,id,rate_id,source_currency,target_currency,source_minor,target_minor,rounding,residual_numerator,residual_denominator,ttl_seconds,reference_id,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at,expires_at) SELECT tenant_id,$3,rate_id,source_currency,target_currency,source_minor,target_minor+1,rounding,residual_numerator,residual_denominator,ttl_seconds,reference_id,'malformed-fixture',request_hash,actor_id,correlation_id,request_id,created_at,expires_at FROM kepler_payments.fx_quotes WHERE tenant_id=$1 AND id=$2")
        .bind(tenant_id).bind(fresh.id).bind(Uuid::new_v4()).execute(&admin).await.is_err());
    assert!(sqlx::query(
        "UPDATE kepler_payments.fx_rates SET revision=revision WHERE tenant_id=$1"
    )
    .bind(tenant_id)
    .execute(&admin)
    .await
    .is_err());
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(tenant_id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(sqlx::query(
        "UPDATE kepler_payments.fx_rates SET revision=revision WHERE tenant_id=$1"
    )
    .bind(tenant_id)
    .execute(&mut *tx)
    .await
    .is_err());
    tx.rollback().await.unwrap();

    // A directional source is required; a stale latest observation must never fall back to an old rate.
    let db_now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .unwrap();
    let mut old = initial.clone();
    old.source_currency = Currency::Eur;
    old.target_currency = Currency::Usd;
    old.observed_at = db_now - chrono::Duration::seconds(60);
    old.ttl_seconds = 300;
    old.source_ref = "old-active".into();
    fx::publish_rate(&admin, tenant_id, &old).await.unwrap();
    let mut expires = old.clone();
    expires.observed_at = db_now - chrono::Duration::seconds(27);
    expires.ttl_seconds = 30;
    expires.source_ref = "latest-expiring".into();
    let (last, _) = fx::publish_rate(&admin, tenant_id, &expires).await.unwrap();
    let eur = "/v1/fx/rates?source_currency=EUR&target_currency=USD";
    assert_eq!(
        call(&app, "GET", eur, Some(&read_token), None, None)
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::sleep(std::time::Duration::from_millis(3200)).await;
    assert_eq!(
        call(&app, "GET", eur, Some(&read_token), None, None)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/fx/rates/{}", last.id),
            Some(&read_token),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(call(&app,"POST","/v1/fx/quotes",Some(&q_token),Some("stale"),Some(json!({"source":{"amount_minor":"1000","currency":"EUR"},"target_currency":"USD","rounding":"down","ttl_seconds":30,"reference_id":Uuid::new_v4()}))).await.0,StatusCode::CONFLICT);
    let mut stale = expires;
    stale.observed_at -= chrono::Duration::seconds(60);
    stale.source_ref = "already-stale".into();
    assert!(matches!(
        fx::publish_rate(&admin, tenant_id, &stale).await,
        Err(db::StoreError::Invalid)
    ));
}

#[tokio::test]
async fn fx_atomic_recording_and_compensation_with_concurrent_retries() {
    use kepler_payments_domain::{fx::*, Currency, MinorUnits};
    use kepler_payments_service::fx;
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "ledger_writer").await;
    let (_, q_token) = credential(&admin, a, "fx_quoter").await;
    let (poster_id, poster) = credential(&admin, a, "fx_poster").await;
    let (_, read) = credential(&admin, a, "fx_reader").await;
    let b = tenant(&admin).await;
    let (_, foreign) = credential(&admin, b, "fx_poster").await;
    let from = fx_asset(&app, &writer, "source-usd", "USD").await;
    let to = fx_asset(&app, &writer, "target-jpy", "JPY").await;
    let sc = fx_asset(&app, &writer, "fx-clear-usd", "USD").await;
    let tc = fx_asset(&app, &writer, "fx-clear-jpy", "JPY").await;
    fx::register_clearing(&admin, a, Currency::Usd, sc)
        .await
        .unwrap();
    fx::register_clearing(&admin, a, Currency::Jpy, tc)
        .await
        .unwrap();
    fx::register_clearing(&admin, a, Currency::Usd, sc)
        .await
        .unwrap();
    assert!(fx::register_clearing(&admin, a, Currency::Usd, from)
        .await
        .is_err());
    let observed = sqlx::query_scalar("SELECT clock_timestamp()-interval '5 seconds'")
        .fetch_one(&admin)
        .await
        .unwrap();
    fx::publish_rate(
        &admin,
        a,
        &RatePublication {
            source_currency: Currency::Usd,
            target_currency: Currency::Jpy,
            rate: RateValue {
                numerator: MinorUnits::new(150).unwrap(),
                denominator: MinorUnits::new(1).unwrap(),
            },
            observed_at: observed,
            ttl_seconds: 300,
            source_system: "fixture".into(),
            source_ref: "fx-example".into(),
        },
    )
    .await
    .unwrap();
    let quote_req = json!({"source":{"amount_minor":"10001","currency":"USD"},"target_currency":"JPY","rounding":"half_even","ttl_seconds":1,"reference_id":Uuid::new_v4()});
    let q = call(
        &app,
        "POST",
        "/v1/fx/quotes",
        Some(&q_token),
        Some("quote"),
        Some(quote_req.clone()),
    )
    .await;
    assert_eq!(q.0, StatusCode::CREATED, "{}", q.1);
    let q: Quote = serde_json::from_value(q.1).unwrap();
    assert_eq!(q.calculation.target.amount_minor.get(), 15002);
    let req = json!({"quote_id":q.id,"source_account_id":from,"target_account_id":to,
        "actual_source":q.request.source,"actual_target":q.calculation.target,"evidence_source":"fixture-statement",
        "evidence_ref":"record-one","occurred_at":q.audit.created_at});
    let path = "/v1/fx/conversions";
    let mut bad = req.clone();
    bad["actual_target"]["amount_minor"] = json!("15003");
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&poster),
            Some("bad-amount"),
            Some(bad)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let mut wrong = req.clone();
    wrong["source_account_id"] = json!(tc);
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&poster),
            Some("bad-account"),
            Some(wrong)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let mut late = req.clone();
    late["occurred_at"] = json!(q.expires_at);
    assert_eq!(
        call(&app, "POST", path, Some(&poster), Some("late"), Some(late))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&q_token),
            Some("forbidden"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&foreign),
            Some("foreign"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(a)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(n, 0);
    // Independently verified evidence inside quote window is recordable after expiry.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (a, t, b) = (app.clone(), poster.clone(), req.clone());
        jobs.spawn(async move { call(&a, "POST", path, Some(&t), Some("record"), Some(b)).await });
    }
    let mut first_count = 0;
    let mut conversion = None;
    while let Some(out) = jobs.join_next().await {
        let (status, body, _) = out.unwrap();
        assert!(
            matches!(status, StatusCode::CREATED | StatusCode::OK),
            "{}",
            body
        );
        if status == StatusCode::CREATED {
            first_count += 1;
        }
        let c: Conversion = serde_json::from_value(body).unwrap();
        assert_eq!(c.source_clearing_id, sc);
        assert_eq!(c.target_clearing_id, tc);
        if let Some(old) = &conversion {
            assert_eq!(old, &c);
        } else {
            conversion = Some(c);
        }
    }
    assert_eq!(first_count, 1);
    let c = conversion.unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&poster),
            Some("another-key"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut new_req = req.clone();
    new_req["evidence_ref"] = json!("different-evidence");
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&poster),
            Some("record"),
            Some(new_req)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let q2 = call(
        &app,
        "POST",
        "/v1/fx/quotes",
        Some(&q_token),
        Some("quote2"),
        Some(quote_req),
    )
    .await;
    let q2: Quote = serde_json::from_value(q2.1).unwrap();
    let mut duplicated = req.clone();
    duplicated["quote_id"] = json!(q2.id);
    duplicated["occurred_at"] = json!(q2.audit.created_at);
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&poster),
            Some("same-external-evidence"),
            Some(duplicated)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("{path}/{}", c.id),
            Some(&read),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("{path}/{}", c.id),
            Some(&foreign),
            None,
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    for (account, net) in [
        (from, "-10001"),
        (sc, "10001"),
        (to, "15002"),
        (tc, "-15002"),
    ] {
        let b = call(
            &app,
            "GET",
            &format!("/v1/ledger/accounts/{account}/balance"),
            Some(&writer),
            None,
            None,
        )
        .await;
        assert_eq!(b.0, StatusCode::OK, "{}", b.1);
        assert_eq!(b.1["net_minor"], net);
    }
    let original = call(
        &app,
        "GET",
        &format!("/v1/ledger/journals/{}", c.source_journal_id),
        Some(&writer),
        None,
        None,
    )
    .await;
    assert_eq!(original.0, StatusCode::OK);
    let mut generic = original.1["posting"].clone();
    generic["source_system"] = json!("manual");
    generic["source_event_id"] = json!("single-leg-reversal");
    generic["reversal_of"] = json!(c.source_journal_id);
    for line in generic["lines"].as_array_mut().unwrap() {
        line["side"] = json!(if line["side"] == "debit" {
            "credit"
        } else {
            "debit"
        });
    }
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/ledger/journals",
            Some(&writer),
            Some("single-leg"),
            Some(generic)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let reverse_path = format!("{path}/{}/reversal", c.id);
    let correction = json!({"reason_ref":"fixture-correction"});
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (a, t, b, u) = (
            app.clone(),
            poster.clone(),
            correction.clone(),
            reverse_path.clone(),
        );
        jobs.spawn(async move { call(&a, "POST", &u, Some(&t), Some("reverse"), Some(b)).await });
    }
    let mut count = 0;
    let mut rev = None;
    while let Some(out) = jobs.join_next().await {
        let (status, body, _) = out.unwrap();
        assert!(
            matches!(status, StatusCode::CREATED | StatusCode::OK),
            "{}",
            body
        );
        if status == StatusCode::CREATED {
            count += 1;
        }
        let r: Reversal = serde_json::from_value(body).unwrap();
        if let Some(old) = &rev {
            assert_eq!(old, &r);
        } else {
            rev = Some(r);
        }
    }
    assert_eq!(count, 1);
    let rev = rev.unwrap();
    assert_eq!(rev.conversion_id, c.id);
    assert_eq!(
        call(
            &app,
            "POST",
            &reverse_path,
            Some(&poster),
            Some("reverse-twice"),
            Some(correction)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&app, "GET", &reverse_path, Some(&read), None, None)
            .await
            .0,
        StatusCode::OK
    );
    for account in [from, sc, to, tc] {
        let b = call(
            &app,
            "GET",
            &format!("/v1/ledger/accounts/{account}/balance"),
            Some(&writer),
            None,
            None,
        )
        .await;
        assert_eq!(b.1["net_minor"], "0");
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(a)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(n, 4);
    // A balanced but orphaned reserved journal is rejected at COMMIT.
    let mut tx = admin.begin().await.unwrap();
    let jid = Uuid::new_v4();
    let reference = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,reference_id,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,'USD','kepler.fx.v1',$3,$4,'orphan-fixture',$5,$6,$7,$8)")
        .bind(a).bind(jid).bind(format!("{reference}:source")).bind(reference).bind(vec![0u8;32]).bind(poster_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) VALUES($1,$2,$3,'USD','debit',1),($1,$2,$4,'USD','credit',1)")
        .bind(a).bind(jid).bind(sc).bind(from).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    // Explicit physical failure after first leg: deferred pair/FK checking rolls
    // back the parent and the already-inserted balanced source journal together.
    let mut tx = admin.begin().await.unwrap();
    let cid = Uuid::new_v4();
    let first_leg = Uuid::new_v4();
    let absent_leg = Uuid::new_v4();
    let corr = Uuid::new_v4();
    let request = Uuid::new_v4();
    sqlx::query("INSERT INTO kepler_payments.fx_conversions(tenant_id,id,quote_id,source_currency,target_currency,source_minor,target_minor,source_account_id,target_account_id,source_clearing_id,target_clearing_id,evidence_source,evidence_ref,occurred_at,source_journal_id,target_journal_id,idempotency_key,request_hash,actor_id,correlation_id,request_id,created_at) VALUES($1,$2,$3,'USD','JPY',10001,15002,$4,$5,$6,$7,'fixture','half-post-fixture',$8,$9,$10,'half-post-fixture',$11,$12,$13,$14,clock_timestamp())")
        .bind(a).bind(cid).bind(q2.id).bind(from).bind(to).bind(sc).bind(tc).bind(q2.audit.created_at).bind(first_leg).bind(absent_leg)
        .bind(vec![0u8;32]).bind(poster_id).bind(corr).bind(request).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,reference_id,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,'USD','kepler.fx.v1',$3,$4,'half-source-fixture',$5,$6,$7,$8)")
        .bind(a).bind(first_leg).bind(format!("{cid}:source")).bind(cid).bind(vec![0u8;32]).bind(poster_id).bind(corr).bind(request).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) VALUES($1,$2,$3,'USD','debit',10001),($1,$2,$4,'USD','credit',10001)")
        .bind(a).bind(first_leg).bind(sc).bind(from).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    let orphan_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.fx_conversions WHERE tenant_id=$1 AND id=$2",
    )
    .bind(a)
    .bind(cid)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(orphan_count, 0);
    assert!(sqlx::query(
        "UPDATE kepler_payments.fx_conversions SET evidence_ref=evidence_ref WHERE tenant_id=$1"
    )
    .bind(a)
    .execute(&admin)
    .await
    .is_err());
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(a)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(n, 4);
}

#[tokio::test]
async fn settlement_split_capture_adjustment_and_fenced_batch_lifecycle() {
    use kepler_payments_domain::settlement::{CaptureAllocation, CaptureEvidencePage};
    use kepler_payments_domain::{
        lifecycle::{OperationKind, Status},
        settlement::{BatchStatus, BatchView, Plan, PlanView},
        Currency, MinorUnits,
    };
    use kepler_payments_protocol::*;
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        lifecycle::Trace,
        providers,
    };
    struct Confirmed(Route);
    impl PaymentAdapter for Confirmed {
        fn route(&self) -> &Route {
            &self.0
        }
        fn execute<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                Ok(Observation {
                    identity: r.identity.clone(),
                    evidence_id: format!("evt-{}", r.identity.operation_id),
                    provider_operation_ref: format!("fixture-{}", r.identity.operation_id),
                    status: ProviderStatus::Confirmed,
                    observed_at: chrono::Utc::now(),
                    fee: None,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            self.execute(r)
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            _: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Authentication,
                })
            })
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let tenant_id = tenant(&admin).await;
    let foreign_tenant = tenant(&admin).await;
    let (_, foreign) = credential(&admin, foreign_tenant, "settlement_reader").await;
    let (_, writer) = credential(&admin, tenant_id, "intent_writer").await;
    let (_, payment_op) = credential(&admin, tenant_id, "payment_operator").await;
    let (_, executor) = credential(&admin, tenant_id, "payment_executor").await;
    let p = auth::authenticate(&runtime, &executor).await.unwrap();
    let (_, ledger) = credential(&admin, tenant_id, "ledger_writer").await;
    let (_, operator) = credential(&admin, tenant_id, "settlement_operator").await;
    let (_, approver) = credential(&admin, tenant_id, "settlement_approver").await;
    let (_, recorder) = credential(&admin, tenant_id, "settlement_recorder").await;
    let (_, reader) = credential(&admin, tenant_id, "settlement_reader").await;
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id,
        account_ref: "fixture-settlement".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [
                OperationKind::Authorize,
                OperationKind::Capture,
                OperationKind::Cancel,
            ]
            .into_iter()
            .map(|kind| Capability {
                action: kind.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(200000).unwrap(),
                partial: kind == OperationKind::Capture,
                lookup: true,
            })
            .collect(),
        },
    };
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let adapter = Confirmed(route.clone());
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("draft"),
        Some(
            json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"150000","currency":"USD"}}),
        ),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED, "{}", draft.1);
    let intent = draft.1["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let plan_path = format!("/v1/payment-intents/{intent}/settlement-plan");
    let collection = fx_asset(&app, &ledger, "collection-receivable", "USD").await;
    let disbursement = fx_asset(&app, &ledger, "disbursement-bank", "USD").await;
    let supplier = Uuid::new_v4();
    let agency = Uuid::new_v4();
    let processor = Uuid::new_v4();
    let due: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT clock_timestamp()-interval '1 day'")
            .fetch_one(&admin)
            .await
            .unwrap();
    let mut components = Vec::new();
    let mut ids = Vec::new();
    let mut accounts = Vec::new();
    for (code, kind, partner, rule) in [
        (
            "supplier",
            "supplier",
            Some(supplier),
            json!({"kind":"fixed","amount_minor":"100000"}),
        ),
        (
            "operator",
            "operator_commission",
            Some(agency),
            json!({"kind":"percentage","bps":1000}),
        ),
        (
            "processor",
            "processor_fee",
            Some(processor),
            json!({"kind":"fixed","amount_minor":"3000"}),
        ),
        (
            "margin",
            "platform_margin",
            None,
            json!({"kind":"remainder"}),
        ),
        (
            "reserve",
            "refund_reserve",
            None,
            json!({"kind":"fixed","amount_minor":"0"}),
        ),
    ] {
        let a = call(
            &app,
            "POST",
            "/v1/ledger/accounts",
            Some(&ledger),
            Some(code),
            Some(
                json!({"code":code,"class":"liability","currency":"USD","counterparty_id":partner}),
            ),
        )
        .await;
        assert_eq!(a.0, StatusCode::CREATED, "{}", a.1);
        let account = a.1["id"].as_str().unwrap().parse::<Uuid>().unwrap();
        let id = Uuid::new_v4();
        accounts.push(account);
        ids.push(id);
        components.push(json!({"id":id,"reference_id":Uuid::new_v4(),"kind":kind,"partner_id":partner,"due_at":partner.map(|_|due),"payable_account_id":account,"rule":rule}));
    }
    let input = json!({"collection_account_id":collection,"components":components});
    assert_eq!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&reader),
            Some("plan"),
            Some(input.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let create = call(
        &app,
        "POST",
        &plan_path,
        Some(&operator),
        Some("plan"),
        Some(input.clone()),
    )
    .await;
    assert_eq!(create.0, StatusCode::CREATED, "{}", create.1);
    let plan: Plan = serde_json::from_value(create.1.clone()).unwrap();
    let mut reordered = input.clone();
    reordered["components"].as_array_mut().unwrap().reverse();
    let replay = call(
        &app,
        "POST",
        &plan_path,
        Some(&operator),
        Some("plan"),
        Some(reordered),
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK);
    assert_eq!(replay.1, create.1);
    let path = format!("/v1/settlement/plans/{}", plan.id);
    assert_eq!(
        call(&app, "GET", &path, Some(&foreign), None, None).await.0,
        StatusCode::NOT_FOUND
    );
    let cmd_path = format!("/v1/payment-intents/{intent}/lifecycle/commands");
    let cmd = call(
        &app,
        "POST",
        &cmd_path,
        Some(&payment_op),
        Some("authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(cmd.0, StatusCode::ACCEPTED, "{}", cmd.1);
    let operation = cmd.1["last_operation"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let decision = plan_test(&app, intent, &payment_op, "routing", vec![]).await;
    let trace = || Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let authorized = adapter_engine::dispatch(
        &runtime,
        &adapter,
        Execution {
            principal: p,
            intent,
            operation,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: trace(),
        },
        Some(
            routing::RoutedInstrument::new(
                route.id,
                decision.id,
                InstrumentRef::new("pm_fixture".into()).unwrap(),
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(authorized.status, Status::Authorized);
    let event_id = |operation| {
        let admin = admin.clone();
        async move {
            sqlx::query_scalar::<_,Uuid>("SELECT id FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 AND event_type='provider_evidence'").bind(tenant_id).bind(intent).bind(operation).fetch_one(&admin).await.unwrap()
        }
    };
    let auth_event = event_id(operation).await;
    let fund_path = format!("{path}/funding");
    assert_eq!(
        call(
            &app,
            "POST",
            &fund_path,
            Some(&operator),
            Some("bad-event"),
            Some(json!({"capture_event_id":auth_event}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut capture_ids = Vec::new();
    for (key, amount, expected) in [
        ("capture1", "60000", Status::PartiallyCaptured),
        ("capture2", "90000", Status::Captured),
    ] {
        let r = call(
            &app,
            "POST",
            &cmd_path,
            Some(&payment_op),
            Some(key),
            Some(json!({"kind":"capture","money":{"currency":"USD","amount_minor":amount}})),
        )
        .await;
        assert_eq!(r.0, StatusCode::ACCEPTED, "{}", r.1);
        let operation = r.1["last_operation"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let state = adapter_engine::dispatch(
            &runtime,
            &adapter,
            Execution {
                principal: p,
                intent,
                operation,
                method: Method::Card,
                routing_decision_id: None,
                trace: trace(),
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(state.status, expected);
        capture_ids.push(event_id(operation).await);
    }
    let evidence_path = format!("{path}/funding-evidence");
    let first_page = call(
        &app,
        "GET",
        &format!("{evidence_path}?limit=1"),
        Some(&reader),
        None,
        None,
    )
    .await;
    assert_eq!(first_page.0, StatusCode::OK);
    let first_page: CaptureEvidencePage = serde_json::from_value(first_page.1).unwrap();
    assert!(first_page.valid(plan.id, 0, 1));
    assert_eq!(first_page.entries[0].capture_event_id, capture_ids[0]);
    assert_eq!(
        first_page.entries[0].allocation,
        CaptureAllocation::Unallocated
    );
    let after = first_page.next_after.unwrap();
    let second_page = call(
        &app,
        "GET",
        &format!("{evidence_path}?after={after}&limit=1"),
        Some(&reader),
        None,
        None,
    )
    .await;
    assert_eq!(second_page.0, StatusCode::OK);
    let second_page: CaptureEvidencePage = serde_json::from_value(second_page.1).unwrap();
    assert!(second_page.valid(plan.id, after, 1));
    assert_eq!(second_page.entries[0].capture_event_id, capture_ids[1]);
    assert_eq!(
        second_page.entries[0].allocation,
        CaptureAllocation::Unallocated
    );
    assert_eq!(second_page.next_after, None);
    let fund2 = json!({"capture_event_id":capture_ids[1]});
    assert_eq!(
        call(
            &app,
            "POST",
            &fund_path,
            Some(&operator),
            Some("f2"),
            Some(fund2.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut concurrent = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let app = app.clone();
        let token = operator.clone();
        let path = fund_path.clone();
        let capture = capture_ids[0];
        concurrent.spawn(async move {
            call(
                &app,
                "POST",
                &path,
                Some(&token),
                Some("f1"),
                Some(json!({"capture_event_id":capture})),
            )
            .await
        });
    }
    let mut created = 0;
    let mut first = None;
    while let Some(result) = concurrent.join_next().await {
        let r = result.unwrap();
        assert!(
            matches!(r.0, StatusCode::OK | StatusCode::CREATED),
            "{} {}",
            r.0,
            r.1
        );
        if r.0 == StatusCode::CREATED {
            created += 1;
        }
        if let Some(v) = &first {
            assert_eq!(&r.1, v);
        } else {
            first = Some(r.1);
        }
    }
    assert_eq!(created, 1);
    let first = first.unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &fund_path,
            Some(&operator),
            Some("f1-duplicate"),
            Some(json!({"capture_event_id":capture_ids[0]}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let second = call(
        &app,
        "POST",
        &fund_path,
        Some(&operator),
        Some("f2"),
        Some(fund2),
    )
    .await;
    assert_eq!(second.0, StatusCode::CREATED, "{}", second.1);
    let posted = call(&app, "GET", &evidence_path, Some(&reader), None, None).await;
    assert_eq!(posted.0, StatusCode::OK);
    let posted: CaptureEvidencePage = serde_json::from_value(posted.1).unwrap();
    assert_eq!(posted.entries.len(), 2);
    assert!(posted
        .entries
        .iter()
        .all(|e| e.allocation == CaptureAllocation::Allocated));
    assert_eq!(
        posted.entries[0].funding_id,
        first["id"].as_str().unwrap().parse().ok()
    );
    assert_eq!(
        posted.entries[1].funding_id,
        second.1["id"].as_str().unwrap().parse().ok()
    );
    let view: PlanView =
        serde_json::from_value(call(&app, "GET", &path, Some(&reader), None, None).await.1)
            .unwrap();
    assert_eq!(
        view.positions
            .iter()
            .map(|v| v.accrued_minor.get())
            .sum::<i64>(),
        150000
    );
    assert!(view
        .positions
        .iter()
        .all(|v| v.accrued_minor == v.budget_minor));
    let adjust_path = format!("{path}/adjustments");
    let adjust=call(&app,"POST",&adjust_path,Some(&operator),Some("adjust"),Some(json!({"from_component_id":ids[0],"to_component_id":ids[4],"amount_minor":"10000","evidence_ref":"cancel-room-1"}))).await;
    assert_eq!(adjust.0, StatusCode::CREATED, "{}", adjust.1);
    assert_eq!(adjust.1["moved_accrued_minor"], "10000");
    let batches = "/v1/settlement/batches";
    let request = json!({"partner_id":supplier,"currency":"USD","disbursement_account_id":disbursement,"lines":[{"plan_id":plan.id,"component_id":ids[0],"amount_minor":"60000"}]});
    assert_eq!(
        call(
            &app,
            "POST",
            batches,
            Some(&operator),
            Some("b1"),
            Some(request.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let release_path = format!("{path}/releases");
    let release = |eligible, reference: &str| json!({"component_id":ids[0],"eligible":eligible,"evidence_ref":reference});
    assert_eq!(
        call(
            &app,
            "POST",
            &release_path,
            Some(&operator),
            Some("r1"),
            Some(release(true, "service-confirmed"))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let r = call(
        &app,
        "POST",
        &release_path,
        Some(&approver),
        Some("r1"),
        Some(release(true, "service-confirmed")),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    // Concurrent distinct requests for more than total free obligation: one winner.
    let mut jobs = tokio::task::JoinSet::new();
    for i in 0..8 {
        let app = app.clone();
        let operator = operator.clone();
        let request = request.clone();
        jobs.spawn(async move {
            call(
                &app,
                "POST",
                batches,
                Some(&operator),
                Some(&format!("batch-{i}")),
                Some(request),
            )
            .await
        });
    }
    let mut winner = None;
    while let Some(r) = jobs.join_next().await {
        let r = r.unwrap();
        if r.0 == StatusCode::CREATED {
            assert!(winner.replace(r.1).is_none());
        } else {
            assert_eq!(r.0, StatusCode::CONFLICT, "{}", r.1);
        }
    }
    let batch = winner.unwrap();
    let batch_id = batch["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let batch_path = format!("{batches}/{batch_id}");
    let commands = format!("{batch_path}/commands");
    let approval = json!({"kind":"approve","evidence_ref":"maker-checker-review"});
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&operator),
            Some("approve"),
            Some(approval.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let held = call(
        &app,
        "POST",
        &release_path,
        Some(&approver),
        Some("hold"),
        Some(release(false, "hold-review")),
    )
    .await;
    assert_eq!(held.0, StatusCode::CREATED, "{}", held.1);
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&approver),
            Some("approve"),
            Some(approval.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &release_path,
            Some(&approver),
            Some("r2"),
            Some(release(true, "reconfirmed"))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let approved = call(
        &app,
        "POST",
        &commands,
        Some(&approver),
        Some("approve"),
        Some(approval),
    )
    .await;
    assert_eq!(approved.0, StatusCode::CREATED, "{}", approved.1);
    let unknown = call(
        &app,
        "POST",
        &commands,
        Some(&recorder),
        Some("unknown"),
        Some(json!({"kind":"mark_unknown","evidence_ref":"bank-result-unknown"})),
    )
    .await;
    assert_eq!(unknown.0, StatusCode::CREATED, "{}", unknown.1);
    let view: PlanView =
        serde_json::from_value(call(&app, "GET", &path, Some(&reader), None, None).await.1)
            .unwrap();
    let supplier_pos = view
        .positions
        .iter()
        .find(|v| v.component_id == ids[0])
        .unwrap();
    assert_eq!(supplier_pos.reserved_minor.get(), 60000);
    assert_eq!(supplier_pos.free().unwrap(), 30000);
    let rejected=call(&app,"POST",&adjust_path,Some(&operator),Some("bad-adjust"),Some(json!({"from_component_id":ids[0],"to_component_id":ids[4],"amount_minor":"31000","evidence_ref":"bad"}))).await;
    assert_eq!(rejected.0, StatusCode::CONFLICT);
    let occurred: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .unwrap();
    let mut confirm = json!({"kind":"confirm","evidence_source":"fixture-bank","evidence_ref":"transfer-1","actual":{"amount_minor":"59999","currency":"USD"},"occurred_at":occurred});
    assert_eq!(
        call(
            &app,
            "POST",
            &commands,
            Some(&recorder),
            Some("confirm"),
            Some(confirm.clone())
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    confirm["actual"]["amount_minor"] = json!("60000");
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let app = app.clone();
        let path = commands.clone();
        let recorder = recorder.clone();
        let confirm = confirm.clone();
        jobs.spawn(async move {
            call(
                &app,
                "POST",
                &path,
                Some(&recorder),
                Some("confirm"),
                Some(confirm),
            )
            .await
        });
    }
    let mut created = 0;
    while let Some(r) = jobs.join_next().await {
        let r = r.unwrap();
        assert!(
            matches!(r.0, StatusCode::OK | StatusCode::CREATED),
            "{} {}",
            r.0,
            r.1
        );
        created += usize::from(r.0 == StatusCode::CREATED);
    }
    assert_eq!(created, 1);
    let b: BatchView = serde_json::from_value(
        call(&app, "GET", &batch_path, Some(&reader), None, None)
            .await
            .1,
    )
    .unwrap();
    assert_eq!(b.status, BatchStatus::Settled);
    assert_eq!(b.events.len(), 3);
    assert_eq!(
        call(&app, "GET", &batch_path, Some(&foreign), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let view: PlanView =
        serde_json::from_value(call(&app, "GET", &path, Some(&reader), None, None).await.1)
            .unwrap();
    let pos = view
        .positions
        .iter()
        .find(|v| v.component_id == ids[0])
        .unwrap();
    assert_eq!(
        (
            pos.reserved_minor.get(),
            pos.paid_minor.get(),
            pos.free().unwrap()
        ),
        (0, 60000, 30000)
    );
    let mut request2 = request.clone();
    request2["lines"][0]["amount_minor"] = json!("30000");
    let b2 = call(
        &app,
        "POST",
        batches,
        Some(&operator),
        Some("batch-cancel"),
        Some(request2),
    )
    .await;
    assert_eq!(b2.0, StatusCode::CREATED, "{}", b2.1);
    let cancel_path = format!("{batches}/{}/commands", b2.1["id"].as_str().unwrap());
    assert_eq!(
        call(
            &app,
            "POST",
            &cancel_path,
            Some(&approver),
            Some("cancel"),
            Some(json!({"kind":"cancel_unexecuted","evidence_ref":"no-transfer-submitted"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let view: PlanView =
        serde_json::from_value(call(&app, "GET", &path, Some(&reader), None, None).await.1)
            .unwrap();
    assert_eq!(
        view.positions
            .iter()
            .find(|v| v.component_id == ids[0])
            .unwrap()
            .reserved_minor
            .get(),
        0
    );
    let listed = call(
        &app,
        "GET",
        &format!("{batches}?partner_id={supplier}&currency=USD"),
        Some(&reader),
        None,
        None,
    )
    .await;
    assert_eq!(listed.0, StatusCode::OK, "{}", listed.1);
    assert_eq!(listed.1.as_array().unwrap().len(), 2);
    let reserved_journal=call(&app,"POST","/v1/ledger/journals",Some(&ledger),Some("forged"),Some(json!({"currency":"USD","source_system":"kepler.settlement.v1","source_event_id":"forgery","reference_id":null,"reversal_of":null,"lines":[{"account_id":collection,"side":"debit","amount_minor":"1"},{"account_id":accounts[0],"side":"credit","amount_minor":"1"}]}))).await;
    assert_eq!(reserved_journal.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/settlement/funding/{}", first["id"].as_str().unwrap()),
            Some(&reader),
            None,
            None
        )
        .await
        .1,
        first
    );

    // Generic ledger endpoint cannot reverse a settlement-owned journal, even with exact inverse lines.
    let original: Uuid = first["journal_id"].as_str().unwrap().parse().unwrap();
    let original_journal = call(
        &app,
        "GET",
        &format!("/v1/ledger/journals/{original}"),
        Some(&ledger),
        None,
        None,
    )
    .await;
    assert_eq!(original_journal.0, StatusCode::OK, "{}", original_journal.1);
    let mut inverse = original_journal.1["posting"]["lines"].clone();
    for line in inverse.as_array_mut().unwrap() {
        line["side"] = json!(if line["side"] == "debit" {
            "credit"
        } else {
            "debit"
        });
    }
    let denied=call(&app,"POST","/v1/ledger/journals",Some(&ledger),Some("generic-reversal"),Some(json!({
        "currency":"USD","source_system":"finance.manual","source_event_id":"generic-reversal","reference_id":null,"reversal_of":original,"lines":inverse
    }))).await;
    assert!(
        matches!(denied.0, StatusCode::BAD_REQUEST | StatusCode::CONFLICT),
        "{}",
        denied.1
    );
    // Database-level rollback: a balanced journal in the reserved namespace
    // without the corresponding immutable settlement record is rejected at commit.
    let actor = auth::authenticate(&runtime, &operator)
        .await
        .unwrap()
        .actor_id;
    let bad_id = Uuid::new_v4();
    let corr = Uuid::new_v4();
    let mut tx = admin.begin().await.unwrap();
    sqlx::query("INSERT INTO kepler_payments.ledger_journals(tenant_id,id,currency,source_system,source_event_id,idempotency_key,request_hash,actor_id,correlation_id,request_id) VALUES($1,$2,'USD','kepler.settlement.v1',$3,$3,$4,$5,$6,$6)").bind(tenant_id).bind(bad_id).bind(bad_id.to_string()).bind(vec![0u8;32]).bind(actor).bind(corr).execute(&mut *tx).await.unwrap();
    for (acct, side) in [(collection, "debit"), (accounts[0], "credit")] {
        sqlx::query("INSERT INTO kepler_payments.ledger_lines(tenant_id,journal_id,account_id,currency,side,amount_minor) VALUES($1,$2,$3,'USD',$4,1)").bind(tenant_id).bind(bad_id).bind(acct).bind(side).execute(&mut *tx).await.unwrap();
    }
    assert!(tx.commit().await.is_err());
    let orphan: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM kepler_payments.ledger_journals WHERE tenant_id=$1 AND id=$2)",
    )
    .bind(tenant_id)
    .bind(bad_id)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(!orphan);
    let journals:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1 AND source_system='kepler.settlement.v1'").bind(tenant_id).fetch_one(&admin).await.unwrap();
    assert_eq!(journals, 4);
    let notices:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1 AND event_type='settlement.changed.v1' AND resource_id=$2").bind(tenant_id).bind(intent).fetch_one(&admin).await.unwrap();
    assert_eq!(notices, 13);
    let unscoped: i64 =
        sqlx::query_scalar("SELECT count(*) FROM kepler_payments.settlement_positions")
            .fetch_one(&runtime)
            .await
            .unwrap();
    assert_eq!(unscoped, 0);
    assert!(sqlx::query(
        "UPDATE kepler_payments.settlement_plans SET total_minor=1 WHERE tenant_id=$1 AND id=$2"
    )
    .bind(tenant_id)
    .bind(plan.id)
    .execute(&admin)
    .await
    .is_err());
    // Exercise the actual database rule at the maximum i64 amount;
    // NUMERIC div, not rounded division, must match Rust's exact floor.
    let large=call(&app,"POST","/v1/payment-intents",Some(&writer),Some("large-draft"),Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":i64::MAX.to_string(),"currency":"USD"}}))).await;
    assert_eq!(large.0, StatusCode::CREATED, "{}", large.1);
    let large_intent = large.1["id"].as_str().unwrap();

    // Full refund after supplier payout: use exact gross capture attribution, explicit expense
    // for paid/non-free amounts, preserve prior payout evidence, and fence further batches.
    let (_, ro) = credential(&admin, tenant_id, "refund_operator").await;
    let (_, ra) = credential(&admin, tenant_id, "refund_approver").await;
    let (_, rr) = credential(&admin, tenant_id, "refund_recorder").await;
    let loss = call(
        &app,
        "POST",
        "/v1/ledger/accounts",
        Some(&ledger),
        Some("return-loss"),
        Some(
            json!({"code":"return-loss","class":"expense","currency":"USD","counterparty_id":null}),
        ),
    )
    .await;
    assert_eq!(loss.0, StatusCode::CREATED);
    // Restore the prior reserve reclassification before full refund.
    let restore=call(&app,"POST",&adjust_path,Some(&operator),Some("restore-reserve"),Some(json!({"from_component_id":ids[4],"to_component_id":ids[0],"amount_minor":"10000","evidence_ref":"restore-for-full-return"}))).await;
    assert_eq!(restore.0, StatusCode::CREATED, "{}", restore.1);
    let cap_path = format!("/v1/payment-intents/{intent}/return-capacity");
    let cap = call(&app, "GET", &cap_path, Some(&ro), None, None).await;
    assert_eq!(cap.0, StatusCode::OK, "{}", cap.1);
    let shares: Vec<Value> = cap.1["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["captured_minor"] != "0")
        .map(|x| json!({"component_id":x["component_id"],"amount_minor":x["captured_minor"]}))
        .collect();
    let req = json!({"intent_id":intent,"money":{"currency":"USD","amount_minor":"150000"},"shares":shares,"loss_account_id":loss.1["id"],"reason_ref":"full-return","opening_evidence":null});
    let prepared = call(
        &app,
        "POST",
        "/v1/refunds",
        Some(&ro),
        Some("full-refund"),
        Some(req.clone()),
    )
    .await;
    assert_eq!(prepared.0, StatusCode::CREATED, "{}", prepared.1);
    assert!(prepared.1["allocations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["loss_minor"] == "60000"));
    let mut batch_after = request.clone();
    batch_after["lines"][0]["amount_minor"] = json!("1");
    assert_eq!(
        call(
            &app,
            "POST",
            batches,
            Some(&operator),
            Some("payout-fenced"),
            Some(batch_after)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let rp = format!(
        "/v1/returns/{}/commands",
        prepared.1["id"].as_str().unwrap()
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &rp,
            Some(&ra),
            Some("cancel-full"),
            Some(json!({"kind":"cancel"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let prepared = call(
        &app,
        "POST",
        "/v1/refunds",
        Some(&ro),
        Some("full-refund-retry"),
        Some(req),
    )
    .await;
    assert_eq!(prepared.0, StatusCode::CREATED, "{}", prepared.1);
    let rp = format!(
        "/v1/returns/{}/commands",
        prepared.1["id"].as_str().unwrap()
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &rp,
            Some(&ra),
            Some("approve-full"),
            Some(json!({"kind":"approve"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &rp,
            Some(&ro),
            Some("claim-full"),
            Some(json!({"kind":"claim"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let payment_ref:String=sqlx::query_scalar("SELECT snapshot->>'authorization_provider_id' FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 ORDER BY sequence DESC LIMIT 1").bind(tenant_id).bind(intent).fetch_one(&admin).await.unwrap();
    let observed: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .unwrap();
    let evidence = json!({"route_id":route.id,"payment_ref":payment_ref,"external_ref":"fixture-full-return","evidence_ref":"fixture-full-success","money":{"amount_minor":"150000","currency":"USD"},"observed_at":observed});
    let full = call(
        &app,
        "POST",
        &rp,
        Some(&rr),
        Some("confirm-full"),
        Some(json!({"kind":"succeed","evidence":evidence})),
    )
    .await;
    assert_eq!(full.0, StatusCode::CREATED, "{}", full.1);
    let cap = call(&app, "GET", &cap_path, Some(&ro), None, None).await;
    assert!(cap.1["components"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["available_minor"] == "0"));
    let journal = call(
        &app,
        "GET",
        &format!(
            "/v1/ledger/journals/{}",
            full.1["journal_id"].as_str().unwrap()
        ),
        Some(&ledger),
        None,
        None,
    )
    .await;
    assert!(journal.1["posting"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["account_id"] == loss.1["id"]
            && l["amount_minor"] == "60000"
            && l["side"] == "debit"));
    let large_plan=call(&app,"POST",&format!("/v1/payment-intents/{large_intent}/settlement-plan"),Some(&operator),Some("large-plan"),Some(json!({"collection_account_id":collection,"components":[
        {"id":Uuid::new_v4(),"reference_id":Uuid::new_v4(),"kind":"platform_margin","partner_id":null,"payable_account_id":accounts[3],"due_at":null,"rule":{"kind":"percentage","bps":9999}},
        {"id":Uuid::new_v4(),"reference_id":Uuid::new_v4(),"kind":"refund_reserve","partner_id":null,"payable_account_id":accounts[4],"due_at":null,"rule":{"kind":"remainder"}}
    ]}))).await;
    assert_eq!(large_plan.0, StatusCode::CREATED, "{}", large_plan.1);
    let large_plan: Plan = serde_json::from_value(large_plan.1).unwrap();
    assert_eq!(
        large_plan
            .components
            .iter()
            .map(|c| i128::from(c.initial_budget_minor.get()))
            .sum::<i128>(),
        i128::from(i64::MAX)
    );
    drain_all_outbox(&admin, &app, tenant_id).await;
}

/// Independent travel contract with real PostgreSQL guards. Provider observations
/// are only produced by the existing test-only adapter in this test binary.
#[tokio::test]
async fn travel_schedule_concurrency_service_and_capture_allocation() {
    use kepler_payments_domain::{
        lifecycle::{OperationKind, Status},
        Currency, MinorUnits,
    };
    use kepler_payments_protocol::*;
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        lifecycle::Trace,
        providers,
    };
    struct Confirmed(Route);
    impl PaymentAdapter for Confirmed {
        fn route(&self) -> &Route {
            &self.0
        }
        fn execute<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                Ok(Observation {
                    identity: r.identity.clone(),
                    evidence_id: format!("evt-{}", r.identity.operation_id),
                    provider_operation_ref: format!("fixture-{}", r.identity.operation_id),
                    status: ProviderStatus::Confirmed,
                    observed_at: chrono::Utc::now(),
                    fee: None,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            self.execute(r)
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            _: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Authentication,
                })
            })
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    let app = http::router(runtime.clone());
    let t = tenant(&admin).await;
    let t2 = tenant(&admin).await;
    let (_, foreign) = credential(&admin, t2, "travel_reader").await;
    let (_, travel) = credential(&admin, t, "travel_operator").await;
    let (_, reader) = credential(&admin, t, "travel_reader").await;
    let (_, writer) = credential(&admin, t, "intent_writer").await;
    let (_, ledger) = credential(&admin, t, "ledger_writer").await;
    let (_, settlement) = credential(&admin, t, "settlement_operator").await;
    let (_, payment) = credential(&admin, t, "payment_operator").await;
    let (_, executor) = credential(&admin, t, "payment_executor").await;
    let exec = auth::authenticate(&runtime, &executor).await.unwrap();
    let collection = fx_asset(&app, &ledger, "travel-collection", "USD").await;
    let partner = Uuid::new_v4();
    let b = Uuid::new_v4();
    let flight = Uuid::new_v4();
    let margin = Uuid::new_v4();
    let deposit = Uuid::new_v4();
    let final_id = Uuid::new_v4();
    let due: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT clock_timestamp()+interval '1 day'")
            .fetch_one(&admin)
            .await
            .unwrap();
    let mut components = vec![];
    for (id, code, kind, service, partner, budget, units) in [
        (
            flight,
            "travel-flight",
            "supplier",
            "flight",
            Some(partner),
            "120000",
            4,
        ),
        (
            margin,
            "travel-margin",
            "platform_margin",
            "platform_margin",
            None,
            "30000",
            0,
        ),
    ] {
        let a = call(
            &app,
            "POST",
            "/v1/ledger/accounts",
            Some(&ledger),
            Some(code),
            Some(
                json!({"code":code,"class":"liability","currency":"USD","counterparty_id":partner}),
            ),
        )
        .await;
        assert_eq!(a.0, StatusCode::CREATED, "{}", a.1);
        components.push(json!({"definition":{"id":id,"reference_id":Uuid::new_v4(),"kind":kind,"partner_id":partner,"payable_account_id":a.1["id"],"due_at":partner.map(|_|due),"rule":{"kind":"fixed","amount_minor":budget}},"service_kind":service,"external_ref":code,"service_units":units}));
    }
    let body = json!({"booking_id":b,"booking_ref":"backend-booking-42","journey_id":"journey-42","package_id":"package-42","agency_id":"agency-42","group_id":null,"corporate_id":null,"invoice_ref":null,"price_ref":"sealed-quote-42","kind":"family","traveler_count":4,"money":{"currency":"USD","amount_minor":"150000"},"collection_account_id":collection,"components":components,"installments":[{"id":deposit,"kind":"deposit","due_at":due,"shares":[{"component_id":flight,"amount_minor":"40000"},{"component_id":margin,"amount_minor":"10000"}]},{"id":final_id,"kind":"final","due_at":due+chrono::Duration::days(2),"shares":[{"component_id":flight,"amount_minor":"80000"},{"component_id":margin,"amount_minor":"20000"}]}]});
    let contracts = "/v1/travel/contracts";
    let path = format!("/v1/travel/bookings/{b}");
    let issue = format!("{path}/attempts");
    let reductions = format!("{path}/reductions");
    let services = format!("{path}/service-reports");
    assert_eq!(
        call(
            &app,
            "POST",
            contracts,
            Some(&reader),
            Some("contract"),
            Some(body.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut bad = body.clone();
    bad["installments"][0]["shares"][0]["amount_minor"] = json!("40001");
    assert_eq!(
        call(
            &app,
            "POST",
            contracts,
            Some(&travel),
            Some("bad"),
            Some(bad)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let r = call(
        &app,
        "POST",
        contracts,
        Some(&travel),
        Some("contract"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    assert_eq!(
        call(
            &app,
            "POST",
            contracts,
            Some(&travel),
            Some("contract"),
            Some(body.clone())
        )
        .await
        .1,
        r.1
    );
    assert_eq!(
        call(&app, "GET", &path, Some(&foreign), None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/payment-intents",
            Some(&writer),
            Some("bypass"),
            Some(json!({"booking_id":b,"money":{"currency":"USD","amount_minor":"1"}}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let reduction = json!({"installment_id":final_id,"component_id":flight,"amount_minor":"10000","evidence_ref":"cancel-flight-part"});
    let r = call(
        &app,
        "POST",
        &reductions,
        Some(&travel),
        Some("reduce"),
        Some(reduction.clone()),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    let report = json!({"component_id":flight,"fulfilled_units":1,"canceled_units":1,"evidence_ref":"service-rev-1"});
    let r = call(
        &app,
        "POST",
        &services,
        Some(&travel),
        Some("service"),
        Some(report),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    assert_eq!(call(&app,"POST",&services,Some(&travel),Some("bad-service"),Some(json!({"component_id":flight,"fulfilled_units":0,"canceled_units":1,"evidence_ref":"service-rev-2"}))).await.0,StatusCode::CONFLICT);
    let request = json!({"installment_id":deposit});
    let (a, c) = tokio::join!(
        call(
            &app,
            "POST",
            &issue,
            Some(&travel),
            Some("attempt-1"),
            Some(request.clone())
        ),
        call(
            &app,
            "POST",
            &issue,
            Some(&travel),
            Some("attempt-2"),
            Some(request.clone())
        )
    );
    assert!(
        (a.0 == StatusCode::CREATED && c.0 == StatusCode::CONFLICT)
            || (c.0 == StatusCode::CREATED && a.0 == StatusCode::CONFLICT),
        "{a:?} {c:?}"
    );
    let (attempt, key) = if a.0 == StatusCode::CREATED {
        (a.1, "attempt-1")
    } else {
        (c.1, "attempt-2")
    };
    assert_eq!(attempt["money"]["amount_minor"], "50000");
    assert_eq!(
        call(
            &app,
            "POST",
            &issue,
            Some(&travel),
            Some(key),
            Some(request.clone())
        )
        .await
        .1,
        attempt
    );
    let intent: Uuid = attempt["intent_id"].as_str().unwrap().parse().unwrap();
    let cmd = format!("/v1/payment-intents/{intent}/lifecycle/commands");
    let r = call(
        &app,
        "POST",
        &cmd,
        Some(&payment),
        Some("authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CONFLICT, "{}", r.1);
    let plan_path = format!("/v1/payment-intents/{intent}/settlement-plan");
    let mut forged = attempt["settlement_plan"].clone();
    let x = forged["components"].as_array_mut().unwrap();
    x[0]["reference_id"] = json!(Uuid::new_v4());
    assert_ne!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&settlement),
            Some("forged"),
            Some(forged)
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let plan = call(
        &app,
        "POST",
        &plan_path,
        Some(&settlement),
        Some("plan"),
        Some(attempt["settlement_plan"].clone()),
    )
    .await;
    assert_eq!(plan.0, StatusCode::CREATED, "{}", plan.1);
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: t,
        account_ref: "fixture-travel".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [
                OperationKind::Authorize,
                OperationKind::Capture,
                OperationKind::Cancel,
            ]
            .into_iter()
            .map(|kind| Capability {
                action: kind.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(200000).unwrap(),
                partial: kind == OperationKind::Capture,
                lookup: true,
            })
            .collect(),
        },
    };
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let adapter = Confirmed(route.clone());
    let trace = || Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let r = call(
        &app,
        "POST",
        &cmd,
        Some(&payment),
        Some("authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(r.0, StatusCode::ACCEPTED, "{}", r.1);
    let op = r.1["last_operation"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let decision = plan_test(&app, intent, &payment, "routing", vec![]).await;
    let state = adapter_engine::dispatch(
        &runtime,
        &adapter,
        Execution {
            principal: exec,
            intent,
            operation: op,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: trace(),
        },
        Some(
            routing::RoutedInstrument::new(
                route.id,
                decision.id,
                InstrumentRef::new("pm_fixture".into()).unwrap(),
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(state.status, Status::Authorized);
    let r = call(
        &app,
        "POST",
        &cmd,
        Some(&payment),
        Some("capture"),
        Some(json!({"kind":"capture","money":{"currency":"USD","amount_minor":"50000"}})),
    )
    .await;
    assert_eq!(r.0, StatusCode::ACCEPTED, "{}", r.1);
    let op: Uuid = r.1["last_operation"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let state = adapter_engine::dispatch(
        &runtime,
        &adapter,
        Execution {
            principal: exec,
            intent,
            operation: op,
            method: Method::Card,
            routing_decision_id: None,
            trace: trace(),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(state.status, Status::Captured);
    let r = call(
        &app,
        "POST",
        &issue,
        Some(&travel),
        Some("final-blocked"),
        Some(json!({"installment_id":final_id})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CONFLICT, "{}", r.1);
    let event:Uuid=sqlx::query_scalar("SELECT id FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 AND event_type='provider_evidence'").bind(t).bind(intent).bind(op).fetch_one(&admin).await.unwrap();
    let fund = call(
        &app,
        "POST",
        &format!(
            "/v1/settlement/plans/{}/funding",
            plan.1["id"].as_str().unwrap()
        ),
        Some(&settlement),
        Some("fund"),
        Some(json!({"capture_event_id":event})),
    )
    .await;
    assert_eq!(fund.0, StatusCode::CREATED, "{}", fund.1);
    let view = call(&app, "GET", &path, Some(&reader), None, None).await;
    assert_eq!(view.0, StatusCode::OK, "{}", view.1);
    assert_eq!(
        view.1["installments"][0]["confirmed_captured_minor"],
        "50000"
    );
    assert_eq!(view.1["installments"][0]["unallocated_minor"], "0");
    let r = call(
        &app,
        "POST",
        &issue,
        Some(&travel),
        Some("final"),
        Some(json!({"installment_id":final_id})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    assert_eq!(r.1["money"]["amount_minor"], "90000");
    let final_intent = r.1["intent_id"].as_str().unwrap();
    let r = call(
        &app,
        "POST",
        &format!("/v1/payment-intents/{final_intent}/lifecycle/commands"),
        Some(&payment),
        Some("cancel-final"),
        Some(json!({"kind":"cancel"})),
    )
    .await;
    assert_eq!(r.0, StatusCode::ACCEPTED, "{}", r.1);
    let r=call(&app,"POST",&reductions,Some(&travel),Some("paid-reduce"),Some(json!({"installment_id":deposit,"component_id":flight,"amount_minor":"1000","evidence_ref":"paid-cancel"}))).await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    let r = call(
        &app,
        "POST",
        &issue,
        Some(&travel),
        Some("final-credit-blocked"),
        Some(json!({"installment_id":final_id})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CONFLICT, "{}", r.1);
    let view = call(&app, "GET", &path, Some(&reader), None, None).await;
    assert!(view.1["positions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["credit_required_minor"] == "1000"));

    // Block 11: concurrent partial refunds reserve the same travel credit once.
    let (_, refund_operator) = credential(&admin, t, "refund_operator").await;
    let (_, refund_approver) = credential(&admin, t, "refund_approver").await;
    let (_, refund_recorder) = credential(&admin, t, "refund_recorder").await;
    let (_, refund_reader) = credential(&admin, t, "refund_reader").await;
    let (_, foreign_refund) = credential(&admin, t2, "refund_reader").await;
    let payment_ref = state.authorization_provider_id.clone().unwrap();
    let refund_body = json!({"intent_id":intent,"money":{"currency":"USD","amount_minor":"1000"},"shares":[{"component_id":flight,"amount_minor":"1000"}],"loss_account_id":null,"reason_ref":"paid-cancel","opening_evidence":null});
    let mut excess = refund_body.clone();
    excess["money"]["amount_minor"] = json!("1001");
    excess["shares"][0]["amount_minor"] = json!("1001");
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/refunds",
            Some(&refund_operator),
            Some("excess-refund"),
            Some(excess)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (r1, r2) = tokio::join!(
        call(
            &app,
            "POST",
            "/v1/refunds",
            Some(&refund_operator),
            Some("refund-one"),
            Some(refund_body.clone())
        ),
        call(
            &app,
            "POST",
            "/v1/refunds",
            Some(&refund_operator),
            Some("refund-two"),
            Some(refund_body.clone())
        )
    );
    assert!(
        (r1.0 == StatusCode::CREATED && r2.0 == StatusCode::CONFLICT)
            || (r2.0 == StatusCode::CREATED && r1.0 == StatusCode::CONFLICT),
        "{r1:?} {r2:?}"
    );
    let (case, case_key) = if r1.0 == StatusCode::CREATED {
        (r1.1, "refund-one")
    } else {
        (r2.1, "refund-two")
    };
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/refunds",
            Some(&refund_operator),
            Some(case_key),
            Some(refund_body.clone())
        )
        .await
        .1,
        case
    );
    let case_id = case["id"].as_str().unwrap();
    let case_path = format!("/v1/returns/{case_id}");
    let return_cmd = format!("{case_path}/commands");
    assert_eq!(
        call(&app, "GET", &case_path, Some(&foreign_refund), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_operator),
            Some("approve-wrong"),
            Some(json!({"kind":"approve"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_operator),
            Some("early-claim"),
            Some(json!({"kind":"claim"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let approve = call(
        &app,
        "POST",
        &return_cmd,
        Some(&refund_approver),
        Some("approve-return"),
        Some(json!({"kind":"approve"})),
    )
    .await;
    assert_eq!(approve.0, StatusCode::CREATED, "{}", approve.1);
    let claim = call(
        &app,
        "POST",
        &return_cmd,
        Some(&refund_operator),
        Some("claim-return"),
        Some(json!({"kind":"claim"})),
    )
    .await;
    assert_eq!(claim.0, StatusCode::CREATED, "{}", claim.1);
    let unknown = call(
        &app,
        "POST",
        &return_cmd,
        Some(&refund_recorder),
        Some("unknown-return"),
        Some(json!({"kind":"mark_unknown"})),
    )
    .await;
    assert_eq!(unknown.0, StatusCode::CREATED, "{}", unknown.1);
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_approver),
            Some("unsafe-cancel"),
            Some(json!({"kind":"cancel"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_operator),
            Some("unsafe-claim"),
            Some(json!({"kind":"claim"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let evidence_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .unwrap();
    let evidence = |external: &str, reference: &str, amount: &str| json!({"route_id":route.id,"payment_ref":payment_ref,"external_ref":external,"evidence_ref":reference,"money":{"currency":"USD","amount_minor":amount},"observed_at":evidence_at});
    let good =
        json!({"kind":"succeed","evidence":evidence("fixture-refund-1","refund-success","1000")});
    let bad =
        json!({"kind":"succeed","evidence":evidence("fixture-refund-1","wrong-amount","1001")});
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_recorder),
            Some("invalid-evidence"),
            Some(bad)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let succeeded = call(
        &app,
        "POST",
        &return_cmd,
        Some(&refund_recorder),
        Some("confirm-return"),
        Some(good.clone()),
    )
    .await;
    assert_eq!(succeeded.0, StatusCode::CREATED, "{}", succeeded.1);
    assert!(succeeded.1["journal_id"].is_string());
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_recorder),
            Some("confirm-return"),
            Some(good.clone())
        )
        .await
        .1,
        succeeded.1
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &return_cmd,
            Some(&refund_recorder),
            Some("duplicate-return"),
            Some(good)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let cview = call(&app, "GET", &case_path, Some(&refund_reader), None, None).await;
    assert_eq!(cview.1["status"], "succeeded");
    let history = call(
        &app,
        "GET",
        &format!("{case_path}/events?after=1&limit=2"),
        Some(&refund_reader),
        None,
        None,
    )
    .await;
    assert_eq!(history.1.as_array().unwrap().len(), 2);
    let rv = call(&app, "GET", &path, Some(&reader), None, None).await;
    assert!(rv.1["positions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["refunded_minor"] == "1000" && p["credit_required_minor"] == "0"));
    let cap = call(
        &app,
        "GET",
        &format!("/v1/payment-intents/{intent}/return-capacity"),
        Some(&refund_reader),
        None,
        None,
    )
    .await;
    assert_eq!(cap.0, StatusCode::OK, "{}", cap.1);
    assert!(cap.1["components"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["returned_minor"] == "1000" && p["available_minor"] == "39000"));
    // Dispute debited, lost, then recovered: debit and exact inverse, no manufactured refund.
    let dispute_body = json!({"intent_id":intent,"money":{"currency":"USD","amount_minor":"2000"},"shares":[{"component_id":flight,"amount_minor":"2000"}],"loss_account_id":null,"reason_ref":"fixture-dispute","opening_evidence":evidence("fixture-dispute-1","dispute-open","2000")});
    let dispute = call(
        &app,
        "POST",
        "/v1/disputes",
        Some(&refund_recorder),
        Some("open-dispute"),
        Some(dispute_body.clone()),
    )
    .await;
    assert_eq!(dispute.0, StatusCode::CREATED, "{}", dispute.1);
    assert_ne!(
        call(
            &app,
            "POST",
            "/v1/disputes",
            Some(&refund_recorder),
            Some("duplicate-dispute"),
            Some(dispute_body)
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let dispute_path = format!("/v1/returns/{}/commands", dispute.1["id"].as_str().unwrap());
    assert_eq!(
        call(
            &app,
            "POST",
            &issue,
            Some(&travel),
            Some("disputed-booking"),
            Some(json!({"installment_id":final_id}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let debit=call(&app,"POST",&dispute_path,Some(&refund_recorder),Some("debit-dispute"),Some(json!({"kind":"dispute_debit","evidence":evidence("fixture-dispute-1","dispute-debit","2000")}))).await;
    assert_eq!(debit.0, StatusCode::CREATED, "{}", debit.1);
    assert!(debit.1["journal_id"].is_string());
    let lost=call(&app,"POST",&dispute_path,Some(&refund_recorder),Some("lost-dispute"),Some(json!({"kind":"dispute_lose","evidence":evidence("fixture-dispute-1","dispute-lost","2000")}))).await;
    assert_eq!(lost.0, StatusCode::CREATED, "{}", lost.1);
    assert!(lost.1["journal_id"].is_null());
    let recovered=call(&app,"POST",&dispute_path,Some(&refund_recorder),Some("recover-dispute"),Some(json!({"kind":"dispute_recover","evidence":evidence("fixture-dispute-1","dispute-recovered","2000")}))).await;
    assert_eq!(recovered.0, StatusCode::CREATED, "{}", recovered.1);
    assert!(recovered.1["journal_id"].is_string());
    let again = call(
        &app,
        "POST",
        &issue,
        Some(&travel),
        Some("final-after-return"),
        Some(json!({"installment_id":final_id})),
    )
    .await;
    assert_eq!(again.0, StatusCode::CREATED, "{}", again.1);
    assert_eq!(again.1["money"]["amount_minor"], "90000");
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1 AND source_system='kepler.returns.v1'").bind(t).fetch_one(&admin).await.unwrap();
    assert_eq!(count, 3);
    let notices:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1 AND event_type IN('refund.changed.v1','dispute.changed.v1')").bind(t).fetch_one(&admin).await.unwrap();
    assert_eq!(notices, 9);
    assert!(sqlx::query(
        "UPDATE kepler_payments.refund_cases SET document=document WHERE tenant_id=$1"
    )
    .bind(t)
    .execute(&admin)
    .await
    .is_err());
    let unscoped: i64 = sqlx::query_scalar("SELECT count(*) FROM kepler_payments.refund_cases")
        .fetch_one(&runtime)
        .await
        .unwrap();
    assert_eq!(unscoped, 0);
    let records: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.travel_records WHERE tenant_id=$1",
    )
    .bind(t)
    .fetch_one(&admin)
    .await
    .unwrap();
    let outbox:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1 AND event_type='travel.changed.v1'").bind(t).fetch_one(&admin).await.unwrap();
    assert_eq!(records, outbox);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("{path}/events?limit=2"),
            Some(&reader),
            None,
            None
        )
        .await
        .1
        .as_array()
        .unwrap()
        .len(),
        2
    );
    // History remains append-only even when attempted with owner privileges.
    assert!(sqlx::query(
        "UPDATE kepler_payments.travel_records SET document=document WHERE tenant_id=$1"
    )
    .bind(t)
    .execute(&admin)
    .await
    .is_err());
    let unscoped: i64 = sqlx::query_scalar("SELECT count(*) FROM kepler_payments.travel_records")
        .fetch_one(&runtime)
        .await
        .unwrap();
    assert_eq!(unscoped, 0);
    // Existing generic intents cannot be retroactively turned into managed bookings.
    let past_booking = Uuid::new_v4();
    let r = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("existing"),
        Some(json!({"booking_id":past_booking,"money":{"amount_minor":"1","currency":"USD"}})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED);
    let mut retro = body.clone();
    retro["booking_id"] = json!(past_booking);
    retro["booking_ref"] = json!("existing-booking");
    assert_eq!(
        call(
            &app,
            "POST",
            contracts,
            Some(&travel),
            Some("retro"),
            Some(retro)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // A past deadline never creates a new charge attempt.
    let overdue_booking = Uuid::new_v4();
    let mut overdue = body.clone();
    overdue["booking_id"] = json!(overdue_booking);
    overdue["booking_ref"] = json!("overdue-booking");
    overdue["installments"][0]["due_at"] = json!(due - chrono::Duration::days(2));
    overdue["installments"][1]["due_at"] =
        json!(due - chrono::Duration::days(1) - chrono::Duration::minutes(1));
    let r = call(
        &app,
        "POST",
        contracts,
        Some(&travel),
        Some("overdue"),
        Some(overdue),
    )
    .await;
    assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
    let r = call(
        &app,
        "POST",
        &format!("/v1/travel/bookings/{overdue_booking}/attempts"),
        Some(&travel),
        Some("overdue-attempt"),
        Some(json!({"installment_id":deposit})),
    )
    .await;
    assert_eq!(r.0, StatusCode::CONFLICT, "{}", r.1);
    drain_all_outbox(&admin, &app, t).await;
}

#[tokio::test]
async fn merchant_onboarding_limits_partner_scope_and_financial_projection() {
    use kepler_payments_domain::{
        lifecycle::{OperationKind, Status},
        Currency, MinorUnits,
    };
    use kepler_payments_protocol::*;
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        lifecycle::Trace,
        providers,
    };
    struct Confirmed(Route);
    impl PaymentAdapter for Confirmed {
        fn route(&self) -> &Route {
            &self.0
        }
        fn execute<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                Ok(Observation {
                    identity: r.identity.clone(),
                    evidence_id: format!("evt-{}", r.identity.operation_id),
                    provider_operation_ref: format!("fixture-{}", r.identity.operation_id),
                    status: ProviderStatus::Confirmed,
                    observed_at: chrono::Utc::now(),
                    fee: None,
                })
            })
        }
        fn lookup<'a>(
            &'a self,
            r: &'a kepler_payments_protocol::Request,
        ) -> AdapterFuture<'a, Observation> {
            self.execute(r)
        }
        fn verify_webhook<'a>(
            &'a self,
            _: &'a [u8],
            _: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            Box::pin(async {
                Err(AdapterError {
                    code: ErrorCode::Authentication,
                })
            })
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let t = tenant(&admin).await;
    let foreign = tenant(&admin).await;
    let (_, foreign_reader) = credential(&admin, foreign, "merchant_reader").await;
    let (_, operator) = credential(&admin, t, "merchant_operator").await;
    let (_, reviewer) = credential(&admin, t, "merchant_reviewer").await;
    let (_, reader) = credential(&admin, t, "merchant_reader").await;
    let (_, writer) = credential(&admin, t, "intent_writer").await;
    let (_, payment_op) = credential(&admin, t, "payment_operator").await;
    let (_, executor) = credential(&admin, t, "payment_executor").await;
    let (_, ledger) = credential(&admin, t, "ledger_writer").await;
    let (_, settlement) = credential(&admin, t, "settlement_operator").await;
    let (_, refund_op) = credential(&admin, t, "refund_operator").await;
    let (_, refund_approver) = credential(&admin, t, "refund_approver").await;
    let (_, refund_recorder) = credential(&admin, t, "refund_recorder").await;
    let p = auth::authenticate(&runtime, &executor).await.unwrap();
    let profile = |name: &str, category: &str, external: &str, kyc: bool| json!({"legal_name":name,"external_ref":external,"country":"UZ","category":category,"kyc_required":kyc});
    let policy = json!({"limits":[{"currency":"USD","transaction_max_minor":"100000","daily_max_minor":"200000"}],"platform_margin_cap_bps":1000,"settlement_delay_days":0});
    let merchant = json!({"id":t,"profile":profile("Test Agency","travel_agency","agency-test",true),"policy":policy});
    let created = call(
        &app,
        "POST",
        "/v1/merchants",
        Some(&operator),
        Some("merchant-register"),
        Some(merchant.clone()),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants",
            Some(&operator),
            Some("merchant-register"),
            Some(merchant.clone())
        )
        .await
        .1,
        created.1
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants",
            Some(&reader),
            Some("no"),
            Some(merchant)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let draft = |amount: &str| json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":amount,"currency":"USD"}});
    let first = draft("100000");
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/payment-intents",
            Some(&writer),
            Some("pending"),
            Some(first.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let valid_until: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT clock_timestamp()+interval '60 days'")
            .fetch_one(&admin)
            .await
            .unwrap();
    let review = |kyc: Option<&str>| json!({"agreement_ref":"external-agreement-test","kyb_ref":"external-kyb-test","kyc_ref":kyc,"valid_until":valid_until});
    let activate = |revision, kyc| json!({"kind":"activate","expected_revision":revision,"review":review(kyc)});
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants/commands",
            Some(&reviewer),
            Some("missing-kyc"),
            Some(activate(1, None))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants/commands",
            Some(&operator),
            Some("self-approve"),
            Some(activate(1, Some("kyc")))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let active = call(
        &app,
        "POST",
        "/v1/merchants/commands",
        Some(&reviewer),
        Some("approve"),
        Some(activate(1, Some("kyc"))),
    )
    .await;
    assert_eq!(active.0, StatusCode::CREATED, "{}", active.1);
    assert_eq!(active.1["revision"], 2);
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants/commands",
            Some(&reviewer),
            Some("stale"),
            Some(activate(1, Some("kyc")))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut partners = Vec::new();
    for (label, category) in [("hotel-a", "hotel"), ("hotel-b", "hotel")] {
        let partner = Uuid::new_v4();
        let path = format!("/v1/partners/{partner}");
        let r = call(
            &app,
            "POST",
            "/v1/partners",
            Some(&operator),
            Some(label),
            Some(json!({"id":partner,"profile":profile(label,category,label,false),"policy":null})),
        )
        .await;
        assert_eq!(r.0, StatusCode::CREATED, "{}", r.1);
        let cid = Uuid::new_v4();
        let (token, digest) = auth::issue_secret(cid);
        let issue = || {
            sqlx::query("INSERT INTO kepler_payments.service_credentials(id,tenant_id,role,secret_digest,expires_at,partner_id) VALUES($1,$2,'partner_reader',$3,clock_timestamp()+interval '1 day',$4)").bind(cid).bind(t).bind(digest.as_slice()).bind(partner).execute(&admin)
        };
        assert!(issue().await.is_err());
        let approved = call(
            &app,
            "POST",
            &format!("{path}/commands"),
            Some(&reviewer),
            Some(&format!("{label}-approve")),
            Some(activate(1, None)),
        )
        .await;
        assert_eq!(approved.0, StatusCode::CREATED, "{}", approved.1);
        issue().await.unwrap();
        assert_eq!(
            call(&app, "GET", &path, Some(&foreign_reader), None, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "GET", &path, Some(&token), None, None).await.0,
            StatusCode::FORBIDDEN
        );
        let own = call(&app, "GET", "/v1/partners/self", Some(&token), None, None).await;
        assert_eq!(own.0, StatusCode::OK, "{}", own.1);
        assert_eq!(own.1["id"], partner.to_string());
        assert!(own.1.get("review").is_none() && own.1.get("audit").is_none());
        partners.push((partner, cid, token));
    }
    let (partner_a, _, token_a) = &partners[0];
    let (partner_b, cid_b, token_b) = &partners[1];
    assert_eq!(
        call(&app, "GET", "/v1/merchants", Some(token_a), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/ledger/accounts",
            Some(token_a),
            None,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/payment-intents",
            Some(&writer),
            Some("too-large"),
            Some(draft("100001"))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let created = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("main-draft"),
        Some(first.clone()),
    )
    .await;
    assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
    let intent: Uuid = created.1["id"].as_str().unwrap().parse().unwrap();
    let mut calls = tokio::task::JoinSet::new();
    for i in 0..4 {
        let app = app.clone();
        let token = writer.clone();
        let req = draft("75000");
        calls.spawn(async move {
            call(
                &app,
                "POST",
                "/v1/payment-intents",
                Some(&token),
                Some(&format!("race-{i}")),
                Some(req),
            )
            .await
        });
    }
    let mut success = 0;
    while let Some(r) = calls.join_next().await {
        let r = r.unwrap();
        assert!(
            matches!(r.0, StatusCode::CREATED | StatusCode::CONFLICT),
            "{} {}",
            r.0,
            r.1
        );
        if r.0 == StatusCode::CREATED {
            success += 1;
        }
    }
    assert_eq!(success, 1);
    let unplanned: Uuid = sqlx::query_scalar(
        "SELECT id FROM kepler_payments.payment_intents WHERE tenant_id=$1 AND id<>$2",
    )
    .bind(t)
    .bind(intent)
    .fetch_one(&admin)
    .await
    .unwrap();
    let unplanned_command = call(
        &app,
        "POST",
        &format!("/v1/payment-intents/{unplanned}/lifecycle/commands"),
        Some(&payment_op),
        Some("unplanned-authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(unplanned_command.0, StatusCode::CONFLICT);

    let collection = fx_asset(&app, &ledger, "merchant-collection", "USD").await;
    let mut components = Vec::new();
    let due: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT clock_timestamp()+interval '1 day'")
            .fetch_one(&admin)
            .await
            .unwrap();
    for (code, kind, partner, amt) in [
        ("hotel-payable", "supplier", Some(*partner_a), "90000"),
        ("merchant-margin", "platform_margin", None, "10000"),
    ] {
        let a = call(
            &app,
            "POST",
            "/v1/ledger/accounts",
            Some(&ledger),
            Some(code),
            Some(
                json!({"code":code,"class":"liability","currency":"USD","counterparty_id":partner}),
            ),
        )
        .await;
        assert_eq!(a.0, StatusCode::CREATED, "{}", a.1);
        components.push(json!({"id":Uuid::new_v4(),"reference_id":Uuid::new_v4(),"kind":kind,"partner_id":partner,"due_at":partner.map(|_|due),"payable_account_id":a.1["id"],"rule":{"kind":"fixed","amount_minor":amt}}));
    }
    let supplier_component = components[0]["id"].clone();
    let margin_component = components[1]["id"].clone();
    let plan_path = format!("/v1/payment-intents/{intent}/settlement-plan");
    let input = json!({"collection_account_id":collection,"components":components});
    let mut excessive = input.clone();
    excessive["components"][0]["rule"]["amount_minor"] = json!("80000");
    excessive["components"][1]["rule"]["amount_minor"] = json!("20000");
    assert_eq!(
        call(
            &app,
            "POST",
            &plan_path,
            Some(&settlement),
            Some("excessive"),
            Some(excessive)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let plan = call(
        &app,
        "POST",
        &plan_path,
        Some(&settlement),
        Some("plan"),
        Some(input),
    )
    .await;
    assert_eq!(plan.0, StatusCode::CREATED, "{}", plan.1);
    let plan_id = plan.1["id"].as_str().unwrap();
    // Policy revisions cannot retroactively permit a larger margin in a pinned plan.
    let mut relaxed = policy.clone();
    relaxed["platform_margin_cap_bps"] = json!(2000);
    relaxed["limits"][0]["daily_max_minor"] = json!("150000");
    assert_eq!(call(&app,"POST","/v1/merchants/commands",Some(&reviewer),Some("configure"),Some(json!({"kind":"configure","expected_revision":2,"policy":relaxed,"reason_ref":"contract-update"}))).await.0,StatusCode::CREATED);
    assert_eq!(call(&app,"POST",&format!("/v1/settlement/plans/{plan_id}/adjustments"),Some(&settlement),Some("excess-adjust"),Some(json!({"from_component_id":supplier_component,"to_component_id":margin_component,"amount_minor":"1000","evidence_ref":"margin-test"}))).await.0,StatusCode::CONFLICT);

    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: t,
        account_ref: "fixture-merchant".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [
                OperationKind::Authorize,
                OperationKind::Capture,
                OperationKind::Cancel,
            ]
            .into_iter()
            .map(|kind| Capability {
                action: kind.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(200000).unwrap(),
                partial: kind == OperationKind::Capture,
                lookup: true,
            })
            .collect(),
        },
    };
    providers::register(&admin, &route).await.unwrap();
    configure_routing(&admin, &route, 100).await;
    let adapter = Confirmed(route.clone());
    let cmd_path = format!("/v1/payment-intents/{intent}/lifecycle/commands");
    let trace = || Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    let auth_cmd = call(
        &app,
        "POST",
        &cmd_path,
        Some(&payment_op),
        Some("authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(auth_cmd.0, StatusCode::ACCEPTED, "{}", auth_cmd.1);
    let decision = plan_test(&app, intent, &payment_op, "routing", vec![]).await;
    let auth_result = adapter_engine::dispatch(
        &runtime,
        &adapter,
        Execution {
            principal: p,
            intent,
            operation: auth_cmd.1["last_operation"]["id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: trace(),
        },
        Some(
            routing::RoutedInstrument::new(
                route.id,
                decision.id,
                InstrumentRef::new("pm_fixture".into()).unwrap(),
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(auth_result.status, Status::Authorized);
    // Gross authorization claims are independently fenced, even after a newly lowered policy.
    let mut cap_tx = runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('kepler.tenant_id',$1,true)")
        .bind(t.to_string())
        .execute(&mut *cap_tx)
        .await
        .unwrap();
    let err = sqlx::query(
        "SELECT kepler_payments.merchant_check_limit($1,'USD',75000,true,clock_timestamp())",
    )
    .bind(t)
    .execute(&mut *cap_tx)
    .await
    .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    cap_tx.rollback().await.unwrap();

    let capture_cmd = call(
        &app,
        "POST",
        &cmd_path,
        Some(&payment_op),
        Some("capture"),
        Some(json!({"kind":"capture","money":{"currency":"USD","amount_minor":"100000"}})),
    )
    .await;
    assert_eq!(capture_cmd.0, StatusCode::ACCEPTED, "{}", capture_cmd.1);
    let operation: Uuid = capture_cmd.1["last_operation"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let state = adapter_engine::dispatch(
        &runtime,
        &adapter,
        Execution {
            principal: p,
            intent,
            operation,
            method: Method::Card,
            routing_decision_id: None,
            trace: trace(),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(state.status, Status::Captured);
    let capture_id:Uuid=sqlx::query_scalar("SELECT id FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 AND event_type='provider_evidence'").bind(t).bind(intent).bind(operation).fetch_one(&admin).await.unwrap();
    let fund = call(
        &app,
        "POST",
        &format!("/v1/settlement/plans/{plan_id}/funding"),
        Some(&settlement),
        Some("fund"),
        Some(json!({"capture_event_id":capture_id})),
    )
    .await;
    assert_eq!(fund.0, StatusCode::CREATED, "{}", fund.1);
    let report = call(
        &app,
        "GET",
        "/v1/partners/self/report",
        Some(token_a),
        None,
        None,
    )
    .await;
    assert_eq!(report.0, StatusCode::OK, "{}", report.1);
    assert_eq!(report.1["positions"][0]["accrued_minor"], "90000");
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/partners/self/report",
            Some(token_b),
            None,
            None
        )
        .await
        .1["positions"],
        json!([])
    );
    let feed = call(
        &app,
        "GET",
        "/v1/partners/self/events",
        Some(token_a),
        None,
        None,
    )
    .await;
    assert_eq!(feed.0, StatusCode::OK, "{}", feed.1);
    assert_eq!(feed.1["events"].as_array().unwrap().len(), 2, "{}", feed.1);
    assert_eq!(feed.1["events"][0]["sequence"], 1);
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/partners/self/events",
            Some(token_b),
            None,
            None
        )
        .await
        .1["events"],
        json!([])
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/partners/{partner_b}/report"),
            Some(token_a),
            None,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let ret=call(&app,"POST","/v1/refunds",Some(&refund_op),Some("return"),Some(json!({"intent_id":intent,"money":{"currency":"USD","amount_minor":"1000"},"shares":[{"component_id":supplier_component,"amount_minor":"1000"}],"loss_account_id":null,"reason_ref":"refund-test","opening_evidence":null}))).await;
    assert_eq!(ret.0, StatusCode::CREATED, "{}", ret.1);
    let case_path = format!("/v1/returns/{}/commands", ret.1["id"].as_str().unwrap());
    assert_eq!(
        call(
            &app,
            "POST",
            &case_path,
            Some(&refund_approver),
            Some("approve-return"),
            Some(json!({"kind":"approve"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &case_path,
            Some(&refund_op),
            Some("claim-return"),
            Some(json!({"kind":"claim"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&admin)
        .await
        .unwrap();
    let completed=call(&app,"POST",&case_path,Some(&refund_recorder),Some("confirm-return"),Some(json!({"kind":"succeed","evidence":{"route_id":route.id,"payment_ref":auth_result.authorization_provider_id,"external_ref":"fixture-merchant-refund","evidence_ref":"fixture-merchant-evidence","money":{"currency":"USD","amount_minor":"1000"},"observed_at":now}}))).await;
    assert_eq!(completed.0, StatusCode::CREATED, "{}", completed.1);
    let report = call(
        &app,
        "GET",
        "/v1/partners/self/report",
        Some(token_a),
        None,
        None,
    )
    .await;
    assert_eq!(report.1["positions"][0]["returned_liability_minor"], "1000");
    assert_eq!(report.1["positions"][0]["free_liability_minor"], "89000");
    let events = call(
        &app,
        "GET",
        "/v1/partners/self/events?after=2",
        Some(token_a),
        None,
        None,
    )
    .await;
    assert_eq!(events.0, StatusCode::OK, "{}", events.1);
    assert_eq!(events.1["events"].as_array().unwrap().len(), 4);
    assert!(events.1["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["kind"] == "return_changed"));
    assert_eq!(
        call(
            &app,
            "GET",
            "/v1/partners/self/events",
            Some(token_b),
            None,
            None
        )
        .await
        .1["events"],
        json!([])
    );
    let day = now.date_naive();
    let merchant_report = call(
        &app,
        "GET",
        &format!(
            "/v1/merchants/report?from={day}&until={}",
            day.succ_opt().unwrap()
        ),
        Some(&reader),
        None,
        None,
    )
    .await;
    assert_eq!(merchant_report.0, StatusCode::OK, "{}", merchant_report.1);
    let totals = &merchant_report.1["totals"][0];
    assert_eq!(totals["drafted_minor"], "175000");
    assert_eq!(totals["captured_minor"], "100000");
    assert_eq!(totals["refunded_minor"], "1000");
    let (_, analyst) = credential(&admin, t, "financial_analyst").await;
    let intelligence = call(
        &app,
        "GET",
        &format!(
            "/v1/financial-intelligence/summary?from={day}&until={}",
            day.succ_opt().unwrap()
        ),
        Some(&analyst),
        None,
        None,
    )
    .await;
    assert_eq!(intelligence.0, StatusCode::OK, "{}", intelligence.1);
    let projected = &intelligence.1["totals"][0];
    for field in [
        "drafted_minor",
        "captured_minor",
        "refunded_minor",
        "partner_paid_minor",
        "dispute_debited_minor",
        "dispute_recovered_minor",
    ] {
        assert_eq!(projected[field], totals[field]);
    }
    assert_eq!(projected["gross_platform_margin_allocated_minor"], "10000");
    assert_eq!(projected["gross_processor_fee_allocated_minor"], "0");
    let amount = |name: &str| projected[name].as_str().unwrap().parse::<u128>().unwrap();
    assert_eq!(
        amount("current_partner_liability_minor"),
        amount("current_partner_reserved_minor")
            + amount("current_partner_refund_held_minor")
            + amount("current_partner_unreserved_minor")
    );
    // Revoking and attempting to change a partner credential scope are separately fenced.
    assert!(sqlx::query(
        "UPDATE kepler_payments.service_credentials SET partner_id=$1 WHERE id=$2"
    )
    .bind(partner_a)
    .bind(cid_b)
    .execute(&admin)
    .await
    .is_err());
    sqlx::query(
        "UPDATE kepler_payments.service_credentials SET revoked_at=clock_timestamp() WHERE id=$1",
    )
    .bind(cid_b)
    .execute(&admin)
    .await
    .unwrap();
    assert_eq!(
        call(&app, "GET", "/v1/partners/self", Some(token_b), None, None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/merchants/commands",
            Some(&reviewer),
            Some("suspend"),
            Some(json!({"kind":"suspend","expected_revision":3,"reason_ref":"review-hold"}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/payment-intents",
            Some(&writer),
            Some("suspended"),
            Some(draft("1"))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/v1/payment-intents",
            Some(&writer),
            Some("main-draft"),
            Some(first)
        )
        .await
        .0,
        StatusCode::OK
    );
    // No partner scope can see the merchant or a sibling organization at the DB layer.
    let mut tx = runtime.begin().await.unwrap();
    sqlx::query(
        "SELECT set_config('kepler.tenant_id',$1,true),set_config('kepler.partner_id',$2,true)",
    )
    .bind(t.to_string())
    .bind(partner_a.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM kepler_payments.organization_current")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(count, 1);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn checkout_session_and_financial_intelligence_are_tenant_scoped() {
    use kepler_payments_domain::{Currency, MinorUnits};
    use kepler_payments_protocol::{
        Action, Capability, Environment, Manifest, Method, Route, VERSION,
    };
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    let app = http::router(runtime);
    let t = tenant(&admin).await;
    let other_t = tenant(&admin).await;
    let (_, writer) = credential(&admin, t, "intent_writer").await;
    let (_, operator) = credential(&admin, t, "checkout_operator").await;
    let (_, reader) = credential(&admin, t, "checkout_reader").await;
    let (_, analyst) = credential(&admin, t, "financial_analyst").await;
    let (_, payment) = credential(&admin, t, "payment_operator").await;
    let (_, foreign) = credential(&admin, other_t, "checkout_reader").await;
    let (_, foreign_analyst) = credential(&admin, other_t, "financial_analyst").await;
    let draft = call(
        &app,
        "POST",
        "/v1/payment-intents",
        Some(&writer),
        Some("checkout-draft"),
        Some(json!({"booking_id":Uuid::new_v4(),"money":{"currency":"USD","amount_minor":"1500"}})),
    )
    .await;
    assert_eq!(draft.0, StatusCode::CREATED, "{}", draft.1);
    let intent = draft.1["id"].as_str().unwrap();
    let req = json!({"intent_id":intent,"country":"UZ","require_partial_capture":false,"max_risk_bps":1000});
    let endpoint = "/v1/checkout-sessions";
    assert_eq!(
        call(
            &app,
            "POST",
            endpoint,
            Some(&reader),
            Some("denied"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (one, two) = tokio::join!(
        call(
            &app,
            "POST",
            endpoint,
            Some(&operator),
            Some("session"),
            Some(req.clone())
        ),
        call(
            &app,
            "POST",
            endpoint,
            Some(&operator),
            Some("session"),
            Some(req.clone())
        )
    );
    assert!(
        (one.0 == StatusCode::CREATED && two.0 == StatusCode::OK)
            || (one.0 == StatusCode::OK && two.0 == StatusCode::CREATED)
    );
    assert_eq!(one.1, two.1);
    let sid = one.1["id"].as_str().unwrap();
    assert_eq!(one.1["money"]["amount_minor"], "1500");
    assert_eq!(
        call(
            &app,
            "POST",
            endpoint,
            Some(&operator),
            Some("other-key"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut changed = req.clone();
    changed["country"] = json!("SA");
    assert_eq!(
        call(
            &app,
            "POST",
            endpoint,
            Some(&operator),
            Some("session"),
            Some(changed)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let session = format!("{endpoint}/{sid}");
    let methods = format!("{session}/payment-methods");
    assert_eq!(
        call(&app, "GET", &session, Some(&foreign), None, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "GET", &session, Some(&reader), None, None)
            .await
            .1["status"],
        "open"
    );
    let empty = call(&app, "GET", &methods, Some(&reader), None, None).await;
    assert_eq!(empty.0, StatusCode::OK, "{}", empty.1);
    assert_eq!(empty.1["methods"], json!([]));
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: t,
        account_ref: "checkout-fixture".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "checkout-fixture".into(),
            environment: Environment::Sandbox,
            capabilities: [Action::Authorize, Action::Capture, Action::Cancel]
                .into_iter()
                .map(|action| Capability {
                    action,
                    method: Method::Card,
                    currency: Currency::Usd,
                    minimum: MinorUnits::new(1).unwrap(),
                    maximum: MinorUnits::new(10000).unwrap(),
                    partial: false,
                    lookup: true,
                })
                .collect(),
        },
    };
    kepler_payments_service::providers::register(&admin, &route)
        .await
        .unwrap();
    configure_routing(&admin, &route, 100).await;
    let offered = call(&app, "GET", &methods, Some(&reader), None, None).await;
    assert_eq!(offered.0, StatusCode::OK, "{}", offered.1);
    assert_eq!(offered.1["methods"], json!(["card"]));
    kepler_payments_service::providers::disable(&admin, t, route.id)
        .await
        .unwrap();
    assert_eq!(
        call(&app, "GET", &methods, Some(&reader), None, None)
            .await
            .1["methods"],
        json!([])
    );
    let command = call(
        &app,
        "POST",
        &format!("/v1/payment-intents/{intent}/lifecycle/commands"),
        Some(&payment),
        Some("authorize"),
        Some(json!({"kind":"authorize"})),
    )
    .await;
    assert_eq!(command.0, StatusCode::ACCEPTED, "{}", command.1);
    assert_eq!(
        call(&app, "GET", &session, Some(&reader), None, None)
            .await
            .1["status"],
        "payment_started"
    );
    assert_eq!(
        call(&app, "GET", &methods, Some(&reader), None, None)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            endpoint,
            Some(&operator),
            Some("session"),
            Some(req)
        )
        .await
        .0,
        StatusCode::OK
    );
    let day = chrono::Utc::now().date_naive();
    let report = format!(
        "/v1/financial-intelligence/summary?from={}&until={}",
        day - chrono::Duration::days(1),
        day + chrono::Duration::days(1)
    );
    let result = call(&app, "GET", &report, Some(&analyst), None, None).await;
    assert_eq!(result.0, StatusCode::OK, "{}", result.1);
    assert_eq!(result.1["tenant_id"], json!(t));
    assert_eq!(result.1["totals"][0]["drafted_minor"], "1500");
    assert_eq!(result.1["totals"][0]["captured_minor"], "0");
    assert_eq!(
        call(&app, "GET", &report, Some(&foreign_analyst), None, None)
            .await
            .1["totals"],
        json!([])
    );
    assert_eq!(
        call(&app, "GET", &report, Some(&operator), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(sqlx::query(
        "UPDATE kepler_payments.checkout_sessions SET country='SA' WHERE tenant_id=$1"
    )
    .bind(t)
    .execute(&admin)
    .await
    .is_err());
    assert!(
        sqlx::query("DELETE FROM kepler_payments.checkout_sessions WHERE tenant_id=$1")
            .bind(t)
            .execute(&admin)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn risk_review_and_velocity_fence_dispatch() {
    use kepler_payments_domain::{Currency, MinorUnits, Role};
    use kepler_payments_protocol::risk::Policy;
    use kepler_payments_service::{
        auth::Principal,
        lifecycle::{self, Trace},
        risk,
    };
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime.clone());
    let t = tenant(&admin).await;
    let other = tenant(&admin).await;
    let (_, writer) = credential(&admin, t, "intent_writer").await;
    let (_, operator) = credential(&admin, t, "payment_operator").await;
    let (actor, _) = credential(&admin, t, "payment_executor").await;
    let (_, reviewer) = credential(&admin, t, "risk_reviewer").await;
    let (_, approver) = credential(&admin, t, "risk_approver").await;
    let (_, auditor) = credential(&admin, t, "financial_auditor").await;
    let (_, foreign) = credential(&admin, other, "financial_auditor").await;
    let p = Principal {
        tenant_id: t,
        actor_id: actor,
        role: Role::PaymentExecutor,
    };
    let trace = Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    };
    risk::publish_policy(
        &admin,
        t,
        &Policy {
            currency: Currency::Usd,
            max_authorize_minor: MinorUnits::new(100).unwrap(),
            hourly_authorize_minor: MinorUnits::new(100).unwrap(),
            hourly_authorize_count: 1,
        },
    )
    .await
    .unwrap();
    let mut intents = Vec::new();
    for i in 0..2 {
        let (status,draft,_)=call(&app,"POST","/v1/payment-intents",Some(&writer),Some(&format!("risk-intent-{i}")),Some(json!({"booking_id":Uuid::new_v4(),"money":{"currency":"USD","amount_minor":"100"}}))).await;
        assert_eq!(status, StatusCode::CREATED, "{draft}");
        let id = Uuid::parse_str(draft["id"].as_str().unwrap()).unwrap();
        let (status, command, _) = call(
            &app,
            "POST",
            &format!("/v1/payment-intents/{id}/lifecycle/commands"),
            Some(&operator),
            Some("auth"),
            Some(json!({"kind":"authorize"})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{command}");
        intents.push((
            id,
            Uuid::parse_str(command["last_operation"]["id"].as_str().unwrap()).unwrap(),
        ));
    }
    let (id, op) = intents[0];
    let path = format!("/v1/payment-intents/{id}/risk/reviews");
    let hold = json!({"action":"hold","reason":"compliance_review","expected_revision":0});
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&reviewer),
            Some("hold"),
            Some(hold.clone())
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&reviewer),
            Some("hold"),
            Some(hold)
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(matches!(
        lifecycle::claim(&runtime, p, id, op, "test-risk-route", trace).await,
        Err(db::StoreError::StateConflict)
    ));
    let release = json!({"action":"release","reason":"review_completed","expected_revision":1});
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&reviewer),
            Some("release"),
            Some(release.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &path,
            Some(&approver),
            Some("release"),
            Some(release)
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        call(&app, "GET", &path, Some(&foreign), None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "GET", &path, Some(&auditor), None, None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/audit/payment-intents/{id}"),
            Some(&auditor),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (id2, op2) = intents[1];
    let (a, b) = tokio::join!(
        lifecycle::claim(&runtime, p, id, op, "test-risk-route", trace),
        lifecycle::claim(&runtime, p, id2, op2, "test-risk-route", trace)
    );
    assert_eq!(a.is_ok() as usize + b.is_ok() as usize, 1);
    assert!(
        matches!(a, Ok(_) | Err(db::StoreError::StateConflict))
            && matches!(b, Ok(_) | Err(db::StoreError::StateConflict))
    );
    assert!(sqlx::query(
        "UPDATE kepler_payments.risk_reviews SET reason='risk_anomaly' WHERE tenant_id=$1"
    )
    .bind(t)
    .execute(&admin)
    .await
    .is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1"
        )
        .bind(t)
        .fetch_one(&admin)
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn capture_reconciliation_import_is_immutable_and_scoped() {
    use kepler_payments_domain::{lifecycle::OperationKind, Currency, MinorUnits};
    use kepler_payments_protocol::*;
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime);
    let t = tenant(&admin).await;
    let other = tenant(&admin).await;
    let (_, importer) = credential(&admin, t, "reconciliation_importer").await;
    let (_, auditor) = credential(&admin, t, "financial_auditor").await;
    let (_, foreign) = credential(&admin, other, "financial_auditor").await;
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id: t,
        account_ref: "risk-fixture".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "test-only".into(),
            environment: Environment::Sandbox,
            capabilities: [
                OperationKind::Authorize,
                OperationKind::Capture,
                OperationKind::Cancel,
            ]
            .into_iter()
            .map(|kind| Capability {
                action: kind.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(1000).unwrap(),
                partial: false,
                lookup: true,
            })
            .collect(),
        },
    };
    kepler_payments_service::providers::register(&admin, &route)
        .await
        .unwrap();
    let now = chrono::DateTime::from_timestamp_micros(
        (chrono::Utc::now() - chrono::Duration::seconds(10)).timestamp_micros(),
    )
    .unwrap();
    let req = json!({"route_id":route.id,"statement_ref":"statement-1","source_sha256":"a".repeat(64),"from_at":now-chrono::Duration::hours(1),"until_at":now,"captures":[{"operation_id":Uuid::new_v4(),"provider_operation_id":"external-1","money":{"currency":"USD","amount_minor":"100"}}]});
    let path = "/v1/reconciliation/captures";
    let mut invalid = req.clone();
    invalid["from_at"] = json!(now - chrono::Duration::hours(1) + chrono::Duration::nanoseconds(1));
    let (status, _, _) = call(
        &app,
        "POST",
        path,
        Some(&importer),
        Some("submicro"),
        Some(invalid),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&auditor),
            Some("import"),
            Some(req.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, report, _) = call(
        &app,
        "POST",
        path,
        Some(&importer),
        Some("import"),
        Some(req.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{report}");
    assert_eq!(report["rows"][0]["status"], "missing_internal");
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&importer),
            Some("import"),
            Some(req.clone())
        )
        .await
        .1,
        report
    );
    assert_eq!(
        call(
            &app,
            "POST",
            path,
            Some(&importer),
            Some("other-key"),
            Some(req)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let read = format!("{path}/{}", report["id"].as_str().unwrap());
    assert_eq!(
        call(&app, "GET", &read, Some(&auditor), None, None).await.1,
        report
    );
    assert_eq!(
        call(&app, "GET", &read, Some(&foreign), None, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(sqlx::query(
        "DELETE FROM kepler_payments.capture_reconciliation_reports WHERE tenant_id=$1"
    )
    .bind(t)
    .execute(&admin)
    .await
    .is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1"
        )
        .bind(t)
        .fetch_one(&admin)
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn authenticated_request_limit_is_atomic() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let t = tenant(&admin).await;
    let (id, token) = credential(&admin, t, "intent_reader").await;
    // Future minute avoids flaky boundary rollover in this disposable fixture only.
    sqlx::query("INSERT INTO kepler_payments.request_rate_buckets(tenant_id,actor_id,minute_at,used) VALUES($1,$2,date_trunc('minute',clock_timestamp())+interval '1 minute',599)").bind(t).bind(id).execute(&admin).await.unwrap();
    let app = http::router(runtime);
    let (a, b) = tokio::join!(
        call(&app, "GET", "/v1/context", Some(&token), None, None),
        call(&app, "GET", "/v1/context", Some(&token), None, None)
    );
    assert_eq!(
        (a.0 == StatusCode::OK) as usize + (b.0 == StatusCode::OK) as usize,
        1
    );
    assert_eq!(
        (a.0 == StatusCode::TOO_MANY_REQUESTS) as usize
            + (b.0 == StatusCode::TOO_MANY_REQUESTS) as usize,
        1
    );
}

// Bounded synthetic load: 128 draft requests with 32 distinct keys, no provider calls.
// The test asserts financial/idempotency invariants, not an arbitrary production TPS target.
#[tokio::test]
async fn production_readiness_bounded_concurrent_drafts() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    let app = http::router(runtime);
    let t = tenant(&admin).await;
    let other = tenant(&admin).await;
    let (_, writer) = credential(&admin, t, "intent_writer").await;
    let (_, outsider) = credential(&admin, other, "intent_reader").await;
    let requests: Vec<_> = (0..32)
        .map(|i| {
            (
                format!("readiness-{i}"),
                json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"1500","currency":"USD"}}),
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let ids = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let mut ids = std::collections::BTreeMap::new();
        let mut created = 0;
        // Four groups of four requests each per batch; all four share a key and payload.
        for batch in requests.chunks(4) {
            let mut jobs = Vec::new();
            for (key, payload) in batch {
                for _ in 0..4 {
                    let app = app.clone();
                    let writer = writer.clone();
                    let key = key.clone();
                    let payload = payload.clone();
                    jobs.push(tokio::spawn(async move {
                        let result = call(
                            &app,
                            "POST",
                            "/v1/payment-intents",
                            Some(&writer),
                            Some(&key),
                            Some(payload),
                        )
                        .await;
                        (key, result.0, result.1)
                    }));
                }
            }
            for job in jobs {
                let (key, status, body) = job.await.unwrap();
                assert!(matches!(status, StatusCode::CREATED | StatusCode::OK));
                if status == StatusCode::CREATED {
                    created += 1;
                }
                assert_eq!(body["status"], "draft");
                let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
                if let Some(prior) = ids.insert(key, id) {
                    assert_eq!(prior, id);
                }
            }
        }
        assert_eq!(created, 32);
        ids
    })
    .await
    .expect("bounded CI workload exceeded 120 seconds");
    assert_eq!(ids.len(), 32);
    assert_eq!(
        ids.values()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        32
    );
    let id = ids.values().next().unwrap();
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/v1/payment-intents/{id}"),
            Some(&outsider),
            None,
            None,
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM kepler_payments.payment_intents WHERE tenant_id=$1),
                (SELECT count(*) FROM kepler_payments.idempotency_records WHERE tenant_id=$1),
                (SELECT count(*) FROM kepler_payments.audit_events WHERE tenant_id=$1),
                (SELECT count(*) FROM kepler_payments.outbox_events WHERE tenant_id=$1),
                (SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1)",
    )
    .bind(t)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(counts, (32, 32, 32, 32, 0));
    eprintln!(
        "128 synthetic requests elapsed_ms={}",
        started.elapsed().as_millis()
    );
}
