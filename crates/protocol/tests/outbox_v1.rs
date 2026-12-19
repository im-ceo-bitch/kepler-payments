use kepler_payments_protocol::outbox::{Delivery, Payload};
use serde_json::{json, Value};
use uuid::Uuid;

fn examples() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/outbox-v1.json")).unwrap()
}
fn valid(value: Value) -> bool {
    serde_json::from_value::<Delivery>(value).is_ok_and(|d| d.validate(d.tenant_id).is_ok())
}

#[test]
fn every_emitted_event_family_roundtrips() {
    let mut count = [0; 5];
    for value in examples() {
        let event: Delivery = serde_json::from_value(value.clone()).unwrap();
        event.validate(event.tenant_id).unwrap();
        assert!(event.validate(Uuid::new_v4()).is_err());
        assert_eq!(serde_json::to_value(&event).unwrap(), value);
        count[match event.payload {
            Payload::Draft(_) => 0,
            Payload::Lifecycle(_) => 1,
            Payload::Settlement(_) => 2,
            Payload::Travel(_) => 3,
            Payload::Return(_) => 4,
        }] += 1;
    }
    assert_eq!(count, [1, 1, 2, 2, 2]);
}

#[test]
fn mismatched_type_resource_and_unknown_fields_are_rejected() {
    for value in examples() {
        let mut wrong = value.clone();
        wrong["resource_id"] = json!(Uuid::new_v4());
        assert!(!valid(wrong));
        let mut wrong = value.clone();
        wrong["event_type"] = json!("unknown.changed.v1");
        assert!(!valid(wrong));
        let mut wrong = value;
        wrong["payload"]["unexpected"] = json!(true);
        assert!(!valid(wrong));
    }
}

#[test]
fn nullable_fields_are_required_and_kind_relationships_checked() {
    let values = examples();
    for (index, field) in [(2, "batch_id"), (3, "intent_id"), (4, "event_id")] {
        let mut wrong = values[index].clone();
        wrong["payload"].as_object_mut().unwrap().remove(field);
        assert!(!valid(wrong));
    }
    let mut wrong = values[2].clone();
    wrong["payload"]["batch_id"] = json!(Uuid::new_v4());
    assert!(!valid(wrong));
    let mut wrong = values[3].clone();
    wrong["payload"]["intent_id"] = Value::Null;
    assert!(!valid(wrong));
    let mut wrong = values[4].clone();
    wrong["event_type"] = json!("dispute.changed.v1");
    assert!(!valid(wrong));
    let mut wrong = values[5].clone();
    wrong["payload"]["revision"] = json!(0);
    assert!(!valid(wrong));
}
