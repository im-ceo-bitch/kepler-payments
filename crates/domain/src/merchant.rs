//! Organization onboarding, policy and reporting contracts. No regulated account or bank balance.
use crate::{ledger::AuditStamp, valid_idempotency_key, Currency, MinorUnits, Money, Role};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Merchant,
    Partner,
}
impl Kind {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Merchant => "merchant",
            Self::Partner => "partner",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    TourOperator,
    TravelAgency,
    Corporate,
    Airline,
    Hotel,
    Transfer,
    Esim,
    Insurer,
    Visa,
    PaymentPartner,
    OtherSupplier,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Active,
    Suspended,
}
impl Status {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Suspended => "suspended",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub legal_name: String,
    pub external_ref: String,
    pub country: String,
    pub category: Category,
    pub kyc_required: bool,
}
impl Profile {
    pub fn validate(&self, _kind: Kind) -> bool {
        !self.legal_name.is_empty()
            && self.legal_name.len() <= 200
            && self.legal_name.trim() == self.legal_name
            && !self.legal_name.chars().any(char::is_control)
            && valid_idempotency_key(&self.external_ref)
            && self.country.len() == 2
            && self.country.bytes().all(|b| b.is_ascii_uppercase())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrencyLimit {
    pub currency: Currency,
    pub transaction_max_minor: MinorUnits,
    /// Two independently applied conservative limits: newly created drafts and authorization claims per UTC day.
    pub daily_max_minor: MinorUnits,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub limits: Vec<CurrencyLimit>,
    /// Maximum initial and reclassified platform margin; fixed integer basis points.
    pub platform_margin_cap_bps: u16,
    /// Minimum contractual due date measured from plan creation, not proof of payout.
    pub settlement_delay_days: u16,
}
impl Policy {
    pub fn canonical(&self) -> Self {
        let mut p = self.clone();
        p.limits.sort_by_key(|x| x.currency.code());
        p
    }
    pub fn validate(&self) -> bool {
        let p = self.canonical();
        (1..=13).contains(&p.limits.len())
            && self.platform_margin_cap_bps <= 10000
            && self.settlement_delay_days <= 365
            && p.limits.iter().all(|l| {
                l.transaction_max_minor.get() > 0 && l.daily_max_minor >= l.transaction_max_minor
            })
            && p.limits.windows(2).all(|w| w[0].currency != w[1].currency)
    }
    pub fn quote(&self, money: &Money) -> Option<MinorUnits> {
        if !self.validate() || money.amount_minor.get() == 0 {
            return None;
        }
        let l = self.limits.iter().find(|l| l.currency == money.currency)?;
        if money.amount_minor > l.transaction_max_minor {
            return None;
        }
        MinorUnits::new(
            (i128::from(money.amount_minor.get()) * i128::from(self.platform_margin_cap_bps)
                / 10000) as i64,
        )
        .ok()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub id: Uuid,
    pub profile: Profile,
    pub policy: Option<Policy>,
}
impl Registration {
    pub fn validate(&self, kind: Kind) -> bool {
        !self.id.is_nil()
            && self.profile.validate(kind)
            && match kind {
                Kind::Merchant => self.policy.as_ref().is_some_and(Policy::validate),
                Kind::Partner => self.policy.is_none(),
            }
    }
    pub fn canonical(&self) -> Self {
        let mut x = self.clone();
        x.policy = x.policy.as_ref().map(Policy::canonical);
        x
    }
}
/// References to independently verified evidence, not raw KYB/KYC documents or a regulatory certification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub agreement_ref: String,
    pub kyb_ref: String,
    pub kyc_ref: Option<String>,
    pub valid_until: DateTime<Utc>,
}
impl Review {
    pub fn validate(&self, kyc_required: bool, now: DateTime<Utc>) -> bool {
        valid_idempotency_key(&self.agreement_ref)
            && valid_idempotency_key(&self.kyb_ref)
            && self
                .kyc_ref
                .as_ref()
                .is_none_or(|r| valid_idempotency_key(r))
            && (!kyc_required || self.kyc_ref.is_some())
            && self.valid_until > now
            && self.valid_until <= now + chrono::Duration::days(366)
            && self
                .valid_until
                .timestamp_subsec_nanos()
                .is_multiple_of(1000)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Activate {
        expected_revision: i64,
        review: Review,
    },
    Suspend {
        expected_revision: i64,
        reason_ref: String,
    },
    Configure {
        expected_revision: i64,
        policy: Policy,
        reason_ref: String,
    },
}
impl Command {
    pub fn revision(&self) -> i64 {
        match self {
            Self::Activate {
                expected_revision, ..
            }
            | Self::Suspend {
                expected_revision, ..
            }
            | Self::Configure {
                expected_revision, ..
            } => *expected_revision,
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            Self::Activate { .. } => "activate",
            Self::Suspend { .. } => "suspend",
            Self::Configure { .. } => "configure",
        }
    }
    pub fn canonical(&self) -> Self {
        match self {
            Self::Configure {
                expected_revision,
                policy,
                reason_ref,
            } => Self::Configure {
                expected_revision: *expected_revision,
                policy: policy.canonical(),
                reason_ref: reason_ref.clone(),
            },
            x => x.clone(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Organization {
    pub record_id: Uuid,
    pub id: Uuid,
    pub kind: Kind,
    pub revision: i64,
    pub status: Status,
    pub profile: Profile,
    pub policy: Option<Policy>,
    pub review: Option<Review>,
    pub reason_ref: Option<String>,
    pub audit: AuditStamp,
}
impl Organization {
    pub fn active_at(&self, now: DateTime<Utc>) -> bool {
        self.status == Status::Active && self.review.as_ref().is_some_and(|r| r.valid_until > now)
    }
    pub fn apply(&self, command: &Command, record_id: Uuid, audit: AuditStamp) -> Option<Self> {
        if self.revision != command.revision()
            || audit.actor_id == self.audit.actor_id && self.revision == 1
        {
            return None;
        }
        let mut n = self.clone();
        n.record_id = record_id;
        n.revision = self.revision.checked_add(1)?;
        n.audit = audit;
        match command {
            Command::Activate { review, .. } => {
                if !review.validate(self.profile.kyc_required, n.audit.created_at) {
                    return None;
                }
                n.status = Status::Active;
                n.review = Some(review.clone());
                n.reason_ref = None;
            }
            Command::Suspend { reason_ref, .. }
                if self.status != Status::Suspended && valid_idempotency_key(reason_ref) =>
            {
                n.status = Status::Suspended;
                n.reason_ref = Some(reason_ref.clone());
            }
            Command::Configure {
                policy, reason_ref, ..
            } if self.kind == Kind::Merchant
                && policy.validate()
                && valid_idempotency_key(reason_ref) =>
            {
                n.policy = Some(policy.canonical());
                n.reason_ref = Some(reason_ref.clone());
            }
            _ => return None,
        }
        Some(n)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerIdentity {
    pub id: Uuid,
    pub status: Status,
    pub profile: Profile,
    pub review_valid_until: Option<DateTime<Utc>>,
}
/// Wide totals use canonical decimal strings (PostgreSQL numeric sum, not an i64 cast).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerPosition {
    pub currency: Currency,
    pub budget_minor: String,
    pub accrued_minor: String,
    pub payout_reserved_minor: String,
    pub paid_minor: String,
    pub return_reserved_minor: String,
    pub returned_liability_minor: String,
    pub free_liability_minor: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerReport {
    pub partner_id: Uuid,
    pub as_of: DateTime<Utc>,
    pub positions: Vec<PartnerPosition>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MerchantTotals {
    pub currency: Currency,
    pub drafted_minor: String,
    pub captured_minor: String,
    pub refunded_minor: String,
    pub dispute_debited_minor: String,
    pub dispute_recovered_minor: String,
    pub partner_paid_minor: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MerchantReport {
    pub merchant_id: Uuid,
    pub from: NaiveDate,
    pub until: NaiveDate,
    pub totals: Vec<MerchantTotals>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    SettlementChanged,
    ReturnChanged,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerNotice {
    pub id: Uuid,
    pub sequence: i64,
    pub kind: NoticeKind,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartnerFeed {
    pub partner_id: Uuid,
    pub events: Vec<PartnerNotice>,
}
pub fn can_read(role: Role) -> bool {
    matches!(
        role,
        Role::MerchantReader | Role::MerchantOperator | Role::MerchantReviewer
    )
}
pub fn valid_period(from: NaiveDate, until: NaiveDate) -> bool {
    (1..=31).contains(&(until - from).num_days())
        && from >= NaiveDate::from_ymd_opt(2000, 1, 1).unwrap()
        && until <= NaiveDate::from_ymd_opt(2200, 1, 1).unwrap()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_cap_and_limit() {
        let p = Policy {
            limits: vec![CurrencyLimit {
                currency: Currency::Usd,
                transaction_max_minor: MinorUnits::new(i64::MAX).unwrap(),
                daily_max_minor: MinorUnits::new(i64::MAX).unwrap(),
            }],
            platform_margin_cap_bps: 10000,
            settlement_delay_days: 0,
        };
        let money = Money {
            currency: Currency::Usd,
            amount_minor: MinorUnits::new(i64::MAX).unwrap(),
        };
        assert_eq!(p.quote(&money), Some(money.amount_minor));
        let mut p = p;
        p.platform_margin_cap_bps = 333;
        assert_eq!(
            p.quote(&Money {
                currency: Currency::Usd,
                amount_minor: MinorUnits::new(101).unwrap()
            })
            .unwrap()
            .get(),
            3
        );
        p.limits.push(p.limits[0].clone());
        assert!(!p.validate());
    }
    #[test]
    fn expired_review_and_missing_kyc_are_not_admitted() {
        let now = Utc::now();
        let mut review = Review {
            agreement_ref: "agreement".into(),
            kyb_ref: "kyb".into(),
            kyc_ref: None,
            valid_until: now - chrono::Duration::seconds(1),
        };
        assert!(!review.validate(false, now));
        review.valid_until =
            DateTime::from_timestamp_micros((now + chrono::Duration::days(1)).timestamp_micros())
                .unwrap();
        assert!(review.validate(false, now));
        assert!(!review.validate(true, now));
        review.kyc_ref = Some("kyc".into());
        assert!(review.validate(true, now));
    }
    #[test]
    fn dates_bounded() {
        assert!(!valid_period(
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 2, 2).unwrap()
        ));
    }
}
