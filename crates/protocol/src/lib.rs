//! Kepler Payment Protocol v1. No vendor endpoints, credentials or simulated money movement.
#![forbid(unsafe_code)]
use chrono::{DateTime, Utc};
use kepler_payments_domain::{
    lifecycle::{valid_reference, Evidence, OperationKind, Outcome, Snapshot},
    Currency, MinorUnits, Money,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};
use uuid::Uuid;

pub const VERSION: u16 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Card,
    Uzcard,
    Humo,
    ApplePay,
    GooglePay,
    BankTransfer,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Sandbox,
    Live,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Authorize,
    Capture,
    Cancel,
    Refund,
    Payout,
    DisputeRead,
    SettlementReport,
}
impl From<OperationKind> for Action {
    fn from(value: OperationKind) -> Self {
        match value {
            OperationKind::Authorize => Self::Authorize,
            OperationKind::Capture => Self::Capture,
            OperationKind::Cancel => Self::Cancel,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub action: Action,
    pub method: Method,
    pub currency: Currency,
    pub minimum: MinorUnits,
    pub maximum: MinorUnits,
    pub partial: bool,
    pub lookup: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub protocol_version: u16,
    pub adapter: String,
    pub environment: Environment,
    pub capabilities: Vec<Capability>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid protocol input")]
    Invalid,
    #[error("unsupported capability")]
    Unsupported,
    #[error("provider evidence identity mismatch")]
    Mismatch,
}
impl Manifest {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.protocol_version != VERSION
            || !valid_reference(&self.adapter)
            || self.capabilities.is_empty()
            || self.capabilities.len() > 256
        {
            return Err(ProtocolError::Invalid);
        }
        for (i, c) in self.capabilities.iter().enumerate() {
            if c.minimum.get() == 0
                || c.minimum > c.maximum
                || self.capabilities[..i].iter().any(|p| {
                    p.action == c.action && p.method == c.method && p.currency == c.currency
                })
            {
                return Err(ProtocolError::Invalid);
            }
            if c.partial && !matches!(c.action, Action::Capture | Action::Refund) {
                return Err(ProtocolError::Invalid);
            }
        }
        Ok(())
    }
    pub fn require(
        &self,
        action: Action,
        method: Method,
        money: Money,
        partial: bool,
        lookup: bool,
    ) -> Result<&Capability, ProtocolError> {
        self.validate()?;
        self.capabilities
            .iter()
            .find(|c| {
                c.action == action
                    && c.method == method
                    && c.currency == money.currency
                    && money.amount_minor >= c.minimum
                    && money.amount_minor <= c.maximum
                    && (!partial || c.partial)
                    && (!lookup || c.lookup)
            })
            .ok_or(ProtocolError::Unsupported)
    }
}
/// A route is an immutable binding to a tenant/provider merchant account. Never reuse its ID for another account or environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub account_ref: String,
    pub manifest: Manifest,
}
impl Route {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.id.is_nil() || self.tenant_id.is_nil() || !valid_reference(&self.account_ref) {
            return Err(ProtocolError::Invalid);
        }
        self.manifest.validate()
    }
}
/// A provider-issued opaque reference, not PAN/CVV/PIN. No Debug or serde implementations.
/// Provider-specific validation and secure acquisition are responsibilities of the checkout adapter.
pub struct InstrumentRef(String);
impl InstrumentRef {
    pub fn new(value: String) -> Result<Self, ProtocolError> {
        if value.is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
            return Err(ProtocolError::Invalid);
        }
        Ok(Self(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub intent_id: Uuid,
    pub operation_id: Uuid,
    pub correlation_id: Uuid,
    pub kind: OperationKind,
    pub method: Method,
    pub money: Money,
}
/// No wire serialization: adapters must explicitly build provider-specific requests.
pub struct Request {
    pub identity: Identity,
    pub authorization_ref: Option<String>,
    pub provider_operation_ref: Option<String>,
    pub instrument: Option<InstrumentRef>,
}
impl Request {
    pub fn from_snapshot(
        route: &Route,
        s: &Snapshot,
        method: Method,
        correlation_id: Uuid,
        instrument: Option<InstrumentRef>,
    ) -> Result<Self, ProtocolError> {
        route.validate()?;
        let op = s.last_operation.as_ref().ok_or(ProtocolError::Invalid)?;
        if s.intent_id.is_nil()
            || op.id.is_nil()
            || correlation_id.is_nil()
            || !op.phase.active()
            || op.money.currency != s.money.currency
            || op.money.amount_minor.get() == 0
            || op
                .provider_route
                .as_ref()
                .is_some_and(|r| r != &route.id.to_string())
        {
            return Err(ProtocolError::Mismatch);
        }
        if op.kind != OperationKind::Authorize
            && !s
                .authorization_provider_id
                .as_deref()
                .is_some_and(valid_reference)
        {
            return Err(ProtocolError::Invalid);
        }
        if instrument.is_some() && op.kind != OperationKind::Authorize {
            return Err(ProtocolError::Invalid);
        }
        let partial = op.kind == OperationKind::Capture
            && op.money.amount_minor.get() < s.remaining().map_err(|_| ProtocolError::Invalid)?;
        route
            .manifest
            .require(op.kind.into(), method, op.money, partial, true)?;
        Ok(Self {
            identity: Identity {
                tenant_id: route.tenant_id,
                route_id: route.id,
                intent_id: s.intent_id,
                operation_id: op.id,
                correlation_id,
                kind: op.kind,
                method,
                money: op.money,
            },
            authorization_ref: s.authorization_provider_id.clone(),
            provider_operation_ref: op.provider_operation_id.clone(),
            instrument,
        })
    }
    pub fn idempotency_key(&self) -> String {
        self.identity.operation_id.to_string()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    Authentication,
    Permission,
    RateLimited,
    Unavailable,
    Timeout,
    Declined,
    Unsupported,
    MalformedResponse,
    Unknown,
}
/// All transport errors are uncertain after claim, even if a provider returns HTTP 4xx/5xx.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterError {
    pub code: ErrorCode,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Pending,
    Unknown,
    RequiresAction,
    Confirmed,
    DefinitivelyRejected,
    Expired,
}
/// Adapters may produce this only from authenticated provider evidence, not caller input.
/// Confirmed means exact operation completed; rejection/expiry means proven no financial effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub identity: Identity,
    pub evidence_id: String,
    pub provider_operation_ref: String,
    pub status: ProviderStatus,
    pub observed_at: DateTime<Utc>,
    pub fee: Option<Money>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Normalized {
    Uncertain,
    Evidence(Evidence),
}
pub fn normalize(expected: &Identity, observed: &Observation) -> Result<Normalized, ProtocolError> {
    if expected != &observed.identity
        || !valid_reference(&observed.evidence_id)
        || !valid_reference(&observed.provider_operation_ref)
    {
        return Err(ProtocolError::Mismatch);
    }
    let outcome = match observed.status {
        ProviderStatus::Pending | ProviderStatus::Unknown => return Ok(Normalized::Uncertain),
        ProviderStatus::RequiresAction if expected.kind == OperationKind::Authorize => {
            Outcome::RequiresAction
        }
        ProviderStatus::Expired if expected.kind == OperationKind::Authorize => Outcome::Expired,
        ProviderStatus::Confirmed => Outcome::Confirmed,
        ProviderStatus::DefinitivelyRejected => Outcome::Rejected,
        _ => return Err(ProtocolError::Invalid),
    };
    Ok(Normalized::Evidence(Evidence {
        provider_route: expected.route_id.to_string(),
        evidence_id: observed.evidence_id.clone(),
        provider_operation_id: observed.provider_operation_ref.clone(),
        operation_id: expected.operation_id,
        money: expected.money,
        outcome,
    }))
}
pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;
/// Account-specific implementation; authentication, serialization, response mapping and signature verification are vendor-specific.
/// Lookup is read-only and must use stable operation IDs even when an external transaction ID was not returned.
pub trait PaymentAdapter: Send + Sync {
    fn route(&self) -> &Route;
    fn execute<'a>(&'a self, request: &'a Request) -> AdapterFuture<'a, Observation>;
    fn lookup<'a>(&'a self, request: &'a Request) -> AdapterFuture<'a, Observation>;
    fn verify_webhook<'a>(
        &'a self,
        raw: &'a [u8],
        headers: &'a [(&'a str, &'a [u8])],
    ) -> AdapterFuture<'a, VerifiedEvent>;
}
/// Verified event identity only. An event wakes a read-only reconciliation job; never authorizes a financial transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEvent {
    pub route_id: Uuid,
    pub intent_id: Uuid,
    pub provider_event_ref: String,
    pub operation_id: Uuid,
    pub occurred_at: DateTime<Utc>,
}
/// Independent reporting DTOs. Not wired to Lifecycle until their respective blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettlementLine {
    pub provider_transaction_ref: String,
    pub gross: Money,
    pub fee: Money,
    pub net: Money,
    pub settled_at: DateTime<Utc>,
}
impl SettlementLine {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !valid_reference(&self.provider_transaction_ref)
            || self.gross.currency != self.fee.currency
            || self.gross.currency != self.net.currency
            || self
                .gross
                .amount_minor
                .get()
                .checked_sub(self.fee.amount_minor.get())
                != Some(self.net.amount_minor.get())
        {
            return Err(ProtocolError::Invalid);
        }
        Ok(())
    }
}

/// Exact decimal scale conversion. No rounding of payment principal is permitted.
/// `source_exponent` and `target_exponent` must come from documented provider/currency rules.
pub fn rescale(
    amount: MinorUnits,
    source_exponent: u8,
    target_exponent: u8,
) -> Result<MinorUnits, ProtocolError> {
    if source_exponent > 9 || target_exponent > 9 {
        return Err(ProtocolError::Invalid);
    }
    let factor = 10i64.pow(u32::from(source_exponent.abs_diff(target_exponent)));
    let n = if target_exponent >= source_exponent {
        amount
            .get()
            .checked_mul(factor)
            .ok_or(ProtocolError::Invalid)?
    } else {
        if amount.get() % factor != 0 {
            return Err(ProtocolError::Invalid);
        }
        amount.get() / factor
    };
    MinorUnits::new(n).map_err(|_| ProtocolError::Invalid)
}
/// Explicit, independent future contracts. They are not executable lifecycle commands in Block 04.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefundRequest {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub refund_id: Uuid,
    pub capture_ref: String,
    pub money: Money,
}
/// Beneficiary reference is issued by an authorized partner. No bank account details in the common contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayoutRequest {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub payout_id: Uuid,
    pub beneficiary_ref: String,
    pub money: Money,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferObservation {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub operation_id: Uuid,
    pub provider_ref: String,
    pub money: Money,
    pub status: ProviderStatus,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRequest {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportPage {
    pub lines: Vec<SettlementLine>,
    pub next_cursor: Option<String>,
}
/// Optional capability-specific interfaces; absence is unsupported, never a fabricated success.
pub trait RefundAdapter: PaymentAdapter {
    fn refund<'a>(&'a self, req: &'a RefundRequest) -> AdapterFuture<'a, TransferObservation>;
    fn lookup_refund<'a>(
        &'a self,
        req: &'a RefundRequest,
    ) -> AdapterFuture<'a, TransferObservation>;
}
pub trait PayoutAdapter: PaymentAdapter {
    fn payout<'a>(&'a self, req: &'a PayoutRequest) -> AdapterFuture<'a, TransferObservation>;
    fn lookup_payout<'a>(
        &'a self,
        req: &'a PayoutRequest,
    ) -> AdapterFuture<'a, TransferObservation>;
}
pub trait SettlementAdapter: PaymentAdapter {
    fn report<'a>(&'a self, req: &'a ReportRequest) -> AdapterFuture<'a, ReportPage>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderView {
    pub id: Uuid,
    pub manifest: Manifest,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
}

/// Provider-specific code mappings must be constructed from an official, versioned contract.
/// Unknown status/error codes never map to success or a definitive rejection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusRule {
    pub action: Action,
    pub external_code: String,
    pub status: ProviderStatus,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorRule {
    pub external_code: String,
    pub code: ErrorCode,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappingTable {
    pub contract_revision: String,
    pub statuses: Vec<StatusRule>,
    pub errors: Vec<ErrorRule>,
}
fn valid_code(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}
impl MappingTable {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !valid_reference(&self.contract_revision)
            || self.statuses.len() > 1024
            || self.errors.len() > 1024
        {
            return Err(ProtocolError::Invalid);
        }
        for (i, r) in self.statuses.iter().enumerate() {
            if !valid_code(&r.external_code)
                || self.statuses[..i]
                    .iter()
                    .any(|p| p.action == r.action && p.external_code == r.external_code)
            {
                return Err(ProtocolError::Invalid);
            }
            if matches!(
                r.status,
                ProviderStatus::RequiresAction | ProviderStatus::Expired
            ) && r.action != Action::Authorize
            {
                return Err(ProtocolError::Invalid);
            }
        }
        for (i, r) in self.errors.iter().enumerate() {
            if !valid_code(&r.external_code)
                || self.errors[..i]
                    .iter()
                    .any(|p| p.external_code == r.external_code)
            {
                return Err(ProtocolError::Invalid);
            }
        }
        Ok(())
    }
    pub fn status(&self, action: Action, code: &str) -> Result<ProviderStatus, ProtocolError> {
        self.validate()?;
        Ok(self
            .statuses
            .iter()
            .find(|r| r.action == action && r.external_code == code)
            .map_or(ProviderStatus::Unknown, |r| r.status))
    }
    pub fn error(&self, code: &str) -> Result<AdapterError, ProtocolError> {
        self.validate()?;
        Ok(AdapterError {
            code: self
                .errors
                .iter()
                .find(|r| r.external_code == code)
                .map_or(ErrorCode::Unknown, |r| r.code),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisputeRequest {
    pub tenant_id: Uuid,
    pub route_id: Uuid,
    pub dispute_ref: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisputeStatus {
    Open,
    NeedsResponse,
    UnderReview,
    Won,
    Lost,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisputeObservation {
    pub dispute_ref: String,
    pub payment_ref: String,
    pub money: Money,
    pub status: DisputeStatus,
    pub response_deadline: Option<DateTime<Utc>>,
}
pub trait DisputeAdapter: PaymentAdapter {
    fn lookup_dispute<'a>(
        &'a self,
        req: &'a DisputeRequest,
    ) -> AdapterFuture<'a, DisputeObservation>;
}

/// Versioned at-least-once event delivery contract for kepler-backend.
pub mod outbox {
    use super::*;
    use kepler_payments_domain::lifecycle::{Phase, Status};
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum EventType {
        #[serde(rename = "payment_intent.draft_created.v1")]
        DraftCreated,
        #[serde(rename = "payment.lifecycle.changed.v1")]
        LifecycleChanged,
        #[serde(rename = "settlement.changed.v1")]
        SettlementChanged,
        #[serde(rename = "travel.changed.v1")]
        TravelChanged,
        #[serde(rename = "refund.changed.v1")]
        RefundChanged,
        #[serde(rename = "dispute.changed.v1")]
        DisputeChanged,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct DraftPayload {
        pub intent_id: Uuid,
        pub booking_id: Uuid,
        pub status: Status,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct LifecyclePayload {
        pub event_id: Uuid,
        pub intent_id: Uuid,
        pub revision: i64,
        pub status: Status,
        pub money: Money,
        pub authorized_minor: MinorUnits,
        pub captured_minor: MinorUnits,
        pub released_minor: MinorUnits,
        pub operation_id: Uuid,
        pub operation_kind: OperationKind,
        pub operation_phase: Phase,
        pub operation_money: Money,
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum SettlementKind {
        PlanCreated,
        CaptureAllocated,
        ObligationAdjusted,
        EligibilityChanged,
        BatchPrepared,
        BatchApproved,
        BatchUnknown,
        BatchSettled,
        BatchCanceled,
    }
    fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Option<T>, D::Error> {
        Option::<T>::deserialize(d)
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct SettlementPayload {
        pub kind: SettlementKind,
        pub record_id: Uuid,
        pub intent_id: Uuid,
        #[serde(deserialize_with = "required_option")]
        pub plan_id: Option<Uuid>,
        #[serde(deserialize_with = "required_option")]
        pub batch_id: Option<Uuid>,
    }
    impl SettlementPayload {
        fn valid(&self, resource: Uuid) -> bool {
            use SettlementKind::*;
            let plan = matches!(
                self.kind,
                PlanCreated | CaptureAllocated | ObligationAdjusted | EligibilityChanged
            );
            self.intent_id == resource
                && !self.record_id.is_nil()
                && if plan {
                    self.plan_id.is_some_and(|id| !id.is_nil()) && self.batch_id.is_none()
                } else {
                    self.batch_id.is_some_and(|id| !id.is_nil()) && self.plan_id.is_none()
                }
        }
    }
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TravelRecordKind {
        Contract,
        Attempt,
        Reduction,
        ServiceReport,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct TravelPayload {
        pub kind: TravelRecordKind,
        pub record_id: Uuid,
        pub booking_id: Uuid,
        #[serde(deserialize_with = "required_option")]
        pub intent_id: Option<Uuid>,
    }
    impl TravelPayload {
        fn valid(&self, resource: Uuid) -> bool {
            self.booking_id == resource
                && !self.record_id.is_nil()
                && (self.record_id == resource) == (self.kind == TravelRecordKind::Contract)
                && if self.kind == TravelRecordKind::Attempt {
                    self.intent_id.is_some_and(|id| !id.is_nil())
                } else {
                    self.intent_id.is_none()
                }
        }
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct ReturnPayload {
        pub case_id: Uuid,
        pub intent_id: Uuid,
        #[serde(deserialize_with = "required_option")]
        pub event_id: Option<Uuid>,
        pub status: kepler_payments_domain::refund::Status,
        pub revision: i64,
    }
    impl ReturnPayload {
        fn valid(&self, resource: Uuid, refund: bool) -> bool {
            use kepler_payments_domain::refund::Status::*;
            self.intent_id == resource
                && !self.case_id.is_nil()
                && if self.revision == 0 {
                    self.event_id.is_none()
                        && self.status == if refund { Requested } else { Opened }
                } else {
                    self.revision > 0
                        && self.event_id.is_some_and(|id| !id.is_nil())
                        && !matches!(self.status, Requested | Opened)
                }
        }
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(untagged)]
    pub enum Payload {
        Draft(DraftPayload),
        Lifecycle(LifecyclePayload),
        Settlement(SettlementPayload),
        Travel(TravelPayload),
        Return(ReturnPayload),
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Delivery {
        pub tenant_id: Uuid,
        pub id: Uuid,
        pub lease_id: Uuid,
        pub lease_until: DateTime<Utc>,
        pub attempts: i64,
        pub correlation_id: Uuid,
        pub event_type: EventType,
        pub resource_id: Uuid,
        pub payload: Payload,
        pub created_at: DateTime<Utc>,
    }
    impl Delivery {
        pub fn validate(&self, tenant: Uuid) -> Result<(), ProtocolError> {
            if tenant.is_nil()
                || self.tenant_id != tenant
                || self.id.is_nil()
                || self.lease_id.is_nil()
                || self.resource_id.is_nil()
                || self.correlation_id.is_nil()
                || self.attempts < 1
            {
                return Err(ProtocolError::Invalid);
            }
            match (&self.event_type, &self.payload) {
                (EventType::DraftCreated, Payload::Draft(d))
                    if d.intent_id == self.resource_id
                        && !d.booking_id.is_nil()
                        && d.status == Status::Draft =>
                {
                    Ok(())
                }
                (EventType::LifecycleChanged, Payload::Lifecycle(l))
                    if l.intent_id == self.resource_id
                        && !l.event_id.is_nil()
                        && !l.operation_id.is_nil()
                        && l.revision > 0
                        && l.money.amount_minor.get() > 0
                        && l.operation_money.currency == l.money.currency
                        && l.authorized_minor.get() <= l.money.amount_minor.get()
                        && l.captured_minor
                            .get()
                            .checked_add(l.released_minor.get())
                            .is_some_and(|n| n <= l.authorized_minor.get()) =>
                {
                    Ok(())
                }
                (EventType::SettlementChanged, Payload::Settlement(s))
                    if s.valid(self.resource_id) =>
                {
                    Ok(())
                }
                (EventType::TravelChanged, Payload::Travel(t)) if t.valid(self.resource_id) => {
                    Ok(())
                }
                (EventType::RefundChanged, Payload::Return(r))
                    if r.valid(self.resource_id, true) =>
                {
                    Ok(())
                }
                (EventType::DisputeChanged, Payload::Return(r))
                    if r.valid(self.resource_id, false) =>
                {
                    Ok(())
                }
                _ => Err(ProtocolError::Mismatch),
            }
        }
    }
    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CompletionOutcome {
        Acknowledge,
        Retry,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Completion {
        pub lease_id: Uuid,
        pub outcome: CompletionOutcome,
    }
}

pub mod routing;

pub mod checkout;

pub mod risk;
