//! Shared integration scenario for the explicitly isolated local fixture and
//! real Stripe sandbox. This module is only compiled into the integration test
//! binary. It is not reachable through any production executable or HTTP route.
use super::*;
use chrono::{DateTime, Utc};
use kepler_payments_domain::{
    lifecycle::{OperationKind, Snapshot, Status},
    settlement::{CaptureAllocation, CaptureEvidencePage},
    Currency, MinorUnits,
};
use kepler_payments_protocol::{
    routing::RoutedInstrument, AdapterError, AdapterFuture, Capability, Environment, ErrorCode,
    InstrumentRef, Manifest, Method, Observation, PaymentAdapter, ProviderStatus,
    Request as ProviderRequest, Route, VerifiedEvent, VERSION,
};
use kepler_payments_service::{
    adapter_engine::{self, Execution},
    lifecycle::{self, Trace},
    providers, reliability,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

fn trace() -> Trace {
    Trace {
        correlation_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
    }
}
fn uuid(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}
async fn db_time(pool: &PgPool) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Receives only real durable dispatch calls from the engine. The underlying
/// adapter performs its operation, then the test deliberately discards the
/// response. Every successful lookup observation is retained for test
/// reconciliation. A retry would increment the execute count and fail the test.
struct LostReply<'a> {
    inner: &'a dyn PaymentAdapter,
    execute_counts: Mutex<BTreeMap<Uuid, u32>>,
    lookup_confirmed: Mutex<BTreeMap<Uuid, Observation>>,
}
impl<'a> LostReply<'a> {
    fn new(inner: &'a dyn PaymentAdapter) -> Self {
        Self {
            inner,
            execute_counts: Mutex::new(BTreeMap::new()),
            lookup_confirmed: Mutex::new(BTreeMap::new()),
        }
    }
    fn once(&self, op: Uuid) {
        assert_eq!(self.execute_counts.lock().unwrap().get(&op), Some(&1));
    }
}
impl PaymentAdapter for LostReply<'_> {
    fn route(&self) -> &Route {
        self.inner.route()
    }
    fn execute<'a>(&'a self, req: &'a ProviderRequest) -> AdapterFuture<'a, Observation> {
        Box::pin(async move {
            *self
                .execute_counts
                .lock()
                .unwrap()
                .entry(req.identity.operation_id)
                .or_default() += 1;
            self.inner.execute(req).await?;
            // Discard the reply exactly as an interrupted connection would.
            Err(AdapterError {
                code: ErrorCode::Timeout,
            })
        })
    }
    fn lookup<'a>(&'a self, req: &'a ProviderRequest) -> AdapterFuture<'a, Observation> {
        Box::pin(async move {
            let result = self.inner.lookup(req).await?;
            if result.status == ProviderStatus::Confirmed {
                self.lookup_confirmed
                    .lock()
                    .unwrap()
                    .insert(req.identity.operation_id, result.clone());
            }
            Ok(result)
        })
    }
    fn verify_webhook<'a>(
        &'a self,
        raw: &'a [u8],
        headers: &'a [(&'a str, &'a [u8])],
    ) -> AdapterFuture<'a, VerifiedEvent> {
        self.inner.verify_webhook(raw, headers)
    }
}

/// Local-only provider fixture: lookup cannot invent missing operations.
/// No credentials, HTTP endpoint, or adapter implementation in shipping code.
struct LocalProvider {
    route: Route,
    operations: Mutex<BTreeMap<Uuid, Observation>>,
}
impl PaymentAdapter for LocalProvider {
    fn route(&self) -> &Route {
        &self.route
    }
    fn execute<'a>(&'a self, req: &'a ProviderRequest) -> AdapterFuture<'a, Observation> {
        Box::pin(async move {
            let mut ops = self.operations.lock().unwrap();
            assert!(
                !ops.contains_key(&req.identity.operation_id),
                "duplicate provider mutation"
            );
            let reference = if req.identity.kind == OperationKind::Authorize {
                assert!(req.instrument.is_some());
                format!("fixture-{}", req.identity.operation_id)
            } else {
                assert!(req.instrument.is_none());
                let reference = req.authorization_ref.clone().unwrap();
                assert!(ops
                    .values()
                    .any(|v| v.identity.intent_id == req.identity.intent_id
                        && v.identity.kind == OperationKind::Authorize
                        && v.provider_operation_ref == reference
                        && v.identity.money == req.identity.money));
                reference
            };
            let obs = Observation {
                identity: req.identity.clone(),
                evidence_id: format!("fixture-{}", req.identity.operation_id),
                provider_operation_ref: reference,
                status: ProviderStatus::Confirmed,
                observed_at: Utc::now(),
                fee: None,
            };
            ops.insert(req.identity.operation_id, obs.clone());
            Ok(obs)
        })
    }
    fn lookup<'a>(&'a self, req: &'a ProviderRequest) -> AdapterFuture<'a, Observation> {
        Box::pin(async move {
            let mut result = self
                .operations
                .lock()
                .unwrap()
                .get(&req.identity.operation_id)
                .cloned()
                .ok_or(AdapterError {
                    code: ErrorCode::Unknown,
                })?;
            // A new correlation ID is a transport trace, not a new financial operation.
            result.identity.correlation_id = req.identity.correlation_id;
            Ok(result)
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

async fn finish_by_lookup(
    admin: &PgPool,
    runtime: &PgPool,
    bridge: &LostReply<'_>,
    job: Execution,
    expected: Status,
    external: bool,
) -> Snapshot {
    // A fresh engine context recovers the durable database claim. In disposable
    // test DB only, make the job eligible without waiting for the 45s initial delay.
    // No production code can bypass the recovery delay.
    let attempts = if external { 24 } else { 1 };
    for _ in 0..attempts {
        sqlx::query("UPDATE kepler_payments.reconciliation_jobs SET available_at=clock_timestamp() WHERE tenant_id=$1 AND operation_id=$2 AND completed_at IS NULL")
            .bind(job.principal.tenant_id).bind(job.operation).execute(admin).await.unwrap();
        // Use the actual bounded DB lease worker, not a direct synthetic lifecycle edit.
        // Prior terminal jobs may be eligible too. Drain at most a few.
        for _ in 0..4 {
            if !reliability::recover_one(runtime, job.principal, bridge)
                .await
                .unwrap()
            {
                break;
            }
            let current = lifecycle::get(runtime, job.principal, job.intent)
                .await
                .unwrap();
            if current.status == expected {
                bridge.once(job.operation);
                assert!(bridge
                    .lookup_confirmed
                    .lock()
                    .unwrap()
                    .contains_key(&job.operation));
                return current;
            }
            // A recover_one call can have scheduled the same job for backoff.
        }
        if external {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
    panic!(
        "provider lookup never proved the expected terminal state; keep original operation blocked"
    )
}
fn instrument(route: Uuid, decision: Uuid) -> Option<RoutedInstrument> {
    Some(
        RoutedInstrument::new(
            route,
            decision,
            InstrumentRef::new("pm_card_visa".into()).unwrap(),
        )
        .unwrap(),
    )
}

async fn pipeline(admin: &PgPool, runtime: &PgPool, adapter: &dyn PaymentAdapter, external: bool) {
    let tenant_id = adapter.route().tenant_id;
    providers::register(admin, adapter.route()).await.unwrap();
    configure_routing(admin, adapter.route(), 100).await;
    let bridge = LostReply::new(adapter);
    let app = http::router(runtime.clone());
    let (_, travel) = credential(admin, tenant_id, "travel_operator").await;
    let (_, read) = credential(admin, tenant_id, "travel_reader").await;
    let (_, ledger) = credential(admin, tenant_id, "ledger_writer").await;
    let (_, settlement) = credential(admin, tenant_id, "settlement_operator").await;
    let (_, settlement_reader) = credential(admin, tenant_id, "settlement_reader").await;
    let (_, operator) = credential(admin, tenant_id, "payment_operator").await;
    let (_, executor) = credential(admin, tenant_id, "payment_executor").await;
    let (_, importer) = credential(admin, tenant_id, "reconciliation_importer").await;
    let outsider = tenant(admin).await;
    let (_, foreign) = credential(admin, outsider, "settlement_reader").await;
    let p = auth::authenticate(runtime, &executor).await.unwrap();
    let collection = fx_asset(&app, &ledger, "b18-collection", "USD").await;
    let partner = Uuid::new_v4();
    let due = db_time(admin).await + chrono::Duration::days(1);
    let mut components = vec![];
    for (id, code, kind, service, partner, amount, units) in [
        (
            Uuid::new_v4(),
            "b18-hotel",
            "supplier",
            "hotel",
            Some(partner),
            "1500",
            2,
        ),
        (
            Uuid::new_v4(),
            "b18-margin",
            "platform_margin",
            "platform_margin",
            None,
            "500",
            0,
        ),
    ] {
        let account = call(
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
        assert_eq!(account.0, StatusCode::CREATED, "{}", account.1);
        components.push(
            json!({"definition":{"id":id,"reference_id":Uuid::new_v4(),"kind":kind,
            "partner_id":partner,"payable_account_id":account.1["id"],"due_at":partner.map(|_|due),
            "rule":{"kind":"fixed","amount_minor":amount}},"service_kind":service,
            "external_ref":code,"service_units":units}),
        );
    }
    let from = db_time(admin).await;
    for terminal in ["capture", "cancel"] {
        let booking = Uuid::new_v4();
        let installment = Uuid::new_v4();
        let body = json!({"booking_id":booking,"booking_ref":if terminal=="capture" {"IUM-2026-CAPTURE"} else {"IUM-2026-CANCELX"},"journey_id":null,
            "package_id":"B18-package","agency_id":null,"group_id":null,"corporate_id":null,
            "invoice_ref":null,"price_ref":"B18-quote","kind":"family","traveler_count":2,
            "money":{"currency":"USD","amount_minor":"2000"},"collection_account_id":collection,
            "components":components,"installments":[{"id":installment,"kind":"full","due_at":due,
            "shares":[{"component_id":components[0]["definition"]["id"],"amount_minor":"1500"},
                {"component_id":components[1]["definition"]["id"],"amount_minor":"500"}]}]});
        let contract = call(
            &app,
            "POST",
            "/v1/travel/contracts",
            Some(&travel),
            Some(&format!("contract-{terminal}")),
            Some(body),
        )
        .await;
        assert_eq!(contract.0, StatusCode::CREATED, "{}", contract.1);
        let travel_path = format!("/v1/travel/bookings/{booking}");
        let issue_path = format!("{travel_path}/attempts");
        let issue_key = format!("backend17:{booking}:{}", Uuid::new_v4());
        let request = json!({"installment_id":installment});
        let (a, b) = tokio::join!(
            call(
                &app,
                "POST",
                &issue_path,
                Some(&travel),
                Some(&issue_key),
                Some(request.clone())
            ),
            call(
                &app,
                "POST",
                &issue_path,
                Some(&travel),
                Some(&issue_key),
                Some(request.clone())
            )
        );
        assert!(
            matches!(
                (a.0, b.0),
                (StatusCode::CREATED, StatusCode::OK) | (StatusCode::OK, StatusCode::CREATED)
            ),
            "{a:?} {b:?}"
        );
        assert_eq!(a.1, b.1);
        let attempt = a.1;
        let intent = uuid(&attempt["intent_id"]);
        assert_eq!(attempt["money"]["amount_minor"], "2000");
        let cmd_path = format!("/v1/payment-intents/{intent}/lifecycle/commands");
        // The immutable exact travel split is mandatory before any dispatch.
        assert_eq!(
            call(
                &app,
                "POST",
                &cmd_path,
                Some(&operator),
                Some("auth-before-plan"),
                Some(json!({"kind":"authorize"}))
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let plan = call(
            &app,
            "POST",
            &format!("/v1/payment-intents/{intent}/settlement-plan"),
            Some(&settlement),
            Some(&format!("plan-{terminal}")),
            Some(attempt["settlement_plan"].clone()),
        )
        .await;
        assert_eq!(plan.0, StatusCode::CREATED, "{}", plan.1);
        let plan_id = uuid(&plan.1["id"]);
        let funding_path = format!("/v1/settlement/plans/{plan_id}/funding");
        let evidence_path = format!("/v1/settlement/plans/{plan_id}/funding-evidence");
        let get_page =
            |body: Value| -> CaptureEvidencePage { serde_json::from_value(body).unwrap() };
        let initial = call(
            &app,
            "GET",
            &evidence_path,
            Some(&settlement_reader),
            None,
            None,
        )
        .await;
        assert_eq!(initial.0, StatusCode::OK);
        assert!(get_page(initial.1).entries.is_empty());
        assert_eq!(
            call(&app, "GET", &evidence_path, Some(&foreign), None, None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "GET", &evidence_path, Some(&operator), None, None)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        for qs in [
            "?after=-1",
            "?limit=0",
            "?limit=101",
            "?unknown=1",
            "?after=1&after=2",
        ] {
            assert_eq!(
                call(
                    &app,
                    "GET",
                    &format!("{evidence_path}{qs}"),
                    Some(&settlement_reader),
                    None,
                    None
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        let auth = call(
            &app,
            "POST",
            &cmd_path,
            Some(&operator),
            Some("authorize"),
            Some(json!({"kind":"authorize"})),
        )
        .await;
        assert_eq!(auth.0, StatusCode::ACCEPTED, "{}", auth.1);
        let op = uuid(&auth.1["last_operation"]["id"]);
        let decision = plan_test(&app, intent, &operator, "routing", vec![]).await;
        let job = Execution {
            principal: p,
            intent,
            operation: op,
            method: Method::Card,
            routing_decision_id: Some(decision.id),
            trace: trace(),
        };
        // Race two executors. Only the durable unique claim may call the provider.
        let (one, two) = tokio::join!(
            adapter_engine::dispatch(
                runtime,
                &bridge,
                job,
                instrument(adapter.route().id, decision.id)
            ),
            adapter_engine::dispatch(
                runtime,
                &bridge,
                job,
                instrument(adapter.route().id, decision.id)
            )
        );
        assert_eq!(one.is_ok() as u8 + two.is_ok() as u8, 1);
        assert_eq!(one.or(two).unwrap().status, Status::Unknown);
        bridge.once(op);
        assert!(adapter_engine::dispatch(
            runtime,
            &bridge,
            job,
            instrument(adapter.route().id, decision.id)
        )
        .await
        .is_err());
        assert_eq!(
            call(
                &app,
                "POST",
                &issue_path,
                Some(&travel),
                Some(&format!("other-{terminal}")),
                Some(request.clone())
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let authorized =
            finish_by_lookup(admin, runtime, &bridge, job, Status::Authorized, external).await;
        assert_eq!(authorized.authorized_minor.get(), 2000);
        assert!(get_page(
            call(
                &app,
                "GET",
                &evidence_path,
                Some(&settlement_reader),
                None,
                None
            )
            .await
            .1
        )
        .entries
        .is_empty());
        // Authorization is not capture evidence and cannot fund a ledger posting.
        let auth_event:Uuid=sqlx::query_scalar("SELECT id FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND intent_id=$2 AND operation_id=$3 AND event_type='provider_evidence'").bind(tenant_id).bind(intent).bind(op).fetch_one(admin).await.unwrap();
        assert_eq!(
            call(
                &app,
                "POST",
                &funding_path,
                Some(&settlement),
                Some("auth-not-funds"),
                Some(json!({"capture_event_id":auth_event}))
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let cmd = if terminal == "capture" {
            json!({"kind":"capture","money":{"currency":"USD","amount_minor":"2000"}})
        } else {
            json!({"kind":"cancel"})
        };
        let r = call(
            &app,
            "POST",
            &cmd_path,
            Some(&operator),
            Some(terminal),
            Some(cmd),
        )
        .await;
        assert_eq!(r.0, StatusCode::ACCEPTED, "{}", r.1);
        let operation = uuid(&r.1["last_operation"]["id"]);
        let job = Execution {
            operation,
            routing_decision_id: None,
            trace: trace(),
            ..job
        };
        let (one, two) = tokio::join!(
            adapter_engine::dispatch(runtime, &bridge, job, None),
            adapter_engine::dispatch(runtime, &bridge, job, None)
        );
        assert_eq!(one.is_ok() as u8 + two.is_ok() as u8, 1);
        assert_eq!(one.or(two).unwrap().status, Status::Unknown);
        assert!(get_page(
            call(
                &app,
                "GET",
                &evidence_path,
                Some(&settlement_reader),
                None,
                None
            )
            .await
            .1
        )
        .entries
        .is_empty());
        assert!(adapter_engine::dispatch(runtime, &bridge, job, None)
            .await
            .is_err());
        assert_eq!(
            call(
                &app,
                "POST",
                &issue_path,
                Some(&travel),
                Some(&format!("unknown-{terminal}")),
                Some(request.clone())
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let final_status = if terminal == "capture" {
            Status::Captured
        } else {
            Status::Canceled
        };
        let final_state =
            finish_by_lookup(admin, runtime, &bridge, job, final_status, external).await;
        assert_eq!(
            final_state.captured_minor.get(),
            if terminal == "capture" { 2000 } else { 0 }
        );
        assert_eq!(
            final_state.released_minor.get(),
            if terminal == "cancel" { 2000 } else { 0 }
        );
        let page = get_page(
            call(
                &app,
                "GET",
                &evidence_path,
                Some(&settlement_reader),
                None,
                None,
            )
            .await
            .1,
        );
        assert!(page.valid(plan_id, 0, 25));
        if terminal == "cancel" {
            assert!(page.entries.is_empty());
            continue;
        }
        assert_eq!(page.entries.len(), 1);
        let evidence = &page.entries[0];
        assert_eq!(evidence.operation_id, operation);
        assert_eq!(evidence.allocation, CaptureAllocation::Unallocated);
        assert_eq!(evidence.money.amount_minor.get(), 2000);
        // Capture alone is not allocation; the travel summary reflects both.
        let view = call(&app, "GET", &travel_path, Some(&read), None, None).await;
        assert_eq!(view.0, StatusCode::OK);
        assert_eq!(
            view.1["installments"][0]["confirmed_captured_minor"],
            "2000"
        );
        assert_eq!(view.1["installments"][0]["unallocated_minor"], "2000");
        assert_eq!(
            call(
                &app,
                "POST",
                &issue_path,
                Some(&travel),
                Some("captured-unallocated"),
                Some(request.clone())
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let funding_request = json!({"capture_event_id":evidence.capture_event_id});
        let fund_key = format!("capture:{}", evidence.capture_event_id);
        assert_eq!(
            call(
                &app,
                "POST",
                &funding_path,
                Some(&settlement_reader),
                Some(&fund_key),
                Some(funding_request.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (one, two) = tokio::join!(
            call(
                &app,
                "POST",
                &funding_path,
                Some(&settlement),
                Some(&fund_key),
                Some(funding_request.clone())
            ),
            call(
                &app,
                "POST",
                &funding_path,
                Some(&settlement),
                Some(&fund_key),
                Some(funding_request.clone())
            )
        );
        assert!(
            matches!(
                (one.0, two.0),
                (StatusCode::CREATED, StatusCode::OK) | (StatusCode::OK, StatusCode::CREATED)
            ),
            "{one:?} {two:?}"
        );
        assert_eq!(one.1, two.1);
        assert_eq!(
            call(
                &app,
                "POST",
                &funding_path,
                Some(&settlement),
                Some("different-funding-key"),
                Some(funding_request)
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let funded = get_page(
            call(
                &app,
                "GET",
                &evidence_path,
                Some(&settlement_reader),
                None,
                None,
            )
            .await
            .1,
        );
        assert_eq!(funded.entries[0].allocation, CaptureAllocation::Allocated);
        assert_eq!(funded.entries[0].funding_id, Some(uuid(&one.1["id"])));
        assert_eq!(
            funded.entries[0].journal_id,
            Some(uuid(&one.1["journal_id"]))
        );
        let journal = uuid(&one.1["journal_id"]);
        let totals:(i64,i64,i64)=sqlx::query_as("SELECT count(*),coalesce(sum(amount_minor) FILTER(WHERE side='debit'),0)::bigint,coalesce(sum(amount_minor) FILTER(WHERE side='credit'),0)::bigint FROM kepler_payments.ledger_lines WHERE tenant_id=$1 AND journal_id=$2").bind(tenant_id).bind(journal).fetch_one(admin).await.unwrap();
        assert_eq!(totals, (3, 2000, 2000));
        let final_view = call(&app, "GET", &travel_path, Some(&read), None, None).await;
        assert_eq!(final_view.0, StatusCode::OK);
        assert_eq!(final_view.1["installments"][0]["unallocated_minor"], "0");
        assert!(final_view.1["positions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["due_minor"] == "0"));
        // Compare the normalized authenticated lookup against local capture evidence.
        // This is a test observation report, NOT an independent bank settlement statement.
        let external_evidence = bridge
            .lookup_confirmed
            .lock()
            .unwrap()
            .get(&operation)
            .unwrap()
            .clone();
        let lines = json!([{"operation_id":operation,"provider_operation_id":external_evidence.provider_operation_ref,
            "money":external_evidence.identity.money}]);
        let hash = hex::encode(Sha256::digest(serde_json::to_vec(&lines).unwrap()));
        let report=call(&app,"POST","/v1/reconciliation/captures",Some(&importer),Some("b18-capture-observation"),
            Some(json!({"route_id":adapter.route().id,"statement_ref":"b18-lookup-not-bank-statement","source_sha256":hash,
                "from_at":from,"until_at":db_time(admin).await,"captures":lines}))).await;
        assert_eq!(report.0, StatusCode::CREATED, "{}", report.1);
        assert_eq!(report.1["rows"].as_array().unwrap().len(), 1);
        assert_eq!(report.1["rows"][0]["status"], "matched");
        if !external {
            // Optional synthetic-only wire export to exercise the independent
            // backend decoder with actual generated HTTP data. Never export bank evidence.
            if let Some(dir) = std::env::var_os("KEPLER_LOCAL_B18_WIRE_DIR") {
                let path = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(
                    path.join("draft-receipt.json"),
                    serde_json::to_vec_pretty(&attempt).unwrap(),
                )
                .unwrap();
                std::fs::write(
                    path.join("travel-view.json"),
                    serde_json::to_vec_pretty(&final_view.1).unwrap(),
                )
                .unwrap();
            }
        }
    }
    assert_eq!(bridge.execute_counts.lock().unwrap().len(), 4);
    let journals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kepler_payments.ledger_journals WHERE tenant_id=$1",
    )
    .bind(tenant_id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(journals, 1); // canceled hold and unknown results never post
    let claims:i64=sqlx::query_scalar("SELECT count(*) FROM kepler_payments.payment_lifecycle_events WHERE tenant_id=$1 AND event_type='dispatch_claimed'").bind(tenant_id).fetch_one(admin).await.unwrap();
    assert_eq!(claims, 4);
    // Real SQL-produced event envelopes, acknowledged only after validation.
    let deliveries = drain_all_outbox(admin, &app, tenant_id).await;
    if !external {
        if let Some(dir) = std::env::var_os("KEPLER_LOCAL_B18_WIRE_DIR") {
            std::fs::write(
                std::path::PathBuf::from(dir).join("deliveries.json"),
                serde_json::to_vec_pretty(&deliveries).unwrap(),
            )
            .unwrap();
        }
    }
}
pub async fn local() {
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    let tenant_id = tenant(&admin).await;
    let route = Route {
        id: Uuid::new_v4(),
        tenant_id,
        account_ref: "b18-local-fixture".into(),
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
                minimum: MinorUnits::new(50).unwrap(),
                maximum: MinorUnits::new(1_000_000).unwrap(),
                partial: false,
                lookup: true,
            })
            .collect(),
        },
    };
    let adapter = LocalProvider {
        route,
        operations: Mutex::new(BTreeMap::new()),
    };
    pipeline(&admin, &runtime, &adapter, false).await;
}
#[cfg(feature = "stripe-sandbox")]
pub async fn external() {
    // A dedicated, fresh DB is required even when the caller has Stripe keys.
    // The existing test helper independently checks KEPLER_ENV=test and *_test DB.
    let admin = pool("ADMIN_DATABASE_URL").await;
    let runtime = pool("DATABASE_URL").await;
    db::verify_runtime(&runtime).await.unwrap();
    let empty: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM kepler_payments.tenants)")
            .fetch_one(&admin)
            .await
            .unwrap();
    assert!(
        empty,
        "external sandbox requires a fresh, dedicated empty test database"
    );
    let account =
        std::env::var("KEPLER_STRIPE_ACCOUNT_ID").expect("dedicated sandbox account required");
    let secret = kepler_payments_service::config::secret("KEPLER_STRIPE_SECRET")
        .expect("sandbox test credential required");
    let tenant_id = Uuid::new_v4();
    let route = kepler_payments_stripe::route(tenant_id, Uuid::new_v4(), account).unwrap();
    let adapter = kepler_payments_stripe::StripeSandbox::connect(route, &secret)
        .await
        .unwrap();
    drop(secret);
    sqlx::query("INSERT INTO kepler_payments.tenants(id) VALUES($1)")
        .bind(tenant_id)
        .execute(&admin)
        .await
        .unwrap();
    pipeline(&admin, &runtime, &adapter, true).await;
}
