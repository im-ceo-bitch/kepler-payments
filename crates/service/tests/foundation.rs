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
        .max_connections(20)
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
            capabilities: vec![Capability {
                action: OperationKind::Authorize.into(),
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(1).unwrap(),
                maximum: MinorUnits::new(1000).unwrap(),
                partial: false,
                lookup: true,
            }],
        },
    };
    providers::register(&admin, &route).await.unwrap();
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
        trace: Trace {
            correlation_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
        },
    };
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let adapter = adapter.clone();
        let runtime = runtime.clone();
        jobs.spawn(async move {
            adapter_engine::dispatch(
                &runtime,
                adapter.as_ref(),
                job,
                Some(InstrumentRef::new("fixture-token".into()).unwrap()),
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
        Some(InstrumentRef::new("fixture-token".into()).unwrap())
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
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_kepler-stripe-sandbox"))
        .env("KEPLER_ENV", "production")
        .args([
            "route-json",
            &Uuid::new_v4().to_string(),
            &Uuid::new_v4().to_string(),
            "acct_fixture",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

// Real Stripe sandbox, explicitly opt-in. Requires fresh dedicated account and *_test database.
// No synthetic upstream success. Credentials must come from the operator's secret store.
// The ignored test is not part of offline CI and cannot be counted as a passed bank integration.
#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
#[ignore = "requires explicit Stripe test credentials, account and network access"]
async fn stripe_provider_sandbox_end_to_end() {
    use kepler_payments_domain::lifecycle::Status;
    use kepler_payments_protocol::{
        AdapterError, AdapterFuture, ErrorCode, InstrumentRef, Method, Observation, PaymentAdapter,
        Request, Route, VerifiedEvent,
    };
    use kepler_payments_service::{
        adapter_engine::{self, Execution},
        config,
        lifecycle::Trace,
        providers,
    };
    use kepler_payments_stripe::StripeSandbox;
    use std::time::Duration;

    // Lose the real first response in the TEST binary only. The adapter actually calls Stripe.
    struct LoseResponse<'a>(&'a StripeSandbox);
    impl PaymentAdapter for LoseResponse<'_> {
        fn route(&self) -> &Route {
            self.0.route()
        }
        fn execute<'a>(&'a self, r: &'a Request) -> AdapterFuture<'a, Observation> {
            Box::pin(async move {
                self.0.execute(r).await?;
                Err(AdapterError {
                    code: ErrorCode::Timeout,
                })
            })
        }
        fn lookup<'a>(&'a self, r: &'a Request) -> AdapterFuture<'a, Observation> {
            self.0.lookup(r)
        }
        fn verify_webhook<'a>(
            &'a self,
            raw: &'a [u8],
            headers: &'a [(&'a str, &'a [u8])],
        ) -> AdapterFuture<'a, VerifiedEvent> {
            self.0.verify_webhook(raw, headers)
        }
    }
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    let app = http::router(runtime.clone());
    let a = tenant(&admin).await;
    let (_, writer) = credential(&admin, a, "intent_writer").await;
    let (_, operator) = credential(&admin, a, "payment_operator").await;
    let (_, executor) = credential(&admin, a, "payment_executor").await;
    let p = auth::authenticate(&runtime, &executor).await.unwrap();
    let account = std::env::var("KEPLER_STRIPE_ACCOUNT_ID")
        .expect("dedicated Stripe sandbox account id required");
    let route = kepler_payments_stripe::route(a, Uuid::new_v4(), account).unwrap();
    let secret = config::secret("KEPLER_STRIPE_SECRET").expect("test credential required");
    let adapter = StripeSandbox::connect(route.clone(), &secret)
        .await
        .unwrap();
    drop(secret);
    providers::register(&admin, &route).await.unwrap();

    for (index, kind) in ["capture", "cancel"].into_iter().enumerate() {
        let draft = call(&app,"POST","/v1/payment-intents",Some(&writer),Some(&format!("draft-{index}")),
            Some(json!({"booking_id":Uuid::new_v4(),"money":{"amount_minor":"2000","currency":"USD"}}))).await;
        assert_eq!(draft.0, StatusCode::CREATED);
        let intent = Uuid::parse_str(draft.1["id"].as_str().unwrap()).unwrap();
        let path = format!("/v1/payment-intents/{intent}/lifecycle/commands");
        let command = call(
            &app,
            "POST",
            &path,
            Some(&operator),
            Some("authorize"),
            Some(json!({"kind":"authorize"})),
        )
        .await;
        assert_eq!(command.0, StatusCode::ACCEPTED);
        let operation =
            Uuid::parse_str(command.1["last_operation"]["id"].as_str().unwrap()).unwrap();
        let job = Execution {
            principal: p,
            intent,
            operation,
            method: Method::Card,
            trace: Trace {
                correlation_id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
        };
        let pm = Some(InstrumentRef::new("pm_card_visa".into()).unwrap());
        let authorized = if index == 0 {
            let unknown = adapter_engine::dispatch(&runtime, &LoseResponse(&adapter), job, pm)
                .await
                .unwrap();
            assert_eq!(unknown.status, Status::Unknown);
            assert!(adapter_engine::dispatch(
                &runtime,
                &adapter,
                job,
                Some(InstrumentRef::new("pm_card_visa".into()).unwrap())
            )
            .await
            .is_err());
            // Stripe search is eventually consistent; poll read-only, not a charge retry.
            let mut current = unknown;
            for _ in 0..24 {
                current = adapter_engine::reconcile(&runtime, &adapter, job)
                    .await
                    .unwrap();
                if current.status == Status::Authorized {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            current
        } else {
            adapter_engine::dispatch(&runtime, &adapter, job, pm)
                .await
                .unwrap()
        };
        assert_eq!(authorized.status, Status::Authorized);
        let body = if kind == "capture" {
            json!({"kind":kind,"money":{"amount_minor":"2000","currency":"USD"}})
        } else {
            json!({"kind":kind})
        };
        let command = call(&app, "POST", &path, Some(&operator), Some(kind), Some(body)).await;
        assert_eq!(command.0, StatusCode::ACCEPTED);
        let operation =
            Uuid::parse_str(command.1["last_operation"]["id"].as_str().unwrap()).unwrap();
        let job = Execution {
            operation,
            trace: Trace {
                correlation_id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
            ..job
        };
        let finished = adapter_engine::dispatch(&runtime, &adapter, job, None)
            .await
            .unwrap();
        assert_eq!(
            finished.status,
            if kind == "capture" {
                Status::Captured
            } else {
                Status::Canceled
            }
        );
        assert_eq!(
            finished.captured_minor.get(),
            if kind == "capture" { 2000 } else { 0 }
        );
        assert_eq!(
            finished.released_minor.get(),
            if kind == "cancel" { 2000 } else { 0 }
        );
    }
}

// A synthetic authorization is constructed exclusively in the disposable database;
// capability validation must fail BEFORE creating an unexecutable queued operation.
#[cfg(feature = "stripe-sandbox")]
#[tokio::test]
async fn stripe_partial_capture_is_rejected_before_queueing() {
    use kepler_payments_domain::lifecycle::{Evidence, Outcome, Snapshot, Status};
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
    let (actor, executor) = credential(&admin, a, "payment_executor").await;
    let p = auth::authenticate(&runtime, &executor).await.unwrap();
    let route = kepler_payments_stripe::route(
        a,
        Uuid::new_v4(),
        format!("acct_{}", Uuid::new_v4().simple()),
    )
    .unwrap();
    providers::register(&admin, &route).await.unwrap();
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
    let claimed = lifecycle::claim(&runtime, p, intent, operation, &route.id.to_string(), trace)
        .await
        .unwrap();
    sqlx::query("INSERT INTO kepler_payments.provider_intent_bindings(tenant_id,intent_id,route_id,method,actor_id,correlation_id,request_id) VALUES($1,$2,$3,'card',$4,$5,$6)")
        .bind(a).bind(intent).bind(route.id).bind(actor).bind(trace.correlation_id).bind(trace.request_id).execute(&admin).await.unwrap();
    let evidence = Evidence {
        provider_route: route.id.to_string(),
        evidence_id: "fixture-authorized".into(),
        provider_operation_id: "pi_fixture".into(),
        operation_id: operation,
        money: claimed.money,
        outcome: Outcome::Confirmed,
    };
    let (authorized, _) = lifecycle::record_evidence(&runtime, p, intent, &evidence, trace)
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
