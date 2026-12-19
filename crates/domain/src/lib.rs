//! Financial domain types. No provider execution or settlement.
pub mod fx;
pub mod ledger;
pub mod lifecycle;
pub mod merchant;
pub mod refund;
pub mod settlement;
pub mod travel;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Currency {
    Usd,
    Uzs,
    Sar,
    Eur,
    Gbp,
    Aed,
    Kzt,
    Try,
    Idr,
    Myr,
    Bdt,
    Jpy,
    Kwd,
}
impl Currency {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Usd => "USD",
            Self::Uzs => "UZS",
            Self::Sar => "SAR",
            Self::Eur => "EUR",
            Self::Gbp => "GBP",
            Self::Aed => "AED",
            Self::Kzt => "KZT",
            Self::Try => "TRY",
            Self::Idr => "IDR",
            Self::Myr => "MYR",
            Self::Bdt => "BDT",
            Self::Jpy => "JPY",
            Self::Kwd => "KWD",
        }
    }
    pub const fn exponent(self) -> u8 {
        match self {
            Self::Jpy => 0,
            Self::Kwd => 3,
            _ => 2,
        }
    }
}

/// Signed database representation, nonnegative domain invariant.
/// JSON uses canonical strings, avoiding IEEE-754 loss in clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MinorUnits(i64);
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MoneyError {
    #[error("amount must be a canonical nonnegative integer within i64 range")]
    Invalid,
    #[error("amount overflow")]
    Overflow,
    #[error("currency mismatch")]
    CurrencyMismatch,
}
impl MinorUnits {
    pub fn new(value: i64) -> Result<Self, MoneyError> {
        if value < 0 {
            Err(MoneyError::Invalid)
        } else {
            Ok(Self(value))
        }
    }
    pub const fn get(self) -> i64 {
        self.0
    }
    pub fn parse(value: &str) -> Result<Self, MoneyError> {
        if value.is_empty()
            || value.len() > 19
            || (value.len() > 1 && value.starts_with('0'))
            || !value.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(MoneyError::Invalid);
        }
        Self::new(value.parse().map_err(|_| MoneyError::Invalid)?)
    }
    pub fn checked_add(self, other: Self) -> Result<Self, MoneyError> {
        self.0
            .checked_add(other.0)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }
}
impl Serialize for MinorUnits {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}
impl<'de> Deserialize<'de> for MinorUnits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Money {
    pub amount_minor: MinorUnits,
    pub currency: Currency,
}
impl Money {
    pub fn checked_add(self, rhs: Self) -> Result<Self, MoneyError> {
        if self.currency != rhs.currency {
            return Err(MoneyError::CurrencyMismatch);
        }
        Ok(Self {
            currency: self.currency,
            amount_minor: self.amount_minor.checked_add(rhs.amount_minor)?,
        })
    }
}

/// References are opaque, externally owned UUIDs. No booking data is copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateIntent {
    pub booking_id: Uuid,
    pub money: Money,
}
impl CreateIntent {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.booking_id.is_nil() {
            return Err("booking_id must not be nil");
        }
        if self.money.amount_minor.get() == 0 {
            return Err("amount must be positive");
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IntentStatus {
    Draft,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Intent {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub money: Money,
    pub status: IntentStatus,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    IntentReader,
    IntentWriter,
    LedgerReader,
    LedgerWriter,
    PaymentReader,
    PaymentOperator,
    PaymentExecutor,
    EventConsumer,
    FxReader,
    FxQuoter,
    FxPoster,
    SettlementReader,
    SettlementOperator,
    SettlementApprover,
    SettlementRecorder,
    TravelReader,
    TravelOperator,
    RefundReader,
    RefundOperator,
    RefundApprover,
    RefundRecorder,
    MerchantReader,
    MerchantOperator,
    MerchantReviewer,
    PartnerReader,
    CheckoutReader,
    CheckoutOperator,
    FinancialAnalyst,
    FinancialAuditor,
    ReconciliationImporter,
    RiskApprover,
    RiskReviewer,
}
impl Role {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "intent_reader" => Some(Self::IntentReader),
            "intent_writer" => Some(Self::IntentWriter),
            "ledger_reader" => Some(Self::LedgerReader),
            "ledger_writer" => Some(Self::LedgerWriter),
            "payment_reader" => Some(Self::PaymentReader),
            "payment_operator" => Some(Self::PaymentOperator),
            "payment_executor" => Some(Self::PaymentExecutor),
            "event_consumer" => Some(Self::EventConsumer),
            "fx_reader" => Some(Self::FxReader),
            "fx_quoter" => Some(Self::FxQuoter),
            "fx_poster" => Some(Self::FxPoster),
            "settlement_reader" => Some(Self::SettlementReader),
            "settlement_operator" => Some(Self::SettlementOperator),
            "settlement_approver" => Some(Self::SettlementApprover),
            "settlement_recorder" => Some(Self::SettlementRecorder),
            "travel_reader" => Some(Self::TravelReader),
            "travel_operator" => Some(Self::TravelOperator),
            "refund_reader" => Some(Self::RefundReader),
            "refund_operator" => Some(Self::RefundOperator),
            "refund_approver" => Some(Self::RefundApprover),
            "refund_recorder" => Some(Self::RefundRecorder),
            "merchant_reader" => Some(Self::MerchantReader),
            "merchant_operator" => Some(Self::MerchantOperator),
            "merchant_reviewer" => Some(Self::MerchantReviewer),
            "partner_reader" => Some(Self::PartnerReader),
            "checkout_reader" => Some(Self::CheckoutReader),
            "checkout_operator" => Some(Self::CheckoutOperator),
            "financial_analyst" => Some(Self::FinancialAnalyst),
            "financial_auditor" => Some(Self::FinancialAuditor),
            "reconciliation_importer" => Some(Self::ReconciliationImporter),
            "risk_approver" => Some(Self::RiskApprover),
            "risk_reviewer" => Some(Self::RiskReviewer),
            _ => None,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntentReader => "intent_reader",
            Self::IntentWriter => "intent_writer",
            Self::LedgerReader => "ledger_reader",
            Self::LedgerWriter => "ledger_writer",
            Self::PaymentReader => "payment_reader",
            Self::PaymentOperator => "payment_operator",
            Self::PaymentExecutor => "payment_executor",
            Self::EventConsumer => "event_consumer",
            Self::FxReader => "fx_reader",
            Self::FxQuoter => "fx_quoter",
            Self::FxPoster => "fx_poster",
            Self::SettlementReader => "settlement_reader",
            Self::SettlementOperator => "settlement_operator",
            Self::SettlementApprover => "settlement_approver",
            Self::SettlementRecorder => "settlement_recorder",
            Self::TravelReader => "travel_reader",
            Self::TravelOperator => "travel_operator",
            Self::RefundReader => "refund_reader",
            Self::RefundOperator => "refund_operator",
            Self::RefundApprover => "refund_approver",
            Self::RefundRecorder => "refund_recorder",
            Self::MerchantReader => "merchant_reader",
            Self::MerchantOperator => "merchant_operator",
            Self::MerchantReviewer => "merchant_reviewer",
            Self::PartnerReader => "partner_reader",
            Self::CheckoutReader => "checkout_reader",
            Self::CheckoutOperator => "checkout_operator",
            Self::FinancialAnalyst => "financial_analyst",
            Self::FinancialAuditor => "financial_auditor",
            Self::ReconciliationImporter => "reconciliation_importer",
            Self::RiskApprover => "risk_approver",
            Self::RiskReviewer => "risk_reviewer",
        }
    }
    pub const fn can_write(self) -> bool {
        matches!(self, Self::IntentWriter)
    }
    pub const fn can_read_intent(self) -> bool {
        matches!(self, Self::IntentReader | Self::IntentWriter)
    }
    pub const fn can_read_ledger(self) -> bool {
        matches!(self, Self::LedgerReader | Self::LedgerWriter)
    }
    pub const fn can_write_ledger(self) -> bool {
        matches!(self, Self::LedgerWriter)
    }
    pub const fn can_read_lifecycle(self) -> bool {
        matches!(
            self,
            Self::PaymentReader | Self::PaymentOperator | Self::PaymentExecutor
        )
    }
    pub const fn can_command_payment(self) -> bool {
        matches!(self, Self::PaymentOperator)
    }
    pub const fn can_execute_payment(self) -> bool {
        matches!(self, Self::PaymentExecutor)
    }
    pub const fn can_read_fx(self) -> bool {
        matches!(self, Self::FxReader | Self::FxQuoter | Self::FxPoster)
    }
    pub const fn can_quote_fx(self) -> bool {
        matches!(self, Self::FxQuoter)
    }
    pub const fn can_post_fx(self) -> bool {
        matches!(self, Self::FxPoster)
    }
    pub const fn can_read_settlement(self) -> bool {
        matches!(
            self,
            Self::SettlementReader
                | Self::SettlementOperator
                | Self::SettlementApprover
                | Self::SettlementRecorder
        )
    }
    pub const fn can_operate_settlement(self) -> bool {
        matches!(self, Self::SettlementOperator)
    }
    pub const fn can_approve_settlement(self) -> bool {
        matches!(self, Self::SettlementApprover)
    }
    pub const fn can_record_settlement(self) -> bool {
        matches!(self, Self::SettlementRecorder)
    }
    pub const fn can_read_travel(self) -> bool {
        matches!(self, Self::TravelReader | Self::TravelOperator)
    }
    pub const fn can_operate_travel(self) -> bool {
        matches!(self, Self::TravelOperator)
    }
    pub const fn can_read_refund(self) -> bool {
        matches!(
            self,
            Self::RefundReader | Self::RefundOperator | Self::RefundApprover | Self::RefundRecorder
        )
    }
    pub const fn can_read_checkout(self) -> bool {
        matches!(self, Self::CheckoutReader | Self::CheckoutOperator)
    }
    pub fn capabilities(self) -> Vec<&'static str> {
        match self {
            Self::IntentReader => vec!["payment_intents.draft.read"],
            Self::IntentWriter => {
                vec!["payment_intents.draft.read", "payment_intents.draft.create"]
            }
            Self::LedgerReader => vec!["ledger.read"],
            Self::LedgerWriter => vec![
                "ledger.read",
                "ledger.accounts.create",
                "ledger.journals.post",
            ],
            Self::PaymentReader => vec!["payment_lifecycle.read", "providers.read", "routing.read"],
            Self::PaymentOperator => vec![
                "payment_lifecycle.read",
                "payment_lifecycle.command",
                "providers.read",
                "routing.read",
                "routing.plan",
            ],
            Self::PaymentExecutor => {
                vec!["payment_lifecycle.read", "providers.read", "routing.read"]
            }
            Self::EventConsumer => vec!["outbox.consume"],
            Self::FxReader => vec!["fx.read"],
            Self::FxQuoter => vec!["fx.read", "fx.quote"],
            Self::FxPoster => vec!["fx.read", "fx.record", "fx.reverse"],
            Self::SettlementReader => vec!["settlement.read"],
            Self::SettlementOperator => vec![
                "settlement.read",
                "settlement.plan",
                "settlement.allocate",
                "settlement.adjust",
                "settlement.prepare",
            ],
            Self::SettlementApprover => vec![
                "settlement.read",
                "settlement.release",
                "settlement.approve",
                "settlement.cancel",
            ],
            Self::SettlementRecorder => vec!["settlement.read", "settlement.record"],
            Self::MerchantReader => vec!["merchant.read", "partner.read", "merchant.report"],
            Self::MerchantOperator => vec![
                "merchant.read",
                "partner.read",
                "merchant.report",
                "merchant.register",
                "partner.register",
            ],
            Self::MerchantReviewer => vec![
                "merchant.read",
                "partner.read",
                "merchant.report",
                "merchant.review",
                "partner.review",
                "merchant.configure",
            ],
            Self::PartnerReader => vec![
                "partner.self.read",
                "partner.self.report",
                "partner.self.events",
            ],
            Self::CheckoutReader => vec!["checkout.read"],
            Self::CheckoutOperator => vec!["checkout.read", "checkout.create"],
            Self::FinancialAnalyst => vec!["financial_intelligence.read"],
            Self::FinancialAuditor => vec!["risk.read", "reconciliation.read", "audit.read"],
            Self::ReconciliationImporter => vec!["reconciliation.import", "reconciliation.read"],
            Self::RiskApprover => vec!["risk.read", "risk.release"],
            Self::RiskReviewer => vec!["risk.read", "risk.hold"],
            Self::RefundReader => vec!["refund.read"],
            Self::RefundOperator => vec!["refund.read", "refund.request", "refund.claim"],
            Self::RefundApprover => vec!["refund.read", "refund.approve", "refund.cancel"],
            Self::RefundRecorder => vec!["refund.read", "refund.record", "dispute.record"],
            Self::TravelReader => vec!["travel.read"],
            Self::TravelOperator => vec![
                "travel.read",
                "travel.register",
                "travel.issue",
                "travel.reduce",
                "travel.report",
            ],
        }
    }
}
impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
pub fn valid_idempotency_key(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    #[test]
    fn rejects_invalid_money() {
        for invalid in [
            "",
            "01",
            "-1",
            "+1",
            "1.0",
            "1e3",
            "9223372036854775808",
            " 1",
            "١",
        ] {
            assert!(MinorUnits::parse(invalid).is_err(), "{invalid}");
        }
        assert!(serde_json::from_str::<MinorUnits>("12").is_err());
        assert_eq!(
            MinorUnits::parse("9223372036854775807").unwrap().get(),
            i64::MAX
        );
    }
    #[test]
    fn overflow_and_currency_mismatch() {
        assert_eq!(
            MinorUnits::new(i64::MAX)
                .unwrap()
                .checked_add(MinorUnits::new(1).unwrap()),
            Err(MoneyError::Overflow)
        );
        let usd = Money {
            amount_minor: MinorUnits::new(1).unwrap(),
            currency: Currency::Usd,
        };
        assert_eq!(
            usd.checked_add(Money {
                currency: Currency::Sar,
                ..usd
            }),
            Err(MoneyError::CurrencyMismatch)
        );
    }
    #[test]
    fn idempotency_key_validation() {
        assert!(valid_idempotency_key("booking:123_a.b-"));
        assert!(!valid_idempotency_key(""));
        assert!(!valid_idempotency_key("a b"));
        assert!(!valid_idempotency_key(&"x".repeat(129)));
    }
    proptest! {
        #[test]
        fn minor_units_roundtrip(value in 0i64..=i64::MAX) {
            let amount = MinorUnits::new(value).unwrap();
            let encoded = serde_json::to_string(&amount).unwrap();
            prop_assert_eq!(serde_json::from_str::<MinorUnits>(&encoded).unwrap(), amount);
        }
        #[test]
        fn addition_matches_checked_integer(a in 0i64..=i64::MAX, b in 0i64..=i64::MAX) {
            let result = MinorUnits::new(a).unwrap().checked_add(MinorUnits::new(b).unwrap());
            prop_assert_eq!(result.ok().map(MinorUnits::get), a.checked_add(b));
        }
    }
}
