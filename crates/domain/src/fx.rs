//! Exact directional FX rates. Quotes are internal arithmetic, not executable bank offers.
use crate::{ledger::AuditStamp, valid_idempotency_key, Currency, MinorUnits, Money};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_RATE_COMPONENT: i64 = 1_000_000_000_000;
pub const MAX_RATE_TTL: u32 = 86_400;
pub const MAX_QUOTE_TTL: u32 = 300;
pub const JOURNAL_SOURCE: &str = "kepler.fx.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateValue {
    /// Target major units per source major unit, numerator / denominator.
    pub numerator: MinorUnits,
    pub denominator: MinorUnits,
}
impl RateValue {
    pub fn validate(self) -> bool {
        (1..=MAX_RATE_COMPONENT).contains(&self.numerator.get())
            && (1..=MAX_RATE_COMPONENT).contains(&self.denominator.get())
            && gcd(self.numerator.get(), self.denominator.get()) == 1
    }
}
fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rounding {
    HalfEven,
    Down,
    Up,
}
impl Rounding {
    pub const fn code(self) -> &'static str {
        match self {
            Self::HalfEven => "half_even",
            Self::Down => "down",
            Self::Up => "up",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Residual {
    /// Exact target amount minus rounded target amount, in target minor units.
    pub numerator: String,
    pub denominator: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calculated {
    pub target: Money,
    pub residual: Residual,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FxError {
    #[error("invalid rate, amount or same-currency pair")]
    Invalid,
    #[error("rounded target is zero or exceeds the monetary representation")]
    OutOfRange,
}
pub fn calculate(
    source: Money,
    target: Currency,
    rate: RateValue,
    rounding: Rounding,
) -> Result<Calculated, FxError> {
    if source.currency == target || source.amount_minor.get() == 0 || !rate.validate() {
        return Err(FxError::Invalid);
    }
    // Bounds: i64::MAX * 10^12 * 10^3 < i128::MAX. No floating-point arithmetic.
    let n = i128::from(source.amount_minor.get())
        * i128::from(rate.numerator.get())
        * 10_i128.pow(u32::from(target.exponent()));
    let d = i128::from(rate.denominator.get()) * 10_i128.pow(u32::from(source.currency.exponent()));
    let q = n / d;
    let r = n % d;
    let increment = match rounding {
        Rounding::Down => false,
        Rounding::Up => r != 0,
        Rounding::HalfEven => 2 * r > d || (2 * r == d && q % 2 == 1),
    };
    let rounded = q + i128::from(increment);
    let amount = i64::try_from(rounded).map_err(|_| FxError::OutOfRange)?;
    if amount == 0 {
        return Err(FxError::OutOfRange);
    }
    Ok(Calculated {
        target: Money {
            amount_minor: MinorUnits::new(amount).map_err(|_| FxError::OutOfRange)?,
            currency: target,
        },
        residual: Residual {
            numerator: (n - rounded * d).to_string(),
            denominator: d.to_string(),
        },
    })
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatePublication {
    pub source_currency: Currency,
    pub target_currency: Currency,
    pub rate: RateValue,
    pub observed_at: DateTime<Utc>,
    pub ttl_seconds: u32,
    pub source_system: String,
    pub source_ref: String,
}
impl RatePublication {
    pub fn validate(&self) -> bool {
        self.source_currency != self.target_currency
            && self.rate.validate()
            && (30..=MAX_RATE_TTL).contains(&self.ttl_seconds)
            && valid_idempotency_key(&self.source_system)
            && self.source_system.len() <= 64
            && valid_idempotency_key(&self.source_ref)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateSnapshot {
    pub id: Uuid,
    pub revision: i64,
    pub terms: RatePublication,
    pub published_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}
impl RateSnapshot {
    pub fn validate(&self) -> bool {
        !self.id.is_nil()
            && self.revision > 0
            && self.terms.validate()
            && self.terms.observed_at <= self.published_at
            && self.published_at < self.expires_at
            && self
                .terms
                .observed_at
                .checked_add_signed(chrono::Duration::seconds(i64::from(self.terms.ttl_seconds)))
                == Some(self.expires_at)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteRequest {
    pub source: Money,
    pub target_currency: Currency,
    pub rounding: Rounding,
    pub ttl_seconds: u32,
    /// Opaque reference to the originating business/accounting record.
    pub reference_id: Uuid,
}
impl QuoteRequest {
    pub fn validate(&self) -> bool {
        self.source.amount_minor.get() > 0
            && self.source.currency != self.target_currency
            && (1..=MAX_QUOTE_TTL).contains(&self.ttl_seconds)
            && !self.reference_id.is_nil()
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quote {
    pub id: Uuid,
    pub request: QuoteRequest,
    pub rate: RateSnapshot,
    pub calculation: Calculated,
    pub expires_at: DateTime<Utc>,
    pub audit: AuditStamp,
}
impl Quote {
    pub fn validate(&self) -> bool {
        !self.id.is_nil()
            && !self.audit.actor_id.is_nil()
            && !self.audit.correlation_id.is_nil()
            && !self.audit.request_id.is_nil()
            && self.request.validate()
            && self.rate.validate()
            && self.request.source.currency == self.rate.terms.source_currency
            && self.request.target_currency == self.rate.terms.target_currency
            && calculate(
                self.request.source,
                self.request.target_currency,
                self.rate.terms.rate,
                self.request.rounding,
            )
            .ok()
            .as_ref()
                == Some(&self.calculation)
            && self.audit.created_at >= self.rate.published_at
            && self.expires_at > self.audit.created_at
            && self.expires_at <= self.rate.expires_at
            && self
                .audit
                .created_at
                .checked_add_signed(chrono::Duration::seconds(i64::from(
                    self.request.ttl_seconds,
                )))
                .is_some_and(|v| self.expires_at == v.min(self.rate.expires_at))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordConversion {
    pub quote_id: Uuid,
    pub source_account_id: Uuid,
    pub target_account_id: Uuid,
    pub actual_source: Money,
    pub actual_target: Money,
    /// Independently verified external evidence; only an opaque source/reference.
    pub evidence_source: String,
    pub evidence_ref: String,
    pub occurred_at: DateTime<Utc>,
}
impl RecordConversion {
    pub fn validate(&self) -> bool {
        !self.quote_id.is_nil()
            && !self.source_account_id.is_nil()
            && !self.target_account_id.is_nil()
            && self.source_account_id != self.target_account_id
            && self.actual_source.currency != self.actual_target.currency
            && self.actual_source.amount_minor.get() > 0
            && self.actual_target.amount_minor.get() > 0
            && valid_idempotency_key(&self.evidence_source)
            && self.evidence_source.len() <= 64
            && valid_idempotency_key(&self.evidence_ref)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversion {
    pub id: Uuid,
    pub request: RecordConversion,
    pub source_clearing_id: Uuid,
    pub target_clearing_id: Uuid,
    pub source_journal_id: Uuid,
    pub target_journal_id: Uuid,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverseConversion {
    pub reason_ref: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reversal {
    pub id: Uuid,
    pub conversion_id: Uuid,
    pub reason_ref: String,
    pub source_journal_id: Uuid,
    pub target_journal_id: Uuid,
    pub audit: AuditStamp,
}
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    fn rate(n: i64, d: i64) -> RateValue {
        RateValue {
            numerator: MinorUnits::new(n).unwrap(),
            denominator: MinorUnits::new(d).unwrap(),
        }
    }
    fn money(n: i64, currency: Currency) -> Money {
        Money {
            amount_minor: MinorUnits::new(n).unwrap(),
            currency,
        }
    }
    #[test]
    fn exact_cross_exponent_and_ties() {
        let usd = Currency::Usd;
        let jpy = Currency::Jpy;
        let kwd = Currency::Kwd;
        assert_eq!(
            calculate(money(123, usd), jpy, rate(100, 1), Rounding::HalfEven)
                .unwrap()
                .target,
            money(123, jpy)
        );
        assert_eq!(
            calculate(money(1, jpy), kwd, rate(1, 2), Rounding::HalfEven)
                .unwrap()
                .target,
            money(500, kwd)
        );
        let x = calculate(money(5, usd), Currency::Eur, rate(1, 2), Rounding::HalfEven).unwrap();
        assert_eq!(x.target.amount_minor.get(), 2);
        assert_eq!(x.residual.numerator, "100");
        let x = calculate(money(7, usd), Currency::Eur, rate(1, 2), Rounding::HalfEven).unwrap();
        assert_eq!(x.target.amount_minor.get(), 4);
        assert_eq!(x.residual.numerator, "-100");
        assert_eq!(
            calculate(money(5, usd), Currency::Eur, rate(1, 2), Rounding::Up)
                .unwrap()
                .target
                .amount_minor
                .get(),
            3
        );
        assert_eq!(
            calculate(money(7, usd), Currency::Eur, rate(1, 2), Rounding::Down)
                .unwrap()
                .target
                .amount_minor
                .get(),
            3
        );
    }
    #[test]
    fn reject_invalid_zero_and_overflow() {
        assert!(!rate(2, 4).validate());
        assert!(!rate(0, 1).validate());
        assert!(!rate(MAX_RATE_COMPONENT + 1, 1).validate());
        assert!(calculate(
            money(1, Currency::Usd),
            Currency::Usd,
            rate(1, 1),
            Rounding::Down
        )
        .is_err());
        assert!(calculate(
            money(1, Currency::Usd),
            Currency::Jpy,
            rate(1, 1),
            Rounding::Down
        )
        .is_err());
        assert!(calculate(
            money(i64::MAX, Currency::Jpy),
            Currency::Kwd,
            rate(MAX_RATE_COMPONENT, 1),
            Rounding::Up
        )
        .is_err());
        assert_eq!(
            calculate(
                money(i64::MAX, Currency::Usd),
                Currency::Eur,
                rate(1, 1),
                Rounding::HalfEven
            )
            .unwrap()
            .target
            .amount_minor
            .get(),
            i64::MAX
        );
    }
    proptest! {
        #[test]
        fn rounding_residual_conserves_exact_value(amount in 1i64..1_000_000_000, n in 1i64..10000,d in 1i64..10000) {
            let g=gcd(n,d); let rate=rate(n/g,d/g);
            for rounding in [Rounding::HalfEven,Rounding::Down,Rounding::Up] {
                if let Ok(c)=calculate(money(amount,Currency::Usd),Currency::Kwd,rate,rounding){
                    let den=c.residual.denominator.parse::<i128>().unwrap();
                    let rem=c.residual.numerator.parse::<i128>().unwrap();
                    prop_assert_eq!(i128::from(c.target.amount_minor.get())*den+rem,i128::from(amount)*i128::from(n/g)*1000);
                    match rounding {
                        Rounding::Down=>prop_assert!(rem>=0 && rem<den),
                        Rounding::Up=>prop_assert!(rem<=0 && rem> -den),
                        Rounding::HalfEven=>{prop_assert!(rem.abs()*2<=den);if rem.abs()*2==den {prop_assert_eq!(c.target.amount_minor.get()%2,0);}}
                    }
                }
            }
        }
    }
}
