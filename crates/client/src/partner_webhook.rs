//! Signed webhook transport contract for the authorized partner gateway.
//! No HTTP callback dispatch, secret storage or replay-state persistence is implied.
use kepler_payments_domain::{
    merchant::{PartnerFeed, PartnerNotice},
    valid_idempotency_key,
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const PREFIX: &str = "kepler.partner.webhook.v1";
const MAX_BODY: usize = 16 * 1024;
const MAX_SKEW_SECONDS: u64 = 300;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub version: String,
    pub partner_id: Uuid,
    pub event: PartnerNotice,
}
/// A separate 256-bit random key provisioned through a secret manager. Never reuse an API credential.
pub struct SigningKey {
    partner_id: Uuid,
    key_id: String,
    key: hmac::Key,
}
/// Send these exact raw bytes; do not reserialize JSON after signing.
#[derive(Clone)]
pub struct SignedDelivery {
    pub body: Vec<u8>,
    pub key_id: String,
    pub timestamp: i64,
    pub signature: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WebhookError {
    #[error("invalid webhook configuration or event")]
    Invalid,
    #[error("webhook authentication failed")]
    Authentication,
}
impl SigningKey {
    pub fn new(partner_id: Uuid, key_id: String, secret: &[u8; 32]) -> Result<Self, WebhookError> {
        if partner_id.is_nil() || !valid_idempotency_key(&key_id) || secret.iter().all(|b| *b == 0)
        {
            return Err(WebhookError::Invalid);
        }
        Ok(Self {
            partner_id,
            key_id,
            key: hmac::Key::new(hmac::HMAC_SHA256, secret),
        })
    }
    fn message(&self, timestamp: i64, body: &[u8]) -> Vec<u8> {
        let mut msg = format!("{PREFIX}\n{}\n{timestamp}\n", self.key_id).into_bytes();
        msg.extend_from_slice(body);
        msg
    }
    pub fn sign(
        &self,
        feed: &PartnerFeed,
        sequence: i64,
        timestamp: i64,
    ) -> Result<SignedDelivery, WebhookError> {
        let event = feed
            .events
            .iter()
            .find(|e| e.sequence == sequence)
            .ok_or(WebhookError::Invalid)?;
        if feed.partner_id != self.partner_id
            || event.id.is_nil()
            || sequence <= 0
            || timestamp <= 0
        {
            return Err(WebhookError::Invalid);
        }
        let envelope = Envelope {
            version: PREFIX.into(),
            partner_id: self.partner_id,
            event: event.clone(),
        };
        let body = serde_json::to_vec(&envelope).map_err(|_| WebhookError::Invalid)?;
        if body.len() > MAX_BODY {
            return Err(WebhookError::Invalid);
        }
        let mac = hmac::sign(&self.key, &self.message(timestamp, &body));
        Ok(SignedDelivery {
            body,
            key_id: self.key_id.clone(),
            timestamp,
            signature: format!("v1={}", hex::encode(mac.as_ref())),
        })
    }
    /// Verify exact raw bytes, bound partner, key identity and timestamp.
    /// The receiver must independently persist/deduplicate the event ID and sequence before ACK.
    pub fn verify(
        &self,
        expected_partner: Uuid,
        now: i64,
        delivery: &SignedDelivery,
    ) -> Result<Envelope, WebhookError> {
        let SignedDelivery {
            body: raw,
            key_id,
            timestamp,
            signature,
        } = delivery;
        let timestamp = *timestamp;
        if expected_partner != self.partner_id
            || key_id != &self.key_id
            || timestamp <= 0
            || now <= 0
            || now.abs_diff(timestamp) > MAX_SKEW_SECONDS
            || raw.len() > MAX_BODY
        {
            return Err(WebhookError::Authentication);
        }
        let signature = signature
            .strip_prefix("v1=")
            .ok_or(WebhookError::Authentication)?;
        let mut tag = [0u8; 32];
        hex::decode_to_slice(signature, &mut tag).map_err(|_| WebhookError::Authentication)?;
        hmac::verify(&self.key, &self.message(timestamp, raw), &tag)
            .map_err(|_| WebhookError::Authentication)?;
        let envelope: Envelope =
            serde_json::from_slice(raw).map_err(|_| WebhookError::Authentication)?;
        if envelope.version != PREFIX
            || envelope.partner_id != expected_partner
            || envelope.event.id.is_nil()
            || envelope.event.sequence <= 0
        {
            return Err(WebhookError::Authentication);
        }
        Ok(envelope)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use kepler_payments_domain::merchant::NoticeKind;

    #[test]
    fn exact_body_timestamp_partner_and_key_are_bound() {
        let partner = Uuid::new_v4();
        let key = SigningKey::new(partner, "key-1".into(), &[42; 32]).unwrap();
        let event: PartnerNotice = serde_json::from_value(serde_json::json!({
            "id":Uuid::new_v4(),"sequence":1,"kind":NoticeKind::SettlementChanged,"created_at":"2026-12-18T00:00:00Z"
        })).unwrap();
        let feed = PartnerFeed {
            partner_id: partner,
            events: vec![event.clone()],
        };
        let delivery = key.sign(&feed, 1, 1_800_000_000).unwrap();
        let wrong = PartnerFeed {
            partner_id: Uuid::new_v4(),
            events: feed.events.clone(),
        };
        assert!(key.sign(&wrong, 1, 1_800_000_000).is_err());
        assert_eq!(
            key.verify(partner, delivery.timestamp + 300, &delivery)
                .unwrap()
                .event,
            event
        );
        assert!(key
            .verify(Uuid::new_v4(), delivery.timestamp, &delivery)
            .is_err());
        assert!(key
            .verify(partner, delivery.timestamp + 301, &delivery)
            .is_err());
        let mut changed = delivery.clone();
        changed.timestamp += 1;
        assert!(key.verify(partner, delivery.timestamp, &changed).is_err());
        let mut tampered = delivery.clone();
        tampered.body.push(b' ');
        assert!(key.verify(partner, delivery.timestamp, &tampered).is_err());
        let rotated = SigningKey::new(partner, "key-2".into(), &[43; 32]).unwrap();
        assert!(rotated
            .verify(partner, delivery.timestamp, &delivery)
            .is_err());
    }
}
