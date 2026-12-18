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
    configure_routing(&admin, &route, 100).await;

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
        let decision = plan_test(&app, intent, &operator, "plan", vec![]).await;
        let job = Execution {
            principal: p,
            intent,
            operation,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: Trace {
                correlation_id: Uuid::new_v4(),
                request_id: Uuid::new_v4(),
            },
        };
        let pm = Some(
            kepler_payments_protocol::routing::RoutedInstrument::new(
                route.id,
                decision.id,
                InstrumentRef::new("pm_card_visa".into()).unwrap(),
            )
            .unwrap(),
        );
        let authorized = if index == 0 {
            let unknown = adapter_engine::dispatch(&runtime, &LoseResponse(&adapter), job, pm)
                .await
                .unwrap();
            assert_eq!(unknown.status, Status::Unknown);
            assert!(adapter_engine::dispatch(
                &runtime,
                &adapter,
                job,
                Some(
                    kepler_payments_protocol::routing::RoutedInstrument::new(
                        route.id,
                        decision.id,
                        InstrumentRef::new("pm_card_visa".into()).unwrap()
                    )
                    .unwrap()
                )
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
            routing_decision_id: None,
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
}
