//! Stripe snapshot events only, with per-endpoint secret and raw-body HMAC.
use super::*;
use ring::hmac;

#[derive(Deserialize)]
struct Event {
    id: String,
    object: String,
    #[serde(rename = "type")]
    kind: String,
    livemode: bool,
    created: i64,
    account: Option<String>,
    context: Option<String>,
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    object: EventIntent,
}
#[derive(Deserialize)]
struct EventIntent {
    id: String,
    object: String,
    livemode: bool,
    metadata: BTreeMap<String, String>,
}
pub(crate) fn key(secret: &str) -> Result<hmac::Key> {
    if !id(secret, "whsec_") || secret.len() < 22 {
        return Err(error(ErrorCode::Authentication));
    }
    Ok(hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
}
pub(crate) fn verify(
    route: &Route,
    keys: &[hmac::Key],
    raw: &[u8],
    headers: &[(&str, &[u8])],
    now: i64,
) -> Result<VerifiedEvent> {
    let denied = || error(ErrorCode::Authentication);
    if raw.len() > MAX_BODY || keys.is_empty() {
        return Err(denied());
    }
    let mut all = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("stripe-signature"));
    let header = std::str::from_utf8(all.next().ok_or_else(denied)?.1).map_err(|_| denied())?;
    if all.next().is_some() || header.len() > 4096 {
        return Err(denied());
    }
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for part in header.split(',') {
        let (name, value) = part.trim().split_once('=').ok_or_else(denied)?;
        match name {
            "t" if timestamp.is_none() => timestamp = Some(value),
            "t" => return Err(denied()),
            "v1" => {
                let mut bytes = [0; 32];
                if signatures.len() >= 16 || hex::decode_to_slice(value, &mut bytes).is_err() {
                    return Err(denied());
                }
                signatures.push(bytes);
            }
            _ => {}
        }
    }
    let timestamp = timestamp.ok_or_else(denied)?;
    let seconds: i64 = timestamp.parse().map_err(|_| denied())?;
    if seconds <= 0 || seconds.to_string() != timestamp || now.abs_diff(seconds) > 300 {
        return Err(denied());
    }
    let mut signed = Vec::with_capacity(timestamp.len() + 1 + raw.len());
    signed.extend_from_slice(timestamp.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(raw);
    if !keys.iter().any(|k| {
        signatures
            .iter()
            .any(|s| hmac::verify(k, &signed, s).is_ok())
    }) {
        return Err(denied());
    }
    let event: Event = decode(raw)?;
    let pi = event.data.object;
    if event.object != "event"
        || !id(&event.id, "evt_")
        || event.livemode
        || pi.livemode
        || event.context.is_some()
        || event
            .account
            .as_ref()
            .is_some_and(|a| a != &route.account_ref)
        || pi.object != "payment_intent"
        || !id(&pi.id, "pi_")
        || !matches!(
            event.kind.as_str(),
            "payment_intent.amount_capturable_updated"
                | "payment_intent.succeeded"
                | "payment_intent.canceled"
                | "payment_intent.payment_failed"
                | "payment_intent.requires_action"
                | "payment_intent.processing"
                | "payment_intent.created"
        )
        || event.created <= 0
        || event.created > now.saturating_add(300)
    {
        return Err(invalid());
    }
    let uid = |k: &str| {
        pi.metadata
            .get(k)
            .and_then(|v| Uuid::parse_str(v).ok())
            .filter(|v| !v.is_nil())
            .ok_or_else(invalid)
    };
    if uid("kepler_tenant")? != route.tenant_id || uid("kepler_route")? != route.id {
        return Err(denied());
    }
    Ok(VerifiedEvent {
        route_id: route.id,
        intent_id: uid("kepler_intent")?,
        operation_id: uid("kepler_authorization")?,
        provider_event_ref: event.id,
        occurred_at: chrono::DateTime::from_timestamp(event.created, 0).ok_or_else(invalid)?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Route, hmac::Key, Vec<u8>) {
        let route =
            super::super::route(Uuid::new_v4(), Uuid::new_v4(), "acct_test".into()).unwrap();
        let key = key("whsec_fixture_only_0123456789").unwrap();
        let raw=serde_json::to_vec(&serde_json::json!({
            "id":"evt_fixture","object":"event","type":"payment_intent.succeeded","livemode":false,"created":1000,
            "data":{"object":{"id":"pi_fixture","object":"payment_intent","livemode":false,"metadata":{
                "kepler_tenant":route.tenant_id,"kepler_route":route.id,"kepler_intent":Uuid::new_v4(),"kepler_authorization":Uuid::new_v4()
            }}}
        })).unwrap();
        (route, key, raw)
    }
    fn sign(k: &hmac::Key, raw: &[u8], t: i64) -> String {
        let mut bytes = format!("{t}.").into_bytes();
        bytes.extend_from_slice(raw);
        format!(
            "t={t},v0=ignored,v1={}",
            hex::encode(hmac::sign(k, &bytes).as_ref())
        )
    }
    #[test]
    fn signature_raw_body_timestamp_and_rotation() {
        let (r, k, raw) = fixture();
        let header = sign(&k, &raw, 1000);
        let wrong = key("whsec_wrong_fixture_0123456789").unwrap();
        let keys = [wrong, k];
        assert!(verify(
            &r,
            &keys,
            &raw,
            &[("Stripe-Signature", header.as_bytes())],
            1001
        )
        .is_ok());
        assert!(verify(
            &r,
            &keys,
            &raw,
            &[("Stripe-Signature", header.as_bytes())],
            1301
        )
        .is_err());
        assert!(verify(
            &r,
            &keys,
            &raw,
            &[("Stripe-Signature", header.as_bytes())],
            699
        )
        .is_err());
        let mut tampered = raw.clone();
        tampered.push(b' ');
        assert!(verify(
            &r,
            &keys,
            &tampered,
            &[("Stripe-Signature", header.as_bytes())],
            1001
        )
        .is_err());
        assert!(verify(
            &r,
            &keys,
            &raw,
            &[
                ("Stripe-Signature", header.as_bytes()),
                ("stripe-signature", header.as_bytes())
            ],
            1001
        )
        .is_err());
        let bad = format!("{header},t=1000");
        assert!(verify(
            &r,
            &keys,
            &raw,
            &[("Stripe-Signature", bad.as_bytes())],
            1001
        )
        .is_err());
    }
    #[test]
    fn signed_live_or_wrong_route_events_rejected() {
        let (r, k, raw) = fixture();
        let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        v["livemode"] = true.into();
        let live = serde_json::to_vec(&v).unwrap();
        let header = sign(&k, &live, 1000);
        assert!(verify(
            &r,
            &[k],
            &live,
            &[("stripe-signature", header.as_bytes())],
            1000
        )
        .is_err());
        let (mut r, k, raw) = fixture();
        r.id = Uuid::new_v4();
        let header = sign(&k, &raw, 1000);
        assert!(verify(
            &r,
            &[k],
            &raw,
            &[("stripe-signature", header.as_bytes())],
            1000
        )
        .is_err());
    }
}
