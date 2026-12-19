//! Copy this standalone regression test to the Block 17 backend's tests/
//! directory. Input is ONLY the synthetic fixture output from the Payments
//! local integration test, not live data or provider credentials.
use kepler_backend::payments_bridge::{draft_receipt, summarize, Delivery, InboxEvent, Link};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::PathBuf};
use uuid::Uuid;

fn read(dir: &std::path::Path, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
}

fn record(c: &Connection, e: &InboxEvent) -> rusqlite::Result<usize> {
    c.execute(
        "INSERT INTO kp_event_inbox(tenant_id,event_id,correlation_id,event_type,resource_id,booking_uuid,intent_id,canonical_payload,created_at,received_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'fixture-received')",
        params![e.tenant_id.to_string(),e.id.to_string(),e.correlation_id.to_string(),e.event_type.code(),e.resource_id.to_string(),
            e.booking_uuid.map(|v|v.to_string()),e.intent_id.map(|v|v.to_string()),e.canonical_payload,e.created_at],
    )
}

#[test]
fn block18_real_postgres_wire_is_accepted_by_backend_and_d1_sql() {
    let dir = PathBuf::from(
        std::env::var_os("KEPLER_LOCAL_B18_WIRE_DIR").expect("synthetic wire export required"),
    );
    let view = read(&dir, "travel-view.json");
    let attempt = read(&dir, "draft-receipt.json");
    let mut raw: Vec<Value> = serde_json::from_value(read(&dir, "deliveries.json")).unwrap();
    assert!(!raw.is_empty());
    let tenant: Uuid = serde_json::from_value(raw[0]["tenant_id"].clone()).unwrap();
    let request = &view["contract"]["request"];
    let link: Link = serde_json::from_value(json!({
        "tenant_id":tenant,"booking_uuid":view["contract"]["id"],"booking_id":request["booking_ref"],
        "package_id":request["package_id"],"quote_ref":request["price_ref"],
        "amount_minor":request["money"]["amount_minor"],"traveler_count":request["traveler_count"]
    })).unwrap();
    assert!(link.valid(tenant,&link.booking_id,"2000",&link.package_id,2,
        &json!({"quoteId":link.quote_ref,"currency":"USD","bookingAllowed":true,"totals":{"publicTotalUsd":20}}).to_string()));
    let installment = serde_json::from_value(attempt["installment_id"].clone()).unwrap();
    let receipt = draft_receipt(attempt, &link, installment).unwrap();
    assert_eq!(receipt.amount_minor.get(), 2000);
    let summary = summarize(&view, &link).unwrap();
    assert_eq!(summary.captured_allocated_minor.get(), 2000);
    assert_eq!(summary.confirmed_unallocated_minor.get(), 0);
    assert_eq!(summary.outstanding_minor.get(), 0);
    assert!(summary.booking_status_unchanged);

    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    c.execute_batch(include_str!("fixtures/bookings-schema.sql"))
        .unwrap();
    c.execute("INSERT INTO bookings(id,access_token_hash,status,created_at,updated_at,lang,plan_id,total_cents,per_pilgrim_cents,traveler_count,rooms,origin_code,outbound_destination,return_origin,start_date,end_date,payload_json)
        VALUES(?1,'fixture','PAYMENT_PENDING','t','t','en',?2,2000,1000,2,1,'TAS','JED','JED','d','d','{}')",params![link.booking_id,link.package_id]).unwrap();
    c.execute_batch(include_str!(
        "../migrations/0001_kepler_payments_bridge.sql"
    ))
    .unwrap();
    c.execute("INSERT INTO kp_booking_links VALUES(?1,?2,?3,?4,?5,'2000','USD',2,'approved-fixture','now')",
        params![tenant.to_string(),link.booking_uuid.to_string(),link.booking_id,link.package_id,link.quote_ref]).unwrap();
    // Deliver each actual leased envelope out of order. The inbox stores stable
    // identity, not lease/attempt fields. Repeat with a different lease to prove
    // identical redelivery cannot create additional records.
    raw.reverse();
    let mut ids = BTreeSet::new();
    for v in raw {
        let event = serde_json::from_value::<Delivery>(v.clone())
            .unwrap()
            .event(tenant)
            .unwrap();
        assert!(ids.insert(event.id));
        let tx = c.transaction().unwrap();
        assert_eq!(record(&tx, &event).unwrap(), 1);
        tx.commit().unwrap();
        let mut retry = v;
        let original: Uuid = serde_json::from_value(retry["lease_id"].clone()).unwrap();
        retry["lease_id"] = json!(Uuid::from_u128(original.as_u128() ^ 1));
        retry["attempts"] = json!(2);
        let replay = serde_json::from_value::<Delivery>(retry)
            .unwrap()
            .event(tenant)
            .unwrap();
        assert_eq!(event, replay);
        assert_eq!(record(&c, &replay).unwrap(), 0);
    }
    let inbox_count: i64 = c
        .query_row("SELECT count(*) FROM kp_event_inbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(inbox_count, ids.len() as i64);
    let unmapped: i64 = c
        .query_row(
            "SELECT count(*) FROM kp_booking_event_history WHERE booking_uuid IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unmapped, 0);
    let bound: String = c
        .query_row(
            "SELECT booking_uuid FROM kp_intent_booking WHERE tenant_id=?1 AND intent_id=?2",
            params![tenant.to_string(), receipt.intent_id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bound, link.booking_uuid.to_string());
    let status: String = c
        .query_row(
            "SELECT status FROM bookings WHERE id=?1",
            [link.booking_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "PAYMENT_PENDING"); // cannot mark paid from an inbox event
    assert!(c.execute("DELETE FROM kp_event_inbox", []).is_err());
}
