use super::*;
use kepler_payments_domain::{lifecycle::OperationKind, Money};
use kepler_payments_protocol::{Identity, InstrumentRef};

fn fixture(kind: OperationKind) -> (Route, Request, PaymentIntent) {
    let route = route(Uuid::new_v4(), Uuid::new_v4(), "acct_fixture".into()).unwrap();
    let operation = Uuid::new_v4();
    let req = Request {
        identity: Identity {
            tenant_id: route.tenant_id,
            route_id: route.id,
            intent_id: Uuid::new_v4(),
            operation_id: operation,
            correlation_id: Uuid::new_v4(),
            kind,
            method: Method::Card,
            money: Money {
                amount_minor: MinorUnits::new(2000).unwrap(),
                currency: Currency::Usd,
            },
        },
        authorization_ref: (kind != OperationKind::Authorize).then(|| "pi_fixture".into()),
        provider_operation_ref: None,
        instrument: (kind == OperationKind::Authorize)
            .then(|| InstrumentRef::new("pm_card_visa".into()).unwrap()),
    };
    let pi = PaymentIntent {
        id: "pi_fixture".into(),
        object: "payment_intent".into(),
        amount: 2000,
        amount_capturable: 2000,
        amount_received: 0,
        currency: "usd".into(),
        livemode: false,
        capture_method: "manual".into(),
        confirmation_method: "manual".into(),
        payment_method_types: vec!["card".into()],
        status: "requires_capture".into(),
        metadata: BTreeMap::from([
            ("kepler_tenant".into(), req.identity.tenant_id.to_string()),
            ("kepler_route".into(), req.identity.route_id.to_string()),
            ("kepler_intent".into(), req.identity.intent_id.to_string()),
            (
                "kepler_authorization".into(),
                if kind == OperationKind::Authorize {
                    operation
                } else {
                    Uuid::new_v4()
                }
                .to_string(),
            ),
        ]),
        latest_charge: Some("ch_fixture".into()),
        last_payment_error: None,
    };
    (route, req, pi)
}
#[test]
fn sandbox_key_and_identifier_boundaries() {
    assert!(test_key("sk_test_example"));
    assert!(test_key("rk_test_example"));
    for bad in [
        "sk_live_example",
        "rk_live_example",
        "pk_test_example",
        "sk_test_",
        "sk_test_x\n",
        "sk_test_x/y",
    ] {
        assert!(!test_key(bad));
    }
    for bad in [
        "4242424242424242",
        "pm_",
        "pm_x/y",
        "pm_x?query=z",
        "pm_x\n",
    ] {
        assert!(!valid_payment_method(bad));
    }
    assert!(valid_payment_method("pm_card_visa"));
}
#[test]
fn capabilities_are_conservative_and_manifest_must_match() {
    let (mut route, req, _) = fixture(OperationKind::Authorize);
    assert!(check_request(&route, &req, true).is_ok());
    assert_eq!(route.manifest.capabilities.len(), 3);
    assert!(route
        .manifest
        .require(
            Action::Capture,
            Method::Card,
            req.identity.money,
            true,
            true
        )
        .is_err());
    assert!(route
        .manifest
        .require(
            Action::Refund,
            Method::Card,
            req.identity.money,
            false,
            true
        )
        .is_err());
    route.manifest.environment = Environment::Live;
    assert!(validate_route(&route).is_err());
}
#[test]
fn authorization_requires_exact_amount_and_binding() {
    let (_, req, mut pi) = fixture(OperationKind::Authorize);
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Confirmed
    );
    pi.amount_capturable -= 1;
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Unknown
    );
    pi.amount_capturable += 1;
    pi.livemode = true;
    assert!(observation(&req, &pi).is_err());
    pi.livemode = false;
    pi.metadata
        .insert("kepler_tenant".into(), Uuid::new_v4().to_string());
    assert!(observation(&req, &pi).is_err());
}
#[test]
fn tampered_amount_currency_route_and_external_id_rejected() {
    let (_, mut req, mut pi) = fixture(OperationKind::Authorize);
    pi.currency = "eur".into();
    assert!(observation(&req, &pi).is_err());
    pi.currency = "usd".into();
    pi.amount += 1;
    assert!(observation(&req, &pi).is_err());
    pi.amount -= 1;
    req.provider_operation_ref = Some("pi_wrong".into());
    assert!(observation(&req, &pi).is_err());
    req.provider_operation_ref = None;
    pi.metadata
        .insert("kepler_route".into(), Uuid::new_v4().to_string());
    assert!(observation(&req, &pi).is_err());
}
#[test]
fn no_false_capture_from_authorization_or_other_operation() {
    let (_, req, mut pi) = fixture(OperationKind::Capture);
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Pending
    );
    pi.status = "succeeded".into();
    pi.amount_capturable = 0;
    pi.amount_received = 2000;
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Unknown
    );
    pi.metadata.insert(
        "kepler_capture".into(),
        req.identity.operation_id.to_string(),
    );
    let obs = observation(&req, &pi).unwrap();
    assert_eq!(obs.status, ProviderStatus::Confirmed);
    assert_eq!(obs.evidence_id, observation(&req, &pi).unwrap().evidence_id);
    pi.amount_received = 1999;
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Unknown
    );
}
#[test]
fn cancel_requires_zero_received_and_capturable() {
    let (_, req, mut pi) = fixture(OperationKind::Cancel);
    pi.status = "canceled".into();
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Unknown
    );
    pi.amount_capturable = 0;
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Confirmed
    );
    pi.amount_received = 1;
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::Unknown
    );
}
#[test]
fn uncertain_statuses_do_not_imply_no_effect() {
    let (_, req, mut pi) = fixture(OperationKind::Authorize);
    pi.amount_capturable = 0;
    for status in [
        "processing",
        "requires_payment_method",
        "requires_confirmation",
        "future_status",
    ] {
        pi.status = status.into();
        assert!(matches!(
            observation(&req, &pi).unwrap().status,
            ProviderStatus::Unknown | ProviderStatus::Pending
        ));
    }
    pi.status = "requires_action".into();
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::RequiresAction
    );
    pi.status = "canceled".into();
    assert_eq!(
        observation(&req, &pi).unwrap().status,
        ProviderStatus::DefinitivelyRejected
    );
    assert_eq!(http_error(402).code, ErrorCode::Declined);
}
#[test]
fn search_requires_one_positive_candidate() {
    for json in [
        r#"{"object":"search_result","has_more":false,"data":[]}"#,
        r#"{"object":"search_result","has_more":true,"data":[{"id":"pi_one"}]}"#,
        r#"{"object":"search_result","has_more":false,"data":[{"id":"pi_one"},{"id":"pi_two"}]}"#,
        r#"{"object":"search_result","has_more":false,"data":[{"id":"pi_bad/path"}]}"#,
    ] {
        assert!(decode::<SearchResponse>(json.as_bytes())
            .unwrap()
            .unique_id()
            .is_err());
    }
    assert_eq!(
        decode::<SearchResponse>(
            br#"{"object":"search_result","has_more":false,"data":[{"id":"pi_one"}]}"#
        )
        .unwrap()
        .unique_id()
        .unwrap(),
        "pi_one"
    );
}
#[test]
fn wire_form_uses_integer_amount_and_same_operation_key() {
    let (_, req, _) = fixture(OperationKind::Authorize);
    let form: BTreeMap<_, _> = authorization_form(&req).unwrap().into_iter().collect();
    assert_eq!(form["amount"], "2000");
    assert_eq!(form["capture_method"], "manual");
    assert_eq!(form["confirmation_method"], "manual");
    assert_eq!(
        form["metadata[kepler_authorization]"],
        req.idempotency_key()
    );
    assert_eq!(
        search_query(&req),
        format!(
            "metadata[\"kepler_authorization\"]:\"{}\"",
            req.identity.operation_id
        )
    );
}
#[test]
fn response_requires_integer_and_required_fields() {
    assert!(decode::<PaymentIntent>(br#"{"id":"pi_fixture","amount":20.5}"#).is_err());
    assert!(decode::<PaymentIntent>(br#"{"id":"pi_fixture","amount":"2000"}"#).is_err());
}
