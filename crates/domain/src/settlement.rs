//! Immutable split calculation and settlement accounting contract. No money movement.
use crate::{ledger::AuditStamp, valid_idempotency_key, Currency, MinorUnits, Money};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;
pub const JOURNAL_SOURCE: &str = "kepler.settlement.v1";
pub const MAX_COMPONENTS: usize = 32;
pub const MAX_BATCH_LINES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    Supplier,
    OperatorCommission,
    ProcessorFee,
    PlatformMargin,
    RefundReserve,
}
impl ComponentKind {
    pub const fn payable(self) -> bool {
        matches!(
            self,
            Self::Supplier | Self::OperatorCommission | Self::ProcessorFee
        )
    }
    pub const fn code(self) -> &'static str {
        match self {
            Self::Supplier => "supplier",
            Self::OperatorCommission => "operator_commission",
            Self::ProcessorFee => "processor_fee",
            Self::PlatformMargin => "platform_margin",
            Self::RefundReserve => "refund_reserve",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    Fixed { amount_minor: MinorUnits },
    Percentage { bps: u16 },
    Remainder {},
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentInput {
    pub id: Uuid,
    /// External package component or contract reference, not a new booking.
    pub reference_id: Uuid,
    pub kind: ComponentKind,
    pub partner_id: Option<Uuid>,
    pub payable_account_id: Uuid,
    pub due_at: Option<DateTime<Utc>>,
    pub rule: Rule,
}
impl ComponentInput {
    pub fn validate(&self) -> bool {
        !self.id.is_nil()
            && !self.reference_id.is_nil()
            && !self.payable_account_id.is_nil()
            && self.partner_id.is_none_or(|v| !v.is_nil())
            && (self.kind.payable() == self.partner_id.is_some())
            && (self.kind.payable() == self.due_at.is_some())
            && self
                .due_at
                .is_none_or(|v| v.timestamp_subsec_nanos().is_multiple_of(1000))
            && match self.rule {
                Rule::Fixed { .. } => true,
                Rule::Percentage { bps } => bps <= 10000,
                Rule::Remainder {} => !self.kind.payable(),
            }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePlan {
    pub collection_account_id: Uuid,
    pub components: Vec<ComponentInput>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub definition: ComponentInput,
    pub initial_budget_minor: MinorUnits,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SettlementError {
    #[error("split or amount is invalid")]
    Invalid,
    #[error("amount or obligation limit exceeded")]
    Limit,
}
fn minor(n: i128) -> Result<MinorUnits, SettlementError> {
    MinorUnits::new(i64::try_from(n).map_err(|_| SettlementError::Limit)?)
        .map_err(|_| SettlementError::Invalid)
}
impl CreatePlan {
    pub fn calculate(&self, total: MinorUnits) -> Result<Vec<Component>, SettlementError> {
        if self.collection_account_id.is_nil()
            || total.get() == 0
            || !(2..=MAX_COMPONENTS).contains(&self.components.len())
        {
            return Err(SettlementError::Invalid);
        }
        let mut ids = HashSet::new();
        let mut accounts = HashSet::new();
        let mut out = Vec::new();
        let mut sum = 0i128;
        let mut residual = None;
        let mut sorted = self.components.clone();
        sorted.sort_unstable_by_key(|v| v.id);
        for c in sorted {
            if !c.validate()
                || !ids.insert(c.id)
                || !accounts.insert(c.payable_account_id)
                || c.payable_account_id == self.collection_account_id
            {
                return Err(SettlementError::Invalid);
            }
            let amount = match c.rule {
                Rule::Fixed { amount_minor } => i128::from(amount_minor.get()),
                Rule::Percentage { bps } => i128::from(total.get()) * i128::from(bps) / 10000,
                Rule::Remainder {} => {
                    if residual.replace(out.len()).is_some() {
                        return Err(SettlementError::Invalid);
                    }
                    0
                }
            };
            sum += amount;
            out.push(Component {
                definition: c,
                initial_budget_minor: minor(amount)?,
            });
        }
        let total = i128::from(total.get());
        if sum > total {
            return Err(SettlementError::Limit);
        }
        if let Some(i) = residual {
            out[i].initial_budget_minor = minor(total - sum)?;
        } else if sum != total {
            return Err(SettlementError::Invalid);
        }
        Ok(out)
    }
    pub fn canonical(&self) -> Self {
        let mut x = self.clone();
        x.components.sort_unstable_by_key(|v| v.id);
        x
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub id: Uuid,
    pub intent_id: Uuid,
    pub booking_id: Uuid,
    pub money: Money,
    pub collection_account_id: Uuid,
    pub components: Vec<Component>,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub component_id: Uuid,
    pub budget_minor: MinorUnits,
    /// Cumulative captured allocation including later reclassifications, never available bank cash.
    pub accrued_minor: MinorUnits,
    pub reserved_minor: MinorUnits,
    pub paid_minor: MinorUnits,
    #[serde(default = "zero", skip_serializing_if = "is_zero")]
    pub refund_reserved_minor: MinorUnits,
    #[serde(default = "zero", skip_serializing_if = "is_zero")]
    pub returned_liability_minor: MinorUnits,
    pub eligible: bool,
}
fn zero() -> MinorUnits {
    MinorUnits::new(0).expect("zero")
}
fn is_zero(v: &MinorUnits) -> bool {
    v.get() == 0
}
impl Position {
    pub fn outstanding(&self) -> Result<i64, SettlementError> {
        self.budget_minor
            .get()
            .checked_sub(self.accrued_minor.get())
            .filter(|n| *n >= 0)
            .ok_or(SettlementError::Invalid)
    }
    pub fn free(&self) -> Result<i64, SettlementError> {
        self.accrued_minor
            .get()
            .checked_sub(self.paid_minor.get())
            .and_then(|x| x.checked_sub(self.reserved_minor.get()))
            .and_then(|x| x.checked_sub(self.refund_reserved_minor.get()))
            .and_then(|x| x.checked_sub(self.returned_liability_minor.get()))
            .filter(|n| *n >= 0)
            .ok_or(SettlementError::Invalid)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanView {
    pub plan: Plan,
    pub positions: Vec<Position>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    pub component_id: Uuid,
    pub amount_minor: MinorUnits,
}
/// Allocate each incoming capture across *remaining* budgets with largest fractional
/// remainder, UUID tie-break. Unlike cumulative Hamilton rounding, past allocations
/// are never reduced. Exact result sums to the capture and cannot exceed any budget.
pub fn allocate(
    capture: MinorUnits,
    positions: &[Position],
) -> Result<Vec<Share>, SettlementError> {
    if capture.get() == 0 || positions.is_empty() || positions.len() > MAX_COMPONENTS {
        return Err(SettlementError::Invalid);
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut total = 0i128;
    for p in positions {
        if p.component_id.is_nil() || !seen.insert(p.component_id) {
            return Err(SettlementError::Invalid);
        }
        let remaining = i128::from(p.outstanding()?);
        total += remaining;
        rows.push((p.component_id, remaining, 0i128, 0i128));
    }
    let amount = i128::from(capture.get());
    if amount > total {
        return Err(SettlementError::Limit);
    }
    let mut assigned = 0i128;
    for r in &mut rows {
        let n = amount * r.1;
        r.2 = n / total;
        r.3 = n % total;
        assigned += r.2;
    }
    rows.sort_unstable_by(|a, b| b.3.cmp(&a.3).then(a.0.cmp(&b.0)));
    for r in rows
        .iter_mut()
        .take(usize::try_from(amount - assigned).map_err(|_| SettlementError::Limit)?)
    {
        r.2 += 1;
    }
    if rows.iter().any(|r| r.2 > r.1) {
        return Err(SettlementError::Limit);
    }
    rows.sort_unstable_by_key(|r| r.0);
    rows.into_iter()
        .filter(|r| r.2 > 0)
        .map(|r| {
            Ok(Share {
                component_id: r.0,
                amount_minor: minor(r.2)?,
            })
        })
        .collect()
}
fn capture_required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

/// Capture accounting state, never a bank balance or permission to dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureAllocation {
    /// Locally confirmed capture tied to a registered claim, not yet posted.
    Unallocated,
    /// Exactly one immutable funding record and journal already exist.
    Allocated,
    /// Historical/local evidence without a verified registered dispatch association.
    Unregistered,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureEvidence {
    pub capture_event_id: Uuid,
    pub operation_id: Uuid,
    pub sequence: i64,
    pub observed_at: DateTime<Utc>,
    pub money: Money,
    pub allocation: CaptureAllocation,
    #[serde(deserialize_with = "capture_required_option")]
    pub funding_id: Option<Uuid>,
    #[serde(deserialize_with = "capture_required_option")]
    pub journal_id: Option<Uuid>,
}
impl CaptureEvidence {
    pub fn valid(&self) -> bool {
        !self.capture_event_id.is_nil()
            && !self.operation_id.is_nil()
            && self.sequence > 0
            && self.money.amount_minor.get() > 0
            && match self.allocation {
                CaptureAllocation::Allocated => {
                    self.funding_id.is_some_and(|v| !v.is_nil())
                        && self.journal_id.is_some_and(|v| !v.is_nil())
                }
                _ => self.funding_id.is_none() && self.journal_id.is_none(),
            }
    }
}
/// Stable sequence cursor, including already-allocated events. A page is a
/// point-in-time read, not a reservation or authorization for journal creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureEvidencePage {
    pub plan_id: Uuid,
    pub intent_id: Uuid,
    pub currency: Currency,
    pub entries: Vec<CaptureEvidence>,
    #[serde(deserialize_with = "capture_required_option")]
    pub next_after: Option<i64>,
}
impl CaptureEvidencePage {
    pub fn valid(&self, plan_id: Uuid, after: i64, limit: u32) -> bool {
        if plan_id.is_nil()
            || self.plan_id != plan_id
            || self.intent_id.is_nil()
            || after < 0
            || !(1..=100).contains(&limit)
            || self.entries.len() > limit as usize
        {
            return false;
        }
        let mut last = after;
        let mut ids = HashSet::new();
        let mut operations = HashSet::new();
        for e in &self.entries {
            if !e.valid()
                || e.money.currency != self.currency
                || e.sequence <= last
                || !ids.insert(e.capture_event_id)
                || !operations.insert(e.operation_id)
            {
                return false;
            }
            last = e.sequence;
        }
        match self.next_after {
            Some(v) => self.entries.len() == limit as usize && v == last && v > after,
            None => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FundingRequest {
    pub capture_event_id: Uuid,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Funding {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub capture_event_id: Uuid,
    pub money: Money,
    pub shares: Vec<Share>,
    pub journal_id: Uuid,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdjustmentRequest {
    pub from_component_id: Uuid,
    pub to_component_id: Uuid,
    pub amount_minor: MinorUnits,
    pub evidence_ref: String,
}
impl AdjustmentRequest {
    pub fn validate(&self) -> bool {
        !self.from_component_id.is_nil()
            && !self.to_component_id.is_nil()
            && self.from_component_id != self.to_component_id
            && self.amount_minor.get() > 0
            && valid_idempotency_key(&self.evidence_ref)
    }
}
/// Prefer moving unfunded budget; if insufficient, reclassify only accrued unpaid/unreserved liability.
pub fn moved_accrued(
    req: &AdjustmentRequest,
    from: &Position,
) -> Result<MinorUnits, SettlementError> {
    if !req.validate()
        || req.from_component_id != from.component_id
        || req.amount_minor > from.budget_minor
    {
        return Err(SettlementError::Invalid);
    }
    let funded = (req.amount_minor.get() - from.outstanding()?).max(0);
    if funded > from.free()? {
        return Err(SettlementError::Limit);
    }
    minor(i128::from(funded))
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adjustment {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub request: AdjustmentRequest,
    pub moved_accrued_minor: MinorUnits,
    pub journal_id: Option<Uuid>,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequest {
    pub component_id: Uuid,
    pub eligible: bool,
    pub evidence_ref: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub request: ReleaseRequest,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchLine {
    pub plan_id: Uuid,
    pub component_id: Uuid,
    pub amount_minor: MinorUnits,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchRequest {
    pub partner_id: Uuid,
    pub currency: Currency,
    pub disbursement_account_id: Uuid,
    pub lines: Vec<BatchLine>,
}
impl BatchRequest {
    pub fn total(&self) -> Result<MinorUnits, SettlementError> {
        if self.partner_id.is_nil()
            || self.disbursement_account_id.is_nil()
            || !(1..=MAX_BATCH_LINES).contains(&self.lines.len())
        {
            return Err(SettlementError::Invalid);
        }
        let mut seen = HashSet::new();
        let mut sum = 0i128;
        for l in &self.lines {
            if l.plan_id.is_nil()
                || l.component_id.is_nil()
                || l.amount_minor.get() == 0
                || !seen.insert((l.plan_id, l.component_id))
            {
                return Err(SettlementError::Invalid);
            }
            sum += i128::from(l.amount_minor.get());
        }
        minor(sum)
    }
    pub fn canonical(&self) -> Self {
        let mut x = self.clone();
        x.lines
            .sort_unstable_by_key(|l| (l.plan_id, l.component_id));
        x
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub id: Uuid,
    pub request: BatchRequest,
    pub money: Money,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Prepared,
    Approved,
    Unknown,
    Settled,
    Canceled,
}
impl BatchStatus {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Approved => "approved",
            Self::Unknown => "unknown",
            Self::Settled => "settled",
            Self::Canceled => "canceled",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BatchCommand {
    Approve {
        evidence_ref: String,
    },
    MarkUnknown {
        evidence_ref: String,
    },
    CancelUnexecuted {
        evidence_ref: String,
    },
    Confirm {
        evidence_source: String,
        evidence_ref: String,
        actual: Money,
        occurred_at: DateTime<Utc>,
    },
}
impl BatchCommand {
    pub fn next(&self, status: BatchStatus) -> Result<BatchStatus, SettlementError> {
        let (reference, next) = match self {
            Self::Approve { evidence_ref } if status == BatchStatus::Prepared => {
                (evidence_ref, BatchStatus::Approved)
            }
            Self::MarkUnknown { evidence_ref } if status == BatchStatus::Approved => {
                (evidence_ref, BatchStatus::Unknown)
            }
            Self::CancelUnexecuted { evidence_ref }
                if matches!(
                    status,
                    BatchStatus::Prepared | BatchStatus::Approved | BatchStatus::Unknown
                ) =>
            {
                (evidence_ref, BatchStatus::Canceled)
            }
            Self::Confirm {
                evidence_ref,
                evidence_source,
                actual,
                occurred_at,
            } if matches!(status, BatchStatus::Approved | BatchStatus::Unknown)
                && valid_idempotency_key(evidence_source)
                && evidence_source.len() <= 64
                && actual.amount_minor.get() > 0
                && occurred_at.timestamp_subsec_nanos().is_multiple_of(1000) =>
            {
                (evidence_ref, BatchStatus::Settled)
            }
            _ => return Err(SettlementError::Invalid),
        };
        if !valid_idempotency_key(reference) {
            return Err(SettlementError::Invalid);
        }
        Ok(next)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchEvent {
    pub id: Uuid,
    pub batch_id: Uuid,
    pub revision: i64,
    pub command: BatchCommand,
    pub status: BatchStatus,
    pub journal_id: Option<Uuid>,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchView {
    pub batch: Batch,
    pub status: BatchStatus,
    pub events: Vec<BatchEvent>,
}
#[cfg(test)]
mod capture_evidence_tests {
    use super::*;
    #[test]
    fn pagination_and_accounting_identity_are_strict() {
        let plan = Uuid::new_v4();
        let entry = CaptureEvidence {
            capture_event_id: Uuid::new_v4(),
            operation_id: Uuid::new_v4(),
            sequence: 4,
            observed_at: Utc::now(),
            money: Money {
                currency: Currency::Usd,
                amount_minor: MinorUnits::new(2000).unwrap(),
            },
            allocation: CaptureAllocation::Unallocated,
            funding_id: None,
            journal_id: None,
        };
        let mut page = CaptureEvidencePage {
            plan_id: plan,
            intent_id: Uuid::new_v4(),
            currency: Currency::Usd,
            entries: vec![entry.clone()],
            next_after: Some(4),
        };
        assert!(page.valid(plan, 0, 1));
        assert!(!page.valid(plan, 4, 1));
        assert!(!page.valid(Uuid::new_v4(), 0, 1));
        assert!(!page.valid(plan, 0, 2));
        page.next_after = None;
        page.entries[0].allocation = CaptureAllocation::Allocated;
        assert!(!page.valid(plan, 0, 1));
        page.entries[0].funding_id = Some(Uuid::new_v4());
        page.entries[0].journal_id = Some(Uuid::new_v4());
        assert!(page.valid(plan, 0, 1));
        page.entries[0].allocation = CaptureAllocation::Unregistered;
        assert!(!page.valid(plan, 0, 1));
        page.entries = vec![entry.clone(), entry];
        assert!(!page.valid(plan, 0, 2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    fn pos(n: i64) -> Position {
        Position {
            component_id: Uuid::new_v4(),
            budget_minor: MinorUnits::new(n).unwrap(),
            accrued_minor: MinorUnits::new(0).unwrap(),
            reserved_minor: MinorUnits::new(0).unwrap(),
            paid_minor: MinorUnits::new(0).unwrap(),
            refund_reserved_minor: zero(),
            returned_liability_minor: zero(),
            eligible: false,
        }
    }
    #[test]
    fn commission_rounding_and_partial_reallocation() {
        let c = |rule, kind| ComponentInput {
            id: Uuid::new_v4(),
            reference_id: Uuid::new_v4(),
            kind,
            partner_id: if kind.payable() {
                Some(Uuid::new_v4())
            } else {
                None
            },
            payable_account_id: Uuid::new_v4(),
            due_at: if kind.payable() {
                Some(DateTime::from_timestamp(1, 0).unwrap())
            } else {
                None
            },
            rule,
        };
        let plan = CreatePlan {
            collection_account_id: Uuid::new_v4(),
            components: vec![
                c(
                    Rule::Fixed {
                        amount_minor: MinorUnits::new(70).unwrap(),
                    },
                    ComponentKind::Supplier,
                ),
                c(
                    Rule::Percentage { bps: 1234 },
                    ComponentKind::OperatorCommission,
                ),
                c(Rule::Remainder {}, ComponentKind::PlatformMargin),
            ],
        };
        let result = plan.calculate(MinorUnits::new(101).unwrap()).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|v| v.initial_budget_minor.get())
                .sum::<i64>(),
            101
        );
        assert_eq!(
            result
                .iter()
                .find(|v| v.definition.kind == ComponentKind::OperatorCommission)
                .unwrap()
                .initial_budget_minor
                .get(),
            12
        );
        let mut p = pos(100);
        p.accrued_minor = MinorUnits::new(60).unwrap();
        p.reserved_minor = MinorUnits::new(30).unwrap();
        let mut req = AdjustmentRequest {
            from_component_id: p.component_id,
            to_component_id: Uuid::new_v4(),
            amount_minor: MinorUnits::new(50).unwrap(),
            evidence_ref: "fixture".into(),
        };
        assert_eq!(moved_accrued(&req, &p).unwrap().get(), 10);
        req.amount_minor = MinorUnits::new(71).unwrap();
        assert!(moved_accrued(&req, &p).is_err());
    }
    #[test]
    fn unknown_never_releases_or_reapproves_implicitly() {
        let c = BatchCommand::Approve {
            evidence_ref: "a".into(),
        };
        assert_eq!(
            c.next(BatchStatus::Prepared).unwrap(),
            BatchStatus::Approved
        );
        assert!(c.next(BatchStatus::Unknown).is_err());
        assert!(BatchCommand::MarkUnknown {
            evidence_ref: "u".into()
        }
        .next(BatchStatus::Prepared)
        .is_err());
        assert!(BatchCommand::CancelUnexecuted {
            evidence_ref: "".into()
        }
        .next(BatchStatus::Unknown)
        .is_err());
    }
    #[test]
    fn percentage_at_i64_boundary_floors_exactly() {
        let component = |kind, rule| ComponentInput {
            id: Uuid::new_v4(),
            reference_id: Uuid::new_v4(),
            kind,
            partner_id: None,
            payable_account_id: Uuid::new_v4(),
            due_at: None,
            rule,
        };
        let input = CreatePlan {
            collection_account_id: Uuid::new_v4(),
            components: vec![
                component(
                    ComponentKind::PlatformMargin,
                    Rule::Percentage { bps: 9999 },
                ),
                component(ComponentKind::RefundReserve, Rule::Remainder {}),
            ],
        };
        let values = input.calculate(MinorUnits::new(i64::MAX).unwrap()).unwrap();
        let v = values
            .iter()
            .find(|c| c.definition.kind == ComponentKind::PlatformMargin)
            .unwrap();
        assert_eq!(
            i128::from(v.initial_budget_minor.get()),
            i128::from(i64::MAX) * 9999 / 10000
        );
        assert_eq!(
            values
                .iter()
                .map(|c| i128::from(c.initial_budget_minor.get()))
                .sum::<i128>(),
            i128::from(i64::MAX)
        );
    }
    #[test]
    fn allocation_at_i64_boundary_is_exact_and_order_independent() {
        let mut p = vec![pos(i64::MAX - 1), pos(1), pos(0)];
        let amount = MinorUnits::new(i64::MAX - 1).unwrap();
        let first = allocate(amount, &p).unwrap();
        p.reverse();
        assert_eq!(first, allocate(amount, &p).unwrap());
        assert_eq!(
            first
                .iter()
                .map(|x| i128::from(x.amount_minor.get()))
                .sum::<i128>(),
            i128::from(i64::MAX - 1)
        );
        assert!(allocate(MinorUnits::new(i64::MAX).unwrap(), &[pos(i64::MAX - 1)]).is_err());
    }
    proptest! {
        #[test]
        fn splits_conserve_and_never_reduce(a in 1i64..100000,b in 1i64..100000,c in 1i64..100000,f in 1i64..100000){
            let mut p=vec![pos(a),pos(b),pos(c)];let total=a+b+c;let first=f.min(total);
            let shares=allocate(MinorUnits::new(first).unwrap(),&p).unwrap();
            prop_assert_eq!(shares.iter().map(|s|s.amount_minor.get()).sum::<i64>(),first);
            for s in shares{let pos=p.iter_mut().find(|x|x.component_id==s.component_id).unwrap();pos.accrued_minor=s.amount_minor;prop_assert!(pos.accrued_minor<=pos.budget_minor);}
            if total>first{let rest=allocate(MinorUnits::new(total-first).unwrap(),&p).unwrap();for s in rest{let pos=p.iter_mut().find(|x|x.component_id==s.component_id).unwrap();pos.accrued_minor=pos.accrued_minor.checked_add(s.amount_minor).unwrap();}}
            prop_assert!(p.iter().all(|x|x.accrued_minor==x.budget_minor));
        }
    }
}
