//! Refund and dispute cases are distinct from the immutable capture lifecycle.
use crate::{
    ledger::AuditStamp, settlement::Share, valid_idempotency_key, MinorUnits, Money, Role,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;
pub const JOURNAL_SOURCE: &str = "kepler.returns.v1";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseKind {
    Refund,
    Dispute,
}
impl CaseKind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Refund => "refund",
            Self::Dispute => "dispute",
        }
    }
    pub const fn initial(self) -> Status {
        match self {
            Self::Refund => Status::Requested,
            Self::Dispute => Status::Opened,
        }
    }
    pub const fn create_role(self) -> Role {
        match self {
            Self::Refund => Role::RefundOperator,
            Self::Dispute => Role::RefundRecorder,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Requested,
    Approved,
    Claimed,
    Unknown,
    Pending,
    Succeeded,
    Failed,
    Canceled,
    Opened,
    Debited,
    Lost,
    Won,
    Recovered,
}
impl Status {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Approved => "approved",
            Self::Claimed => "claimed",
            Self::Unknown => "unknown",
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Opened => "opened",
            Self::Debited => "debited",
            Self::Lost => "lost",
            Self::Won => "won",
            Self::Recovered => "recovered",
        }
    }
    pub const fn held(self) -> bool {
        matches!(
            self,
            Self::Requested
                | Self::Approved
                | Self::Claimed
                | Self::Unknown
                | Self::Pending
                | Self::Opened
        )
    }
    pub const fn debited(self) -> bool {
        matches!(self, Self::Succeeded | Self::Debited | Self::Lost)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalEvidence {
    pub route_id: Uuid,
    pub payment_ref: String,
    pub external_ref: String,
    pub evidence_ref: String,
    pub money: Money,
    pub observed_at: DateTime<Utc>,
}
impl ExternalEvidence {
    pub fn validate(&self) -> bool {
        !self.route_id.is_nil()
            && self.money.amount_minor.get() > 0
            && [&self.payment_ref, &self.external_ref, &self.evidence_ref]
                .iter()
                .all(|s| valid_idempotency_key(s))
            && self
                .observed_at
                .timestamp_subsec_nanos()
                .is_multiple_of(1000)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateCase {
    pub intent_id: Uuid,
    pub money: Money,
    pub shares: Vec<Share>,
    pub loss_account_id: Option<Uuid>,
    pub reason_ref: String,
    /// Required only when opening a provider dispute; not accepted for refund preparation.
    pub opening_evidence: Option<ExternalEvidence>,
}
impl CreateCase {
    pub fn validate(&self, kind: CaseKind) -> bool {
        let mut seen = HashSet::new();
        !self.intent_id.is_nil()
            && self.money.amount_minor.get() > 0
            && self.loss_account_id.is_none_or(|x| !x.is_nil())
            && valid_idempotency_key(&self.reason_ref)
            && (1..=32).contains(&self.shares.len())
            && self.shares.iter().all(|x| {
                !x.component_id.is_nil() && x.amount_minor.get() > 0 && seen.insert(x.component_id)
            })
            && self
                .shares
                .iter()
                .map(|x| i128::from(x.amount_minor.get()))
                .sum::<i128>()
                == i128::from(self.money.amount_minor.get())
            && match (kind, &self.opening_evidence) {
                (CaseKind::Refund, None) => true,
                (CaseKind::Dispute, Some(e)) => e.validate() && e.money == self.money,
                _ => false,
            }
    }
    pub fn canonical(&self) -> Self {
        let mut x = self.clone();
        x.shares.sort_by_key(|s| s.component_id);
        x
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub component_id: Uuid,
    pub amount_minor: MinorUnits,
    pub liability_minor: MinorUnits,
    pub loss_minor: MinorUnits,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: Uuid,
    pub kind: CaseKind,
    pub request: CreateCase,
    pub plan_id: Uuid,
    pub route_id: Uuid,
    pub payment_ref: String,
    pub allocations: Vec<Allocation>,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Approve,
    Claim,
    Cancel,
    MarkUnknown,
    Pending { evidence: ExternalEvidence },
    Succeed { evidence: ExternalEvidence },
    Fail { evidence: ExternalEvidence },
    DisputeDebit { evidence: ExternalEvidence },
    DisputeLose { evidence: ExternalEvidence },
    DisputeWin { evidence: ExternalEvidence },
    DisputeRecover { evidence: ExternalEvidence },
}
impl Command {
    pub const fn role(&self) -> Role {
        match self {
            Self::Approve | Self::Cancel => Role::RefundApprover,
            Self::Claim => Role::RefundOperator,
            _ => Role::RefundRecorder,
        }
    }
    pub fn evidence(&self) -> Option<&ExternalEvidence> {
        match self {
            Self::Pending { evidence }
            | Self::Succeed { evidence }
            | Self::Fail { evidence }
            | Self::DisputeDebit { evidence }
            | Self::DisputeLose { evidence }
            | Self::DisputeWin { evidence }
            | Self::DisputeRecover { evidence } => Some(evidence),
            _ => None,
        }
    }
    pub const fn next(&self, kind: CaseKind, s: Status) -> Option<Status> {
        use Status::*;
        match (kind, s, self) {
            (CaseKind::Refund, Requested, Self::Approve) => Some(Approved),
            (CaseKind::Refund, Requested | Approved, Self::Cancel) => Some(Canceled),
            (CaseKind::Refund, Approved, Self::Claim) => Some(Claimed),
            (CaseKind::Refund, Claimed | Pending, Self::MarkUnknown) => Some(Unknown),
            (CaseKind::Refund, Claimed | Unknown | Pending, Self::Pending { .. }) => Some(Pending),
            (CaseKind::Refund, Claimed | Unknown | Pending, Self::Succeed { .. }) => {
                Some(Succeeded)
            }
            (CaseKind::Refund, Claimed | Unknown | Pending, Self::Fail { .. }) => Some(Failed),
            (CaseKind::Dispute, Opened, Self::DisputeDebit { .. }) => Some(Debited),
            (CaseKind::Dispute, Opened | Debited, Self::DisputeLose { .. }) => Some(Lost),
            (CaseKind::Dispute, Opened | Debited, Self::DisputeWin { .. }) => Some(Won),
            (CaseKind::Dispute, Lost, Self::DisputeRecover { .. }) => Some(Recovered),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseEvent {
    pub id: Uuid,
    pub case_id: Uuid,
    pub revision: i64,
    pub status: Status,
    pub command: Command,
    pub journal_id: Option<Uuid>,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseView {
    pub case: Case,
    pub status: Status,
    pub revision: i64,
    pub external_ref: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capacity {
    pub component_id: Uuid,
    pub captured_minor: MinorUnits,
    pub held_minor: MinorUnits,
    pub returned_minor: MinorUnits,
    pub available_minor: MinorUnits,
    pub liability_available_minor: MinorUnits,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapacityView {
    pub intent_id: Uuid,
    pub plan_id: Uuid,
    pub currency: crate::Currency,
    pub components: Vec<Capacity>,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_never_reclaims_or_cancels() {
        for s in [Status::Claimed, Status::Unknown, Status::Pending] {
            assert!(s.held());
            assert_eq!(Command::Claim.next(CaseKind::Refund, s), None);
            assert_eq!(Command::Cancel.next(CaseKind::Refund, s), None);
        }
        assert_eq!(
            Command::Approve.next(CaseKind::Refund, Status::Requested),
            Some(Status::Approved)
        );
        assert_eq!(
            Command::Claim.next(CaseKind::Refund, Status::Approved),
            Some(Status::Claimed)
        );
    }
    #[test]
    fn distinct_dispute_and_refund_states() {
        assert!(Status::Debited.debited());
        assert!(Status::Lost.debited());
        assert!(!Status::Recovered.debited());
        assert!(!Status::Won.held());
        assert_eq!(Command::Claim.next(CaseKind::Dispute, Status::Opened), None);
        for s in [Status::Succeeded, Status::Failed, Status::Canceled] {
            assert_eq!(Command::Claim.next(CaseKind::Refund, s), None);
        }
    }
}
