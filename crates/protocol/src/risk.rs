//! Private risk and capture evidence reconciliation contract. Never authorizes money movement.
use chrono::{DateTime, Utc};
use kepler_payments_domain::{lifecycle::valid_reference, Currency, MinorUnits, Money};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Hold,
    Release,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReason {
    ManualReview,
    ComplianceReview,
    SuspectedDuplicate,
    RiskAnomaly,
    ReviewCompleted,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRequest {
    pub action: ReviewAction,
    pub reason: ReviewReason,
    pub expected_revision: i64,
}
impl ReviewRequest {
    pub fn valid(&self) -> bool {
        self.expected_revision >= 0
            && self.expected_revision < i64::MAX
            && ((self.action == ReviewAction::Release)
                == (self.reason == ReviewReason::ReviewCompleted))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewEvent {
    pub id: Uuid,
    pub intent_id: Uuid,
    pub revision: i64,
    pub action: ReviewAction,
    pub reason: ReviewReason,
    pub actor_id: Uuid,
    pub correlation_id: Uuid,
    pub request_id: Uuid,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub currency: Currency,
    pub max_authorize_minor: MinorUnits,
    pub hourly_authorize_minor: MinorUnits,
    pub hourly_authorize_count: u32,
}
impl Policy {
    pub fn valid(&self) -> bool {
        self.max_authorize_minor.get() > 0
            && self.hourly_authorize_minor >= self.max_authorize_minor
            && (1..=100_000).contains(&self.hourly_authorize_count)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureLine {
    pub operation_id: Uuid,
    pub provider_operation_id: String,
    pub money: Money,
}
impl CaptureLine {
    pub fn valid(&self) -> bool {
        !self.operation_id.is_nil()
            && valid_reference(&self.provider_operation_id)
            && self.money.amount_minor.get() > 0
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportRequest {
    pub route_id: Uuid,
    pub statement_ref: String,
    pub source_sha256: String,
    pub from_at: DateTime<Utc>,
    pub until_at: DateTime<Utc>,
    pub captures: Vec<CaptureLine>,
}
impl ImportRequest {
    pub fn valid(&self) -> bool {
        !self.route_id.is_nil()
            && valid_reference(&self.statement_ref)
            && self.source_sha256.len() == 64
            && self
                .source_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            // PostgreSQL stores microseconds. Never allow JSON and SQL boundaries to diverge.
            && self.from_at.timestamp_subsec_nanos().is_multiple_of(1000)
            && self.until_at.timestamp_subsec_nanos().is_multiple_of(1000)
            && self.from_at < self.until_at
            && self.until_at.signed_duration_since(self.from_at) <= chrono::Duration::days(31)
            && self.captures.len() <= 40
            && self.captures.iter().all(CaptureLine::valid)
            && self
                .captures
                .iter()
                .map(|l| l.operation_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.captures.len()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchStatus {
    Matched,
    MissingInternal,
    MissingExternal,
    Mismatch,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchRow {
    pub operation_id: Uuid,
    pub status: MatchStatus,
    pub internal: Option<CaptureLine>,
    pub external: Option<CaptureLine>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub id: Uuid,
    pub input: ImportRequest,
    pub rows: Vec<MatchRow>,
    pub actor_id: Uuid,
    pub correlation_id: Uuid,
    pub request_id: Uuid,
    pub created_at: DateTime<Utc>,
}
/// Refuse ambiguous duplicates rather than silently overwrite a line. No amounts are converted or netted.
pub fn compare(internal: &[CaptureLine], external: &[CaptureLine]) -> Option<Vec<MatchRow>> {
    if internal.len() > 40 || external.len() > 40 {
        return None;
    }
    let mut rows: BTreeMap<Uuid, (Option<CaptureLine>, Option<CaptureLine>)> = BTreeMap::new();
    for line in internal {
        if !line.valid()
            || rows
                .entry(line.operation_id)
                .or_default()
                .0
                .replace(line.clone())
                .is_some()
        {
            return None;
        }
    }
    for line in external {
        if !line.valid()
            || rows
                .entry(line.operation_id)
                .or_default()
                .1
                .replace(line.clone())
                .is_some()
        {
            return None;
        }
    }
    Some(
        rows.into_iter()
            .map(|(operation_id, (internal, external))| {
                let status = match (&internal, &external) {
                    (Some(a), Some(b)) if a == b => MatchStatus::Matched,
                    (Some(_), Some(_)) => MatchStatus::Mismatch,
                    (None, Some(_)) => MatchStatus::MissingInternal,
                    (Some(_), None) => MatchStatus::MissingExternal,
                    (None, None) => unreachable!("at least one side"),
                };
                MatchRow {
                    operation_id,
                    status,
                    internal,
                    external,
                }
            })
            .collect(),
    )
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskView {
    pub intent_id: Uuid,
    pub current_review: Option<ReviewEvent>,
    pub policy: Option<Policy>,
    pub other_intents_for_booking: i64,
    pub unresolved_operation: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftAuditEvent {
    pub id: Uuid,
    pub resource_id: Uuid,
    pub event_type: String,
    pub actor_id: Uuid,
    pub correlation_id: Uuid,
    pub request_id: Uuid,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftAuditView {
    pub intent_id: Uuid,
    pub draft_audit_events: Vec<DraftAuditEvent>,
}
#[cfg(test)]
mod tests {
    use super::*;
    fn line(n: i64) -> CaptureLine {
        CaptureLine {
            operation_id: Uuid::new_v4(),
            provider_operation_id: "test-reference".into(),
            money: Money {
                currency: Currency::Usd,
                amount_minor: MinorUnits::new(n).unwrap(),
            },
        }
    }
    #[test]
    fn reconciliation_windows_require_exact_database_precision() {
        let from_at = DateTime::from_timestamp_micros(1_700_000_000_123_456).unwrap();
        let until_at = from_at + chrono::Duration::hours(1);
        let mut req = ImportRequest {
            route_id: Uuid::new_v4(),
            statement_ref: "statement-1".into(),
            source_sha256: "a".repeat(64),
            from_at,
            until_at,
            captures: vec![line(100)],
        };
        assert!(req.valid());
        req.from_at = from_at + chrono::Duration::nanoseconds(1);
        assert!(!req.valid());
        req.from_at = from_at;
        req.until_at = until_at + chrono::Duration::nanoseconds(999);
        assert!(!req.valid());
    }
    #[test]
    fn comparison_is_exact_and_both_sided() {
        let a = line(i64::MAX);
        let b = line(100);
        let c = line(100);
        let d = line(100);
        let mut changed = b.clone();
        changed.money.currency = Currency::Sar;
        let out = compare(&[a.clone(), b, c], &[a.clone(), changed, d]).unwrap();
        for status in [
            MatchStatus::Matched,
            MatchStatus::Mismatch,
            MatchStatus::MissingExternal,
            MatchStatus::MissingInternal,
        ] {
            assert_eq!(out.iter().filter(|r| r.status == status).count(), 1);
        }
        assert!(compare(&[a.clone(), a], &[]).is_none());
    }
}
