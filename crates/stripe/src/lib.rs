//! Real Stripe API v1 sandbox adapter. No live-mode implementation.
//! The only mutating paths are create+confirm, full capture, and cancellation.
//! The adapter does not expose client secrets, PANs, or raw provider responses.
#![forbid(unsafe_code)]

use chrono::Utc;
use kepler_payments_domain::{lifecycle::OperationKind, Currency, MinorUnits};
use kepler_payments_protocol::{
    Action, AdapterError, AdapterFuture, Capability, Environment, ErrorCode, Manifest, Method,
    Observation, PaymentAdapter, ProviderStatus, Request, Route, VerifiedEvent, VERSION,
};
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION},
    Client, RequestBuilder,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

pub const API_VERSION: &str = "2025-06-30.basil";
pub const ADAPTER: &str = "stripe-sandbox-v1";
const BASE: &str = "https://api.stripe.com/v1";
const MIN: i64 = 50;
const MAX: i64 = 1_000_000; // Kepler sandbox policy, not a Stripe global limit.
const MAX_BODY: usize = 256 * 1024;
type Result<T> = std::result::Result<T, AdapterError>;

fn error(code: ErrorCode) -> AdapterError {
    AdapterError { code }
}
fn invalid() -> AdapterError {
    error(ErrorCode::InvalidRequest)
}
fn malformed() -> AdapterError {
    error(ErrorCode::MalformedResponse)
}
fn unknown() -> AdapterError {
    error(ErrorCode::Unknown)
}

fn sandbox_env() -> Result<()> {
    match std::env::var("KEPLER_ENV").as_deref() {
        Ok("local" | "test" | "staging") => Ok(()),
        _ => Err(error(ErrorCode::Permission)),
    }
}
fn id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        !suffix.is_empty()
            && value.len() <= 128
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}
fn test_key(value: &str) -> bool {
    id(value, "sk_test_") || id(value, "rk_test_")
}
/// Tokens are issued by Stripe, never supplied as raw card data.
pub fn valid_payment_method(value: &str) -> bool {
    id(value, "pm_")
}

pub fn manifest() -> Manifest {
    Manifest {
        protocol_version: VERSION,
        adapter: ADAPTER.to_owned(),
        environment: Environment::Sandbox,
        capabilities: [Action::Authorize, Action::Capture, Action::Cancel]
            .into_iter()
            .map(|action| Capability {
                action,
                method: Method::Card,
                currency: Currency::Usd,
                minimum: MinorUnits::new(MIN).expect("positive constant"),
                maximum: MinorUnits::new(MAX).expect("positive constant"),
                partial: false,
                lookup: true,
            })
            .collect(),
    }
}
pub fn route(tenant: Uuid, route_id: Uuid, account: String) -> Result<Route> {
    let route = Route {
        id: route_id,
        tenant_id: tenant,
        account_ref: account,
        manifest: manifest(),
    };
    validate_route(&route)?;
    Ok(route)
}
fn validate_route(route: &Route) -> Result<()> {
    route.validate().map_err(|_| invalid())?;
    if route.manifest != manifest() || !id(&route.account_ref, "acct_") {
        return Err(invalid());
    }
    Ok(())
}
fn http_error(status: u16) -> AdapterError {
    error(match status {
        400 => ErrorCode::InvalidRequest,
        401 => ErrorCode::Authentication,
        402 => ErrorCode::Declined,
        403 => ErrorCode::Permission,
        429 => ErrorCode::RateLimited,
        500..=599 => ErrorCode::Unavailable,
        _ => ErrorCode::Unknown,
    })
}
fn transport(err: reqwest::Error) -> AdapterError {
    error(if err.is_timeout() {
        ErrorCode::Timeout
    } else {
        ErrorCode::Unavailable
    })
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| malformed())
}

#[derive(Deserialize)]
struct Account {
    id: String,
    object: String,
}

// Deliberately not Debug; skipped fields include client_secret and card details.
#[derive(Deserialize)]
struct PaymentIntent {
    id: String,
    object: String,
    amount: i64,
    amount_capturable: i64,
    amount_received: i64,
    currency: String,
    livemode: bool,
    capture_method: String,
    confirmation_method: String,
    payment_method_types: Vec<String>,
    status: String,
    metadata: BTreeMap<String, String>,
    latest_charge: Option<String>,
    last_payment_error: Option<PaymentError>,
}
#[derive(Deserialize)]
struct PaymentError {
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct DeclineEnvelope {
    error: Decline,
}
#[derive(Deserialize)]
struct Decline {
    #[serde(rename = "type")]
    kind: String,
    payment_intent: Option<PaymentIntent>,
}
#[derive(Deserialize)]
struct SearchItem {
    id: String,
}
#[derive(Deserialize)]
struct SearchResponse {
    object: String,
    has_more: bool,
    data: Vec<SearchItem>,
}
impl SearchResponse {
    fn unique_id(self) -> Result<String> {
        if self.object != "search_result" || self.has_more || self.data.len() != 1 {
            return Err(unknown());
        }
        let found = self.data.into_iter().next().ok_or_else(unknown)?.id;
        if !id(&found, "pi_") {
            return Err(malformed());
        }
        Ok(found)
    }
}

fn check_request(route: &Route, request: &Request, execute: bool) -> Result<()> {
    let i = &request.identity;
    if i.tenant_id != route.tenant_id
        || i.route_id != route.id
        || i.intent_id.is_nil()
        || i.operation_id.is_nil()
        || i.correlation_id.is_nil()
    {
        return Err(invalid());
    }
    route
        .manifest
        .require(i.kind.into(), i.method, i.money, false, true)
        .map_err(|_| error(ErrorCode::Unsupported))?;
    if i.kind == OperationKind::Authorize {
        if request.authorization_ref.is_some()
            || (execute
                && (request.provider_operation_ref.is_some()
                    || !request
                        .instrument
                        .as_ref()
                        .is_some_and(|v| valid_payment_method(v.expose()))))
            || (!execute && request.instrument.is_some())
        {
            return Err(invalid());
        }
    } else if request.instrument.is_some()
        || !request
            .authorization_ref
            .as_deref()
            .is_some_and(|v| id(v, "pi_"))
        || request
            .provider_operation_ref
            .as_ref()
            .is_some_and(|v| Some(v) != request.authorization_ref.as_ref())
    {
        return Err(invalid());
    }
    if request
        .provider_operation_ref
        .as_deref()
        .is_some_and(|v| !id(v, "pi_"))
    {
        return Err(invalid());
    }
    Ok(())
}
fn metadata_matches(pi: &PaymentIntent, key: &str, value: Uuid) -> bool {
    pi.metadata
        .get(key)
        .is_some_and(|v| v == &value.to_string())
}
fn check_intent(req: &Request, pi: &PaymentIntent) -> Result<()> {
    let i = &req.identity;
    let sum = pi.amount_capturable.checked_add(pi.amount_received);
    if pi.object != "payment_intent"
        || !id(&pi.id, "pi_")
        || pi.livemode
        || pi.currency != "usd"
        || pi.amount != i.money.amount_minor.get()
        || pi.amount_capturable < 0
        || pi.amount_received < 0
        || sum.is_none_or(|n| n > pi.amount)
        || pi.capture_method != "manual"
        || pi.confirmation_method != "manual"
        || pi.payment_method_types.len() != 1
        || pi.payment_method_types[0] != "card"
        || !metadata_matches(pi, "kepler_tenant", i.tenant_id)
        || !metadata_matches(pi, "kepler_route", i.route_id)
        || !metadata_matches(pi, "kepler_intent", i.intent_id)
        || req
            .provider_operation_ref
            .as_ref()
            .is_some_and(|r| r != &pi.id)
        || req.authorization_ref.as_ref().is_some_and(|r| r != &pi.id)
    {
        return Err(malformed());
    }
    let auth_id = pi
        .metadata
        .get("kepler_authorization")
        .and_then(|v| Uuid::parse_str(v).ok());
    if auth_id.is_none_or(|v| v.is_nil())
        || (i.kind == OperationKind::Authorize
            && !metadata_matches(pi, "kepler_authorization", i.operation_id))
    {
        return Err(malformed());
    }
    Ok(())
}
fn fully_authorized(pi: &PaymentIntent) -> bool {
    pi.status == "requires_capture"
        && pi.amount_capturable == pi.amount
        && pi.amount_received == 0
        && pi.latest_charge.as_deref().is_some_and(|v| id(v, "ch_"))
        && !pi.metadata.contains_key("kepler_capture")
}
fn observation(req: &Request, pi: &PaymentIntent) -> Result<Observation> {
    check_intent(req, pi)?;
    let no_funds = pi.amount_received == 0 && pi.amount_capturable == 0;
    let status = match req.identity.kind {
        OperationKind::Authorize => match pi.status.as_str() {
            "requires_capture" if fully_authorized(pi) => ProviderStatus::Confirmed,
            "requires_action" if no_funds => ProviderStatus::RequiresAction,
            // Only terminal canceled is rejected. requires_payment_method remains uncertain:
            // a PaymentIntent in that status is externally confirmable again.
            "canceled" if no_funds => ProviderStatus::DefinitivelyRejected,
            "processing" | "requires_confirmation" | "requires_payment_method" => {
                ProviderStatus::Pending
            }
            _ => ProviderStatus::Unknown,
        },
        OperationKind::Capture => match pi.status.as_str() {
            "succeeded"
                if pi.amount_received == pi.amount
                    && pi.amount_capturable == 0
                    && metadata_matches(pi, "kepler_capture", req.identity.operation_id)
                    && pi.latest_charge.as_deref().is_some_and(|v| id(v, "ch_")) =>
            {
                ProviderStatus::Confirmed
            }
            "processing" | "requires_capture" => ProviderStatus::Pending,
            // No generic rejection of capture: an expired authorization also needs releasing.
            _ => ProviderStatus::Unknown,
        },
        OperationKind::Cancel => match pi.status.as_str() {
            // Cancel confirms the desired outcome (hold gone, no debit), even if Stripe
            // automatically expired the already-bound authorization before our request.
            "canceled" if no_funds && !pi.metadata.contains_key("kepler_capture") => {
                ProviderStatus::Confirmed
            }
            "processing" | "requires_capture" => ProviderStatus::Pending,
            _ => ProviderStatus::Unknown,
        },
    };
    // Deterministic evidence deduplication across process restarts and read-only lookups.
    let label = match status {
        ProviderStatus::Confirmed => "confirmed",
        ProviderStatus::DefinitivelyRejected => "rejected",
        ProviderStatus::RequiresAction => "requires_action",
        ProviderStatus::Pending => "pending",
        ProviderStatus::Expired => "expired",
        ProviderStatus::Unknown => "unknown",
    };
    Ok(Observation {
        identity: req.identity.clone(),
        evidence_id: format!("stripe-v1:{}:{label}", req.identity.operation_id),
        provider_operation_ref: pi.id.clone(),
        status,
        observed_at: Utc::now(),
        fee: None,
    })
}

fn authorization_form(req: &Request) -> Result<Vec<(&'static str, String)>> {
    let i = &req.identity;
    let instrument = req
        .instrument
        .as_ref()
        .filter(|v| valid_payment_method(v.expose()))
        .ok_or_else(invalid)?;
    Ok(vec![
        ("amount", i.money.amount_minor.get().to_string()),
        ("currency", "usd".into()),
        ("payment_method", instrument.expose().to_owned()),
        ("payment_method_types[]", "card".into()),
        ("capture_method", "manual".into()),
        ("confirmation_method", "manual".into()),
        ("confirm", "true".into()),
        ("metadata[kepler_tenant]", i.tenant_id.to_string()),
        ("metadata[kepler_route]", i.route_id.to_string()),
        ("metadata[kepler_intent]", i.intent_id.to_string()),
        ("metadata[kepler_authorization]", i.operation_id.to_string()),
    ])
}
fn search_query(req: &Request) -> String {
    format!(
        "metadata[\"kepler_authorization\"]:\"{}\"",
        req.identity.operation_id
    )
}

/// One credential, one isolated Stripe account, one registered tenant route.
/// No constructor accepts a URL, live credential, proxy, or custom TLS root.
mod webhook;
pub struct StripeSandbox {
    route: Route,
    http: Client,
    webhook_keys: Vec<ring::hmac::Key>,
}
impl StripeSandbox {
    pub async fn connect(route: Route, secret: &str) -> Result<Self> {
        sandbox_env()?;
        validate_route(&route)?;
        if !test_key(secret) {
            return Err(error(ErrorCode::Authentication));
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {secret}")).map_err(|_| invalid())?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert("stripe-version", HeaderValue::from_static(API_VERSION));
        let http = Client::builder()
            .default_headers(headers)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(transport)?;
        let this = Self {
            route,
            http,
            webhook_keys: Vec::new(),
        };
        // GET /v1/account identifies the account of this API key, not an arbitrary Connect account.
        let account: Account = this
            .get_json(this.http.get(format!("{BASE}/account")))
            .await?;
        if account.object != "account" || account.id != this.route.account_ref {
            return Err(error(ErrorCode::Authentication));
        }
        Ok(this)
    }
    /// Endpoint-specific secrets; optional previous key supports rotation.
    pub fn with_webhook_secrets(mut self, current: &str, previous: Option<&str>) -> Result<Self> {
        sandbox_env()?;
        self.webhook_keys = vec![webhook::key(current)?];
        if let Some(key) = previous {
            self.webhook_keys.push(webhook::key(key)?);
        }
        Ok(self)
    }
    async fn send(&self, req: RequestBuilder) -> Result<(u16, Vec<u8>)> {
        sandbox_env()?;
        let mut response = req.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err(malformed());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if body.len().saturating_add(chunk.len()) > MAX_BODY {
                return Err(malformed());
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, body))
    }
    async fn get_json<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let (status, body) = self.send(req).await?;
        if status != 200 {
            return Err(http_error(status));
        }
        decode(&body)
    }
    async fn retrieve(&self, pi_id: &str) -> Result<PaymentIntent> {
        if !id(pi_id, "pi_") {
            return Err(invalid());
        }
        let pi: PaymentIntent = self
            .get_json(self.http.get(format!("{BASE}/payment_intents/{pi_id}")))
            .await?;
        if pi.id != pi_id {
            return Err(malformed());
        }
        Ok(pi)
    }
    async fn execute_inner(&self, request: &Request) -> Result<Observation> {
        sandbox_env()?;
        check_request(&self.route, request, true)?;
        let key = request.idempotency_key();
        if request.identity.kind == OperationKind::Authorize {
            let (status, body) = self
                .send(
                    self.http
                        .post(format!("{BASE}/payment_intents"))
                        .header("idempotency-key", &key)
                        .form(&authorization_form(request)?),
                )
                .await?;
            if status == 200 {
                return observation(request, &decode(&body)?);
            }
            // Stripe may return an embedded PI on a card error. It is authenticated but
            // NOT proof of a terminal denial unless its verified status is canceled.
            if status == 402 {
                if let Ok(decline) = decode::<DeclineEnvelope>(&body) {
                    if decline.error.kind == "card_error" {
                        if let Some(pi) = decline.error.payment_intent {
                            let obs = observation(request, &pi)?;
                            if pi
                                .last_payment_error
                                .as_ref()
                                .is_some_and(|e| e.kind == "card_error")
                            {
                                return Ok(obs);
                            }
                        }
                    }
                }
            }
            return Err(http_error(status));
        }

        let pi_id = request.authorization_ref.as_deref().ok_or_else(invalid)?;
        let prior = self.retrieve(pi_id).await?;
        let observed = observation(request, &prior)?;
        if observed.status == ProviderStatus::Confirmed {
            return Ok(observed);
        }
        // Full capture / full cancellation only, after checking exact hold, currency,
        // account-bound PI and metadata. Never act on a partial or externally edited PI.
        if !fully_authorized(&prior) {
            return Err(unknown());
        }
        let post = match request.identity.kind {
            OperationKind::Capture => self
                .http
                .post(format!("{BASE}/payment_intents/{pi_id}/capture"))
                .form(&[
                    (
                        "amount_to_capture",
                        request.identity.money.amount_minor.get().to_string(),
                    ),
                    (
                        "metadata[kepler_capture]",
                        request.identity.operation_id.to_string(),
                    ),
                ]),
            OperationKind::Cancel => self
                .http
                .post(format!("{BASE}/payment_intents/{pi_id}/cancel")),
            OperationKind::Authorize => return Err(invalid()),
        };
        let (status, body) = self.send(post.header("idempotency-key", &key)).await?;
        if status != 200 {
            return Err(http_error(status));
        }
        observation(request, &decode(&body)?)
    }
    async fn lookup_inner(&self, request: &Request) -> Result<Observation> {
        sandbox_env()?;
        check_request(&self.route, request, false)?;
        let pi_id = match request
            .provider_operation_ref
            .as_ref()
            .or(request.authorization_ref.as_ref())
        {
            Some(v) => v.clone(),
            None => {
                // Search is eventually consistent. Only a unique positive result is usable
                // and even that must be retrieved and independently checked. Empty != failure.
                let search: SearchResponse = self
                    .get_json(
                        self.http
                            .get(format!("{BASE}/payment_intents/search"))
                            .query(&[("query", search_query(request)), ("limit", "2".into())]),
                    )
                    .await?;
                search.unique_id()?
            }
        };
        observation(request, &self.retrieve(&pi_id).await?)
    }
}
impl PaymentAdapter for StripeSandbox {
    fn route(&self) -> &Route {
        &self.route
    }
    fn execute<'a>(&'a self, request: &'a Request) -> AdapterFuture<'a, Observation> {
        Box::pin(self.execute_inner(request))
    }
    fn lookup<'a>(&'a self, request: &'a Request) -> AdapterFuture<'a, Observation> {
        Box::pin(self.lookup_inner(request))
    }
    fn verify_webhook<'a>(
        &'a self,
        raw: &'a [u8],
        headers: &'a [(&'a str, &'a [u8])],
    ) -> AdapterFuture<'a, VerifiedEvent> {
        Box::pin(async {
            sandbox_env()?;
            webhook::verify(
                &self.route,
                &self.webhook_keys,
                raw,
                headers,
                Utc::now().timestamp(),
            )
        })
    }
}

#[cfg(test)]
mod tests;
