//! Server-only client for Kepler Payments Foundation over Cloudflare Access.
//! One instance per tenant and service credential. Never distribute to end users.
use kepler_payments_domain::{
    lifecycle::{Command, Snapshot},
    valid_idempotency_key, CreateIntent, Intent, Role,
};
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE},
    Method, StatusCode, Url,
};
use serde::Deserialize;
use std::time::Duration;
use uuid::Uuid;

const MAX_BODY: usize = 64 * 1024;
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid client configuration")]
    Configuration,
    #[error("invalid request")]
    InvalidRequest,
    #[error("transport failed; request outcome may be unknown")]
    Transport,
    #[error("request denied by gateway or origin (HTTP {0})")]
    Denied(u16),
    #[error("idempotency or payment state conflict; investigate before retrying")]
    Conflict,
    #[error("unexpected HTTP status {0}; do not infer payment outcome")]
    Http(u16),
    #[error("unexpected response contract; request outcome may be unknown")]
    Contract,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceContext {
    pub tenant_id: Uuid,
    pub role: String,
    pub api_version: String,
    pub capabilities: Vec<String>,
    pub money_movement_enabled: bool,
}
#[derive(Debug)]
pub struct DraftResult {
    pub intent: Intent,
    pub replayed: bool,
    pub request_id: Uuid,
}

#[derive(Debug)]
pub struct LifecycleResult {
    pub snapshot: Snapshot,
    pub replayed: bool,
    pub request_id: Uuid,
}

// Deliberately not Debug; contains sensitive authorization headers.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    headers: HeaderMap,
    tenant: Uuid,
}

fn endpoint(value: &str) -> Result<Url, Error> {
    let url = Url::parse(value).map_err(|_| Error::Configuration)?;
    // No HTTP, IP endpoints, embedded credentials, custom ports, or path/query overrides.
    let host = url.domain().ok_or(Error::Configuration)?;
    if url.scheme() != "https"
        || !host.contains('.')
        || host.ends_with('.')
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Configuration);
    }
    Ok(url)
}
fn secret_header(value: &str) -> Result<HeaderValue, Error> {
    if value.is_empty() || value.len() > 4096 || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Configuration);
    }
    let mut v = HeaderValue::from_str(value).map_err(|_| Error::Configuration)?;
    v.set_sensitive(true);
    Ok(v)
}
fn bearer(value: &str) -> Result<HeaderValue, Error> {
    let (id, secret) = value
        .strip_prefix("kp_")
        .and_then(|v| v.split_once('.'))
        .ok_or(Error::Configuration)?;
    if id.len() != 36
        || !matches!(Uuid::parse_str(id), Ok(id) if !id.is_nil())
        || secret.len() != 64
        || !secret.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Configuration);
    }
    let mut v =
        HeaderValue::from_str(&format!("Bearer {value}")).map_err(|_| Error::Configuration)?;
    v.set_sensitive(true);
    Ok(v)
}
fn credentials(
    access_id: &str,
    access_secret: &str,
    origin_token: &str,
) -> Result<HeaderMap, Error> {
    let mut headers = HeaderMap::new();
    headers.insert("cf-access-client-id", secret_header(access_id)?);
    headers.insert("cf-access-client-secret", secret_header(access_secret)?);
    headers.insert(AUTHORIZATION, bearer(origin_token)?);
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    Ok(headers)
}
fn http_client() -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Error::Configuration)
}
fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, Error> {
    let all = headers.get_all(name);
    let mut it = all.iter();
    let value = it
        .next()
        .ok_or(Error::Contract)?
        .to_str()
        .map_err(|_| Error::Contract)?;
    if it.next().is_some() {
        return Err(Error::Contract);
    }
    Ok(value)
}
fn uuid_header(headers: &HeaderMap, name: &str) -> Result<Uuid, Error> {
    let id = Uuid::parse_str(one_header(headers, name)?).map_err(|_| Error::Contract)?;
    if id.is_nil() {
        return Err(Error::Contract);
    }
    Ok(id)
}
fn status_error(status: StatusCode) -> Error {
    match status.as_u16() {
        401 | 403 => Error::Denied(status.as_u16()),
        409 => Error::Conflict,
        _ => Error::Http(status.as_u16()),
    }
}
async fn parse<T: serde::de::DeserializeOwned>(
    res: reqwest::Response,
    correlation: Uuid,
) -> Result<(T, Uuid), Error> {
    parse_limited(res, correlation, MAX_BODY).await
}
async fn parse_limited<T: serde::de::DeserializeOwned>(
    mut res: reqwest::Response,
    correlation: Uuid,
    max: usize,
) -> Result<(T, Uuid), Error> {
    if uuid_header(res.headers(), "x-correlation-id")? != correlation {
        return Err(Error::Contract);
    }
    let request = uuid_header(res.headers(), "x-request-id")?;
    let kind = one_header(res.headers(), CONTENT_TYPE.as_str())?;
    if !kind
        .split(';')
        .next()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(Error::Contract);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| Error::Transport)? {
        if chunk.len() > max - body.len() {
            return Err(Error::Contract);
        }
        body.extend_from_slice(&chunk);
    }
    let decoded = serde_json::from_slice(&body).map_err(|_| Error::Contract)?;
    Ok((decoded, request))
}
impl Client {
    /// Configured URL and all credentials must come from trusted deployment configuration.
    pub fn new(
        base: &str,
        tenant: Uuid,
        access_id: &str,
        access_secret: &str,
        origin_token: &str,
    ) -> Result<Self, Error> {
        if tenant.is_nil() {
            return Err(Error::Configuration);
        }
        Ok(Self {
            http: http_client()?,
            base: endpoint(base)?,
            headers: credentials(access_id, access_secret, origin_token)?,
            tenant,
        })
    }
    fn request(
        &self,
        method: Method,
        path: &str,
        correlation: Uuid,
    ) -> Result<reqwest::RequestBuilder, Error> {
        if correlation.is_nil() {
            return Err(Error::InvalidRequest);
        }
        // All paths are private, fixed literals or UUIDs formatted by this crate.
        let url = self.base.join(path).map_err(|_| Error::Configuration)?;
        Ok(self
            .http
            .request(method, url)
            .headers(self.headers.clone())
            .header("x-correlation-id", correlation.to_string()))
    }
    pub async fn context(&self, correlation: Uuid) -> Result<ServiceContext, Error> {
        let res = self
            .request(Method::GET, "v1/context", correlation)?
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let (ctx, _): (ServiceContext, _) = parse(res, correlation).await?;
        let role = Role::parse(&ctx.role).ok_or(Error::Contract)?;
        let expected = role.capabilities();
        if ctx.tenant_id != self.tenant
            || ctx.api_version != "v1"
            || ctx.money_movement_enabled
            || ctx.capabilities.len() != expected.len()
            || !expected
                .iter()
                .all(|v| ctx.capabilities.iter().any(|c| c.as_str() == *v))
        {
            return Err(Error::Contract);
        }
        Ok(ctx)
    }
    /// The caller MUST durably persist the key and validated quote before calling.
    /// No automatic retry or failover is performed. All uncertain results retain the key.
    pub async fn create_draft(
        &self,
        input: &CreateIntent,
        key: &str,
        correlation: Uuid,
    ) -> Result<DraftResult, Error> {
        if input.validate().is_err() || !valid_idempotency_key(key) {
            return Err(Error::InvalidRequest);
        }
        let ctx = self.context(correlation).await?;
        if ctx.role != "intent_writer" {
            return Err(Error::Denied(403));
        }
        let res = self
            .request(Method::POST, "v1/payment-intents", correlation)?
            .header("idempotency-key", key)
            .json(input)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        let replayed = match res.status() {
            StatusCode::OK => true,
            StatusCode::CREATED => false,
            status => return Err(status_error(status)),
        };
        if one_header(res.headers(), "idempotency-replayed")?
            != if replayed { "true" } else { "false" }
        {
            return Err(Error::Contract);
        }
        let (intent, request_id): (Intent, _) = parse(res, correlation).await?;
        if intent.id.is_nil()
            || intent.booking_id != input.booking_id
            || intent.money != input.money
        {
            return Err(Error::Contract);
        }
        Ok(DraftResult {
            intent,
            replayed,
            request_id,
        })
    }
    pub async fn get_draft(&self, id: Uuid, correlation: Uuid) -> Result<Intent, Error> {
        if id.is_nil() {
            return Err(Error::InvalidRequest);
        }
        self.context(correlation).await?;
        let res = self
            .request(
                Method::GET,
                &format!("v1/payment-intents/{id}"),
                correlation,
            )?
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let (intent, _): (Intent, _) = parse(res, correlation).await?;
        if intent.id != id || intent.booking_id.is_nil() || intent.money.amount_minor.get() == 0 {
            return Err(Error::Contract);
        }
        Ok(intent)
    }
    /// Reads the current lifecycle; legacy get_draft returns the immutable original descriptor.
    pub async fn get_lifecycle(&self, id: Uuid, correlation: Uuid) -> Result<Snapshot, Error> {
        if id.is_nil() {
            return Err(Error::InvalidRequest);
        }
        let ctx = self.context(correlation).await?;
        if !Role::parse(&ctx.role).is_some_and(Role::can_read_lifecycle) {
            return Err(Error::Denied(403));
        }
        let res = self
            .request(
                Method::GET,
                &format!("v1/payment-intents/{id}/lifecycle"),
                correlation,
            )?
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let (snapshot, _): (Snapshot, _) = parse(res, correlation).await?;
        if snapshot.intent_id != id
            || snapshot.remaining().is_err()
            || snapshot.money.amount_minor.get() <= 0
        {
            return Err(Error::Contract);
        }
        Ok(snapshot)
    }
    /// At-least-once finance event delivery. The receiver must commit its own
    /// inbox deduplication and business effects before acknowledging this lease.
    pub async fn claim_event(
        &self,
        correlation: Uuid,
    ) -> Result<Option<kepler_payments_protocol::outbox::Delivery>, Error> {
        if self.context(correlation).await?.role != "event_consumer" {
            return Err(Error::Denied(403));
        }
        let res = self
            .request(Method::POST, "v1/outbox/claim", correlation)?
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let (delivery, _): (Option<kepler_payments_protocol::outbox::Delivery>, _) =
            parse(res, correlation).await?;
        if let Some(ref d) = delivery {
            d.validate(self.tenant).map_err(|_| Error::Contract)?;
        }
        Ok(delivery)
    }
    /// Completion is idempotent for the same active lease; stale tokens are rejected.
    pub async fn complete_event(
        &self,
        event: Uuid,
        completion: &kepler_payments_protocol::outbox::Completion,
        correlation: Uuid,
    ) -> Result<(), Error> {
        if event.is_nil() || completion.lease_id.is_nil() {
            return Err(Error::InvalidRequest);
        }
        if self.context(correlation).await?.role != "event_consumer" {
            return Err(Error::Denied(403));
        }
        let res = self
            .request(
                Method::POST,
                &format!("v1/outbox/{event}/complete"),
                correlation,
            )?
            .json(completion)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::NO_CONTENT {
            return Err(status_error(res.status()));
        }
        if uuid_header(res.headers(), "x-correlation-id")? != correlation {
            return Err(Error::Contract);
        }
        uuid_header(res.headers(), "x-request-id")?;
        Ok(())
    }
    /// Persist key + command before sending; on uncertain result retain both and inspect lifecycle.
    /// HTTP 202 is durable acceptance, never proof of money movement. Replay is historical.
    pub async fn submit_payment_command(
        &self,
        id: Uuid,
        input: &Command,
        key: &str,
        correlation: Uuid,
    ) -> Result<LifecycleResult, Error> {
        if id.is_nil() || !valid_idempotency_key(key) {
            return Err(Error::InvalidRequest);
        }
        let ctx = self.context(correlation).await?;
        if ctx.role != "payment_operator" {
            return Err(Error::Denied(403));
        }
        let res = self
            .request(
                Method::POST,
                &format!("v1/payment-intents/{id}/lifecycle/commands"),
                correlation,
            )?
            .header("idempotency-key", key)
            .json(input)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        let replayed = match res.status() {
            StatusCode::OK => true,
            StatusCode::ACCEPTED => false,
            status => return Err(status_error(status)),
        };
        if one_header(res.headers(), "idempotency-replayed")?
            != if replayed { "true" } else { "false" }
        {
            return Err(Error::Contract);
        }
        let (snapshot, request_id): (Snapshot, _) = parse(res, correlation).await?;
        if snapshot.intent_id != id
            || snapshot.revision <= 0
            || snapshot.last_operation.is_none()
            || snapshot.remaining().is_err()
        {
            return Err(Error::Contract);
        }
        Ok(LifecycleResult {
            snapshot,
            replayed,
            request_id,
        })
    }
    /// Configured capability declarations, not a provider health or live enablement check.
    pub async fn providers(
        &self,
        after: Option<Uuid>,
        limit: u8,
        correlation: Uuid,
    ) -> Result<Vec<kepler_payments_protocol::ProviderView>, Error> {
        if !(1..=2).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let ctx = self.context(correlation).await?;
        if !Role::parse(&ctx.role).is_some_and(Role::can_read_lifecycle) {
            return Err(Error::Denied(403));
        }
        let mut req = self
            .request(Method::GET, "v1/providers", correlation)?
            .query(&[("limit", limit.to_string())]);
        if let Some(id) = after {
            req = req.query(&[("after", id.to_string())]);
        }
        let res = req.send().await.map_err(|_| Error::Transport)?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let (rows, _): (Vec<kepler_payments_protocol::ProviderView>, _) =
            parse_limited(res, correlation, 128 * 1024).await?;
        if rows.len() > usize::from(limit)
            || rows
                .iter()
                .any(|r| r.id.is_nil() || r.manifest.validate().is_err())
            || rows.windows(2).any(|r| r[0].id >= r[1].id)
            || after.is_some_and(|id| rows.first().is_some_and(|r| r.id <= id))
        {
            return Err(Error::Contract);
        }
        Ok(rows)
    }
    /// Read-only smoke check: reject access without either credential layer.
    /// Run only after an authenticated context check succeeds.
    pub async fn check_access_boundary(&self) -> Result<(), Error> {
        self.context(Uuid::new_v4()).await?;
        for missing in ["both", "edge", "origin"] {
            let mut headers = self.headers.clone();
            if missing != "origin" {
                headers.remove("cf-access-client-id");
                headers.remove("cf-access-client-secret");
            }
            if missing != "edge" {
                headers.remove(AUTHORIZATION);
            }
            let res = self
                .http
                .get(
                    self.base
                        .join("v1/context")
                        .map_err(|_| Error::Configuration)?,
                )
                .headers(headers)
                .send()
                .await
                .map_err(|_| Error::Transport)?;
            // Access must use service auth with the 401 response option; never accept redirects as proof.
            if !matches!(
                res.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                return Err(Error::Contract);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unsafe_endpoints() {
        for invalid in [
            "http://payments.example.com",
            "https://127.0.0.1",
            "https://user:pass@payments.example.com",
            "https://payments.example.com/path",
            "https://payments.example.com?x=1",
            "https://payments.example.com/#fragment",
            "https://payments.example.com:8443",
            "https://localhost",
        ] {
            assert_eq!(endpoint(invalid), Err(Error::Configuration));
        }
        assert!(endpoint("https://payments.example.com").is_ok());
    }
    #[test]
    fn all_credentials_are_sensitive_and_separate() {
        let token = format!("kp_{}.{}", Uuid::new_v4(), "a".repeat(64));
        let h = credentials("client-id", "client-secret", &token).unwrap();
        for name in [
            "cf-access-client-id",
            "cf-access-client-secret",
            "authorization",
        ] {
            assert!(h.get(name).unwrap().is_sensitive());
        }
        assert_eq!(
            h.get(AUTHORIZATION).unwrap().to_str().unwrap(),
            format!("Bearer {token}")
        );
        assert!(credentials("bad\nheader", "secret", &token).is_err());
        assert!(credentials("id", "secret", "bad").is_err());
    }
    #[test]
    fn rejects_duplicate_and_nil_response_ids() {
        let mut h = HeaderMap::new();
        h.insert(
            "x-request-id",
            HeaderValue::from_static("00000000-0000-0000-0000-000000000000"),
        );
        assert_eq!(uuid_header(&h, "x-request-id"), Err(Error::Contract));
        h.append(
            "x-request-id",
            HeaderValue::from_str(&Uuid::new_v4().to_string()).unwrap(),
        );
        assert_eq!(uuid_header(&h, "x-request-id"), Err(Error::Contract));
    }
}
