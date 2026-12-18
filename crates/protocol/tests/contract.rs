use chrono::Utc;
use kepler_payments_domain::{
    lifecycle::{Command, Outcome, Snapshot},
    Currency, MinorUnits, Money,
};
use kepler_payments_protocol::*;
use proptest::prelude::*;
use uuid::Uuid;
fn minor(v: i64) -> MinorUnits {
    MinorUnits::new(v).unwrap()
}
fn money(v: i64) -> Money {
    Money {
        currency: Currency::Usd,
        amount_minor: minor(v),
    }
}
fn route() -> Route {
    Route {
        id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4(),
        account_ref: "test-only".into(),
        manifest: Manifest {
            protocol_version: VERSION,
            adapter: "contract-test".into(),
            environment: Environment::Sandbox,
            capabilities: vec![Capability {
                action: Action::Authorize,
                method: Method::Card,
                currency: Currency::Usd,
                minimum: minor(1),
                maximum: minor(100),
                partial: false,
                lookup: true,
            }],
        },
    }
}
#[test]
fn capabilities_are_exact_not_cross_product() {
    let mut r = route();
    assert!(r.validate().is_ok());
    assert!(r
        .manifest
        .require(Action::Authorize, Method::Card, money(100), false, true)
        .is_ok());
    assert!(r
        .manifest
        .require(Action::Authorize, Method::Humo, money(100), false, true)
        .is_err());
    assert!(r
        .manifest
        .require(Action::Capture, Method::Card, money(100), false, true)
        .is_err());
    assert!(r
        .manifest
        .require(Action::Authorize, Method::Card, money(101), false, true)
        .is_err());
    assert!(r
        .manifest
        .require(
            Action::Authorize,
            Method::Card,
            Money {
                currency: Currency::Uzs,
                ..money(100)
            },
            false,
            true
        )
        .is_err());
    r.manifest
        .capabilities
        .push(r.manifest.capabilities[0].clone());
    assert!(r.validate().is_err());
}
#[test]
fn normalization_never_confirms_pending_and_rejects_mismatch() {
    let r = route();
    let op = Uuid::new_v4();
    let s = Snapshot::new(Uuid::new_v4(), money(100))
        .command(&Command::Authorize {}, op)
        .unwrap()
        .claim(op, &r.id.to_string())
        .unwrap();
    let req = Request::from_snapshot(&r, &s, Method::Card, Uuid::new_v4(), None).unwrap();
    let mut obs = Observation {
        identity: req.identity.clone(),
        evidence_id: "event".into(),
        provider_operation_ref: "external".into(),
        status: ProviderStatus::Pending,
        observed_at: Utc::now(),
        fee: None,
    };
    assert_eq!(
        normalize(&req.identity, &obs).unwrap(),
        Normalized::Uncertain
    );
    obs.status = ProviderStatus::Confirmed;
    let Normalized::Evidence(e) = normalize(&req.identity, &obs).unwrap() else {
        panic!("missing evidence")
    };
    assert_eq!(e.outcome, Outcome::Confirmed);
    assert_eq!(e.money, money(100));
    obs.identity.money = money(99);
    assert!(normalize(&req.identity, &obs).is_err());
    obs.identity = req.identity.clone();
    obs.identity.route_id = Uuid::new_v4();
    assert!(normalize(&req.identity, &obs).is_err());
}
#[test]
fn exact_scale_rejects_loss_and_overflow() {
    assert_eq!(rescale(minor(123), 2, 3).unwrap(), minor(1230));
    assert!(rescale(minor(123), 2, 1).is_err());
    assert!(rescale(minor(i64::MAX), 0, 1).is_err());
}
proptest! {
    #[test]
    fn scale_roundtrip(v in 0i64..=i64::MAX/100){
        prop_assert_eq!(rescale(rescale(minor(v),0,2).unwrap(),2,0).unwrap(),minor(v));
    }
}

#[test]
fn mapping_is_operation_specific_and_unknown_defaults_safe() {
    let mut m = MappingTable {
        contract_revision: "test-revision".into(),
        statuses: vec![StatusRule {
            action: Action::Authorize,
            external_code: "fixture-A".into(),
            status: ProviderStatus::Confirmed,
        }],
        errors: vec![ErrorRule {
            external_code: "fixture-timeout".into(),
            code: ErrorCode::Timeout,
        }],
    };
    assert_eq!(
        m.status(Action::Authorize, "fixture-A").unwrap(),
        ProviderStatus::Confirmed
    );
    assert_eq!(
        m.status(Action::Capture, "fixture-A").unwrap(),
        ProviderStatus::Unknown
    );
    assert_eq!(
        m.status(Action::Authorize, "unknown").unwrap(),
        ProviderStatus::Unknown
    );
    assert_eq!(m.error("unknown").unwrap().code, ErrorCode::Unknown);
    assert_eq!(m.error("fixture-timeout").unwrap().code, ErrorCode::Timeout);
    m.statuses.push(m.statuses[0].clone());
    assert!(m.validate().is_err());
}
