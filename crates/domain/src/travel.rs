//! Financial schedule and immutable references to travel components owned by kepler-backend.
use crate::{
    ledger::AuditStamp,
    settlement::{ComponentInput, ComponentKind, CreatePlan, Rule, Share},
    valid_idempotency_key, MinorUnits, Money,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

pub const MAX_INSTALLMENTS: usize = 16;
pub const MAX_COMPONENTS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TravelKind {
    Individual,
    Family,
    Group,
    Corporate,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    Flight,
    Hotel,
    Visa,
    Transfer,
    Insurance,
    Esim,
    Guide,
    Other,
    OperatorCommission,
    ProcessorFee,
    PlatformMargin,
    RefundReserve,
}
impl ServiceKind {
    pub fn settlement_kind(self) -> ComponentKind {
        match self {
            Self::OperatorCommission => ComponentKind::OperatorCommission,
            Self::ProcessorFee => ComponentKind::ProcessorFee,
            Self::PlatformMargin => ComponentKind::PlatformMargin,
            Self::RefundReserve => ComponentKind::RefundReserve,
            _ => ComponentKind::Supplier,
        }
    }
    pub fn is_service(self) -> bool {
        self.settlement_kind() == ComponentKind::Supplier
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallmentKind {
    Full,
    Deposit,
    Installment,
    Final,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TravelComponent {
    /// Fixed contractual budget and dedicated ledger mapping. reference_id identifies the
    /// opaque package component by UUID (mapped by backend when its IDs are text).
    pub definition: ComponentInput,
    pub service_kind: ServiceKind,
    pub external_ref: String,
    /// Service quantity (e.g. room nights). Never used to multiply a price.
    pub service_units: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installment {
    pub id: Uuid,
    pub kind: InstallmentKind,
    pub due_at: DateTime<Utc>,
    pub shares: Vec<Share>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTravel {
    pub booking_id: Uuid,
    pub booking_ref: String,
    pub journey_id: Option<String>,
    pub package_id: String,
    pub agency_id: Option<String>,
    pub group_id: Option<String>,
    pub corporate_id: Option<String>,
    pub invoice_ref: Option<String>,
    pub price_ref: String,
    pub kind: TravelKind,
    pub traveler_count: u32,
    pub money: Money,
    pub collection_account_id: Uuid,
    pub components: Vec<TravelComponent>,
    pub installments: Vec<Installment>,
}
fn ref_ok(s: &str) -> bool {
    valid_idempotency_key(s)
}
fn precision(t: DateTime<Utc>) -> bool {
    t.timestamp_subsec_nanos().is_multiple_of(1000)
}
impl CreateTravel {
    pub fn validate(&self) -> bool {
        if self.booking_id.is_nil()
            || !ref_ok(&self.booking_ref)
            || !ref_ok(&self.package_id)
            || !ref_ok(&self.price_ref)
            || [
                &self.journey_id,
                &self.agency_id,
                &self.group_id,
                &self.corporate_id,
                &self.invoice_ref,
            ]
            .iter()
            .any(|r| r.as_ref().is_some_and(|s| !ref_ok(s)))
            || !(1..=10000).contains(&self.traveler_count)
            || (self.kind == TravelKind::Individual && self.traveler_count != 1)
            || (matches!(self.kind, TravelKind::Family | TravelKind::Group)
                && self.traveler_count < 2)
            || (self.kind == TravelKind::Group && self.group_id.is_none())
            || (self.kind == TravelKind::Corporate
                && (self.corporate_id.is_none() || self.invoice_ref.is_none()))
            || self.money.amount_minor.get() == 0
            || !(2..=MAX_COMPONENTS).contains(&self.components.len())
            || !(1..=MAX_INSTALLMENTS).contains(&self.installments.len())
        {
            return false;
        }
        let mut budgets = BTreeMap::new();
        let mut refs = HashSet::new();
        let mut external_refs = HashSet::new();
        let mut has_service = false;
        for c in &self.components {
            let Rule::Fixed { amount_minor } = c.definition.rule else {
                return false;
            };
            if !ref_ok(&c.external_ref)
                || !refs.insert(c.definition.reference_id)
                || !external_refs.insert(&c.external_ref)
                || c.service_kind.settlement_kind() != c.definition.kind
                || (c.service_kind.is_service() && !(1..=1000000).contains(&c.service_units))
                || (!c.service_kind.is_service() && c.service_units != 0)
            {
                return false;
            }
            has_service |= c.service_kind.is_service() && amount_minor.get() > 0;
            if budgets
                .insert(c.definition.id, i128::from(amount_minor.get()))
                .is_some()
            {
                return false;
            }
        }
        if !has_service
            || (CreatePlan {
                collection_account_id: self.collection_account_id,
                components: self
                    .components
                    .iter()
                    .map(|c| c.definition.clone())
                    .collect(),
            })
            .calculate(self.money.amount_minor)
            .is_err()
        {
            return false;
        }
        let mut seen = HashSet::new();
        let mut ordered = self.installments.clone();
        ordered.sort_by_key(|i| (i.due_at, i.id));
        for (idx, i) in ordered.iter().enumerate() {
            let shape = if ordered.len() == 1 {
                i.kind == InstallmentKind::Full
            } else if idx == 0 {
                i.kind == InstallmentKind::Deposit
            } else if idx + 1 == ordered.len() {
                i.kind == InstallmentKind::Final
            } else {
                i.kind == InstallmentKind::Installment
            };
            if !shape
                || i.id.is_nil()
                || !seen.insert(i.id)
                || !precision(i.due_at)
                || (idx > 0 && i.due_at <= ordered[idx - 1].due_at)
                || i.shares.is_empty()
                || i.shares.len() > MAX_COMPONENTS
            {
                return false;
            }
            let mut components = HashSet::new();
            for s in &i.shares {
                if s.amount_minor.get() == 0 || !components.insert(s.component_id) {
                    return false;
                }
                let Some(v) = budgets.get_mut(&s.component_id) else {
                    return false;
                };
                *v -= i128::from(s.amount_minor.get());
                if *v < 0 {
                    return false;
                }
            }
        }
        budgets.values().all(|n| *n == 0)
    }
    pub fn canonical(&self) -> Self {
        let mut x = self.clone();
        x.components.sort_by_key(|c| c.definition.id);
        for i in &mut x.installments {
            i.shares.sort_by_key(|s| s.component_id);
        }
        x.installments.sort_by_key(|i| (i.due_at, i.id));
        x
    }
    pub fn plan(&self, shares: &[Share]) -> Option<CreatePlan> {
        if shares.len() != self.components.len() {
            return None;
        }
        let mut amounts = BTreeMap::new();
        for s in shares {
            if amounts.insert(s.component_id, s.amount_minor).is_some() {
                return None;
            }
        }
        let mut components = Vec::new();
        for c in &self.components {
            let mut d = c.definition.clone();
            let amount_minor = amounts.remove(&d.id)?;
            d.rule = Rule::Fixed { amount_minor };
            components.push(d);
        }
        Some(
            CreatePlan {
                collection_account_id: self.collection_account_id,
                components,
            }
            .canonical(),
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TravelContract {
    pub id: Uuid,
    pub request: CreateTravel,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueRequest {
    pub installment_id: Uuid,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TravelAttempt {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub installment_id: Uuid,
    pub intent_id: Uuid,
    pub money: Money,
    pub shares: Vec<Share>,
    pub settlement_plan: CreatePlan,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReductionRequest {
    pub installment_id: Uuid,
    pub component_id: Uuid,
    pub amount_minor: MinorUnits,
    pub evidence_ref: String,
}
impl ReductionRequest {
    pub fn validate(&self) -> bool {
        !self.installment_id.is_nil()
            && !self.component_id.is_nil()
            && self.amount_minor.get() > 0
            && ref_ok(&self.evidence_ref)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reduction {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub request: ReductionRequest,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceReportRequest {
    pub component_id: Uuid,
    pub fulfilled_units: u32,
    pub canceled_units: u32,
    pub evidence_ref: String,
}
impl ServiceReportRequest {
    pub fn validate(&self) -> bool {
        !self.component_id.is_nil() && ref_ok(&self.evidence_ref)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceReport {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub request: ServiceReportRequest,
    pub revision: i64,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentPosition {
    pub installment_id: Uuid,
    pub component_id: Uuid,
    pub original_minor: MinorUnits,
    pub reduced_minor: MinorUnits,
    pub captured_allocated_minor: MinorUnits,
    #[serde(default = "zero", skip_serializing_if = "is_zero")]
    pub refunded_minor: MinorUnits,
    pub due_minor: MinorUnits,
    pub credit_required_minor: MinorUnits,
}
fn zero() -> MinorUnits {
    MinorUnits::new(0).expect("zero")
}
fn is_zero(v: &MinorUnits) -> bool {
    v.get() == 0
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallmentPosition {
    pub installment_id: Uuid,
    pub confirmed_captured_minor: MinorUnits,
    pub unallocated_minor: MinorUnits,
    pub active_intent_id: Option<Uuid>,
    pub overdue: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TravelView {
    pub contract: TravelContract,
    pub positions: Vec<ComponentPosition>,
    pub installments: Vec<InstallmentPosition>,
    pub service_reports: Vec<ServiceReport>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "record", rename_all = "snake_case")]
pub enum TravelEvent {
    Attempt(TravelAttempt),
    Reduction(Reduction),
    ServiceReport(ServiceReport),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Currency;
    use proptest::prelude::*;

    fn amount(n: i64) -> MinorUnits {
        MinorUnits::new(n).unwrap()
    }
    fn contract(a: i64, b: i64) -> CreateTravel {
        let due = DateTime::from_timestamp(2_000_000_000, 0).unwrap();
        let component = |kind: ServiceKind, n: i64, ext: &str| TravelComponent {
            definition: ComponentInput {
                id: Uuid::new_v4(),
                reference_id: Uuid::new_v4(),
                kind: kind.settlement_kind(),
                partner_id: kind.is_service().then(Uuid::new_v4),
                payable_account_id: Uuid::new_v4(),
                due_at: kind.is_service().then_some(due),
                rule: Rule::Fixed {
                    amount_minor: amount(n),
                },
            },
            service_kind: kind,
            external_ref: ext.into(),
            service_units: u32::from(kind.is_service()),
        };
        let components = vec![
            component(ServiceKind::Hotel, a, "hotel"),
            component(ServiceKind::PlatformMargin, b, "margin"),
        ];
        let installments = vec![
            Installment {
                id: Uuid::new_v4(),
                kind: InstallmentKind::Deposit,
                due_at: due,
                shares: vec![Share {
                    component_id: components[0].definition.id,
                    amount_minor: amount(a),
                }],
            },
            Installment {
                id: Uuid::new_v4(),
                kind: InstallmentKind::Final,
                due_at: due + chrono::Duration::days(1),
                shares: vec![Share {
                    component_id: components[1].definition.id,
                    amount_minor: amount(b),
                }],
            },
        ];
        CreateTravel {
            booking_id: Uuid::new_v4(),
            booking_ref: "booking".into(),
            journey_id: None,
            package_id: "package".into(),
            agency_id: None,
            group_id: None,
            corporate_id: None,
            invoice_ref: None,
            price_ref: "quote".into(),
            kind: TravelKind::Individual,
            traveler_count: 1,
            money: Money {
                currency: Currency::Usd,
                amount_minor: amount(a + b),
            },
            collection_account_id: Uuid::new_v4(),
            components,
            installments,
        }
    }
    proptest! {
        #[test]
        fn exact_schedule_and_frozen_split(a in 1i64..i64::MAX/2,b in 1i64..i64::MAX/2){
            let c=contract(a,b);
            prop_assert!(c.validate());
            let mut reversed=c.clone();
            reversed.components.reverse();
            reversed.installments.reverse();
            prop_assert_eq!(c.canonical(),reversed.canonical());
            let mut shares=vec![Share{component_id:c.components[0].definition.id,amount_minor:amount(a)},Share{component_id:c.components[1].definition.id,amount_minor:amount(0)}];
            let plan=c.plan(&shares).unwrap();
            prop_assert!(plan.calculate(amount(a)).is_ok());
            shares[0].amount_minor=amount(a-1);
            prop_assert!(c.plan(&shares).unwrap().calculate(amount(a)).is_err());
            let mut invalid=c;
            invalid.installments[1].shares[0].amount_minor=amount(b+1);
            prop_assert!(!invalid.validate());
        }
    }
    #[test]
    fn booking_kinds_and_precision_and_exact_boundary() {
        let mut c = contract(i64::MAX - 1, 1);
        assert!(c.validate());
        c.kind = TravelKind::Family;
        assert!(!c.validate());
        c.traveler_count = 3;
        assert!(c.validate());
        c.kind = TravelKind::Group;
        assert!(!c.validate());
        c.group_id = Some("group".into());
        assert!(c.validate());
        c.kind = TravelKind::Corporate;
        assert!(!c.validate());
        c.corporate_id = Some("corp".into());
        c.invoice_ref = Some("invoice".into());
        assert!(c.validate());
        c.installments[1].due_at = c.installments[0].due_at;
        assert!(!c.validate());
    }
}
