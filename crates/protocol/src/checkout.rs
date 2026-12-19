//! Private checkout contract. No card data, provider references or dispatch permission.
use crate::{routing::country_valid, Method};
use chrono::{DateTime, NaiveDate, Utc};
use kepler_payments_domain::{lifecycle::Status, Currency, Money};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const SESSION_SECONDS: i64 = 900;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSession {
    pub intent_id: Uuid,
    pub country: String,
    pub require_partial_capture: bool,
    pub max_risk_bps: u16,
}
impl CreateSession {
    pub fn validate(&self) -> bool {
        !self.intent_id.is_nil() && country_valid(&self.country) && self.max_risk_bps <= 10_000
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: Uuid,
    pub request: CreateSession,
    pub money: Money,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}
impl Session {
    pub fn valid(&self) -> bool {
        !self.id.is_nil()
            && self.request.validate()
            && self.money.amount_minor.get() > 0
            && self.expires_at.signed_duration_since(self.created_at)
                == chrono::Duration::seconds(SESSION_SECONDS)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Open,
    Expired,
    PaymentStarted,
}
impl SessionStatus {
    pub fn derive(session: &Session, payment: Status, now: DateTime<Utc>) -> Self {
        if payment != Status::Draft {
            Self::PaymentStarted
        } else if now >= session.expires_at {
            Self::Expired
        } else {
            Self::Open
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionView {
    pub session: Session,
    pub status: SessionStatus,
    pub payment_status: Status,
    pub observed_at: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentMethods {
    pub session_id: Uuid,
    pub observed_at: DateTime<Utc>,
    /// Advisory only: the router revalidates the route at dispatch.
    pub methods: Vec<Method>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportPeriod {
    pub from: NaiveDate,
    pub until: NaiveDate,
}
impl ReportPeriod {
    pub fn valid(self) -> bool {
        (1..=366).contains(&self.until.signed_duration_since(self.from).num_days())
    }
}
/// Amounts are nonnegative exact decimal strings in minor units; aggregates may exceed i64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrencyTotals {
    pub currency: Currency,
    pub drafted_minor: String,
    pub captured_minor: String,
    pub refunded_minor: String,
    pub dispute_debited_minor: String,
    pub dispute_recovered_minor: String,
    pub partner_paid_minor: String,
    pub gross_processor_fee_allocated_minor: String,
    pub gross_platform_margin_allocated_minor: String,
    pub current_partner_liability_minor: String,
    pub current_partner_reserved_minor: String,
    pub current_partner_refund_held_minor: String,
    pub current_partner_unreserved_minor: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinancialReport {
    pub tenant_id: Uuid,
    pub period: ReportPeriod,
    pub as_of: DateTime<Utc>,
    pub totals: Vec<CurrencyTotals>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checkout_expiry_never_changes_payment_status() {
        let now = Utc::now();
        let session = Session {
            id: Uuid::new_v4(),
            request: CreateSession {
                intent_id: Uuid::new_v4(),
                country: "UZ".into(),
                require_partial_capture: false,
                max_risk_bps: 100,
            },
            money: Money {
                amount_minor: kepler_payments_domain::MinorUnits::new(100).unwrap(),
                currency: Currency::Uzs,
            },
            created_at: now,
            expires_at: now + chrono::Duration::seconds(SESSION_SECONDS),
        };
        assert!(session.valid());
        assert_eq!(
            SessionStatus::derive(&session, Status::Draft, now),
            SessionStatus::Open
        );
        assert_eq!(
            SessionStatus::derive(&session, Status::Draft, session.expires_at),
            SessionStatus::Expired
        );
        assert_eq!(
            SessionStatus::derive(&session, Status::Unknown, session.expires_at),
            SessionStatus::PaymentStarted
        );
    }
    #[test]
    fn period_is_half_open_and_bounded() {
        let from = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        assert!(!ReportPeriod { from, until: from }.valid());
        assert!(ReportPeriod {
            from,
            until: from + chrono::Duration::days(366)
        }
        .valid());
        assert!(!ReportPeriod {
            from,
            until: from + chrono::Duration::days(367)
        }
        .valid());
    }
}
