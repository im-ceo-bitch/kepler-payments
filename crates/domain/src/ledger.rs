//! Exact, single-currency double-entry primitives. No funds movement.
use crate::{valid_idempotency_key, Currency, MinorUnits};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountClass {
    Asset,
    Liability,
    Equity,
    Revenue,
    Expense,
}
impl AccountClass {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Liability => "liability",
            Self::Equity => "equity",
            Self::Revenue => "revenue",
            Self::Expense => "expense",
        }
    }
    pub const fn normal_side(self) -> Side {
        match self {
            Self::Asset | Self::Expense => Side::Debit,
            _ => Side::Credit,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Debit,
    Credit,
}
impl Side {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Debit => "debit",
            Self::Credit => "credit",
        }
    }
    pub const fn opposite(self) -> Self {
        match self {
            Self::Debit => Self::Credit,
            Self::Credit => Self::Debit,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAccount {
    pub code: String,
    pub class: AccountClass,
    pub currency: Currency,
    pub counterparty_id: Option<Uuid>,
}
impl CreateAccount {
    pub fn validate(&self) -> bool {
        valid_idempotency_key(&self.code)
            && self.code.len() <= 64
            && self.counterparty_id.is_none_or(|v| !v.is_nil())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditStamp {
    pub actor_id: Uuid,
    pub correlation_id: Uuid,
    pub request_id: Uuid,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: Uuid,
    pub definition: CreateAccount,
    pub audit: AuditStamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub account_id: Uuid,
    pub side: Side,
    pub amount_minor: MinorUnits,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostJournal {
    pub currency: Currency,
    pub source_system: String,
    pub source_event_id: String,
    pub reference_id: Option<Uuid>,
    pub reversal_of: Option<Uuid>,
    pub lines: Vec<Line>,
}
impl PostJournal {
    pub fn validate(&self) -> bool {
        if !(2..=64).contains(&self.lines.len())
            || self.source_system.len() > 64
            || !valid_idempotency_key(&self.source_system)
            || !valid_idempotency_key(&self.source_event_id)
            || self.reference_id.is_some_and(|v| v.is_nil())
            || self.reversal_of.is_some_and(|v| v.is_nil())
        {
            return false;
        }
        let mut seen = HashSet::new();
        let (mut debit, mut credit) = (0i128, 0i128);
        for l in &self.lines {
            if l.account_id.is_nil() || !seen.insert(l.account_id) || l.amount_minor.get() == 0 {
                return false;
            }
            match l.side {
                Side::Debit => debit += i128::from(l.amount_minor.get()),
                Side::Credit => credit += i128::from(l.amount_minor.get()),
            }
        }
        debit == credit && debit > 0
    }
    /// Line order is not financially significant. Canonicalize before hashing.
    pub fn canonical(&self) -> Self {
        let mut v = self.clone();
        v.lines.sort_unstable_by_key(|l| l.account_id);
        v
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub id: Uuid,
    pub posting: PostJournal,
    pub audit: AuditStamp,
}
/// Exact signed decimal strings, since lifetime totals can exceed i64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balance {
    pub account_id: Uuid,
    pub currency: Currency,
    pub normal_side: Side,
    pub debit_minor: String,
    pub credit_minor: String,
    pub net_minor: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialBalance {
    pub currency: Currency,
    pub debit_minor: String,
    pub credit_minor: String,
    pub balanced: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    fn journal(a: i64, b: i64) -> PostJournal {
        PostJournal {
            currency: Currency::Usd,
            source_system: "test".into(),
            source_event_id: "1".into(),
            reference_id: None,
            reversal_of: None,
            lines: vec![
                Line {
                    account_id: Uuid::new_v4(),
                    side: Side::Debit,
                    amount_minor: MinorUnits::new(a).unwrap(),
                },
                Line {
                    account_id: Uuid::new_v4(),
                    side: Side::Credit,
                    amount_minor: MinorUnits::new(b).unwrap(),
                },
            ],
        }
    }
    #[test]
    fn invalid_and_canonical() {
        assert!(!journal(0, 0).validate());
        assert!(!journal(1, 2).validate());
        let mut j = journal(i64::MAX, i64::MAX);
        assert!(j.validate());
        let canonical = j.canonical();
        j.lines.reverse();
        assert_eq!(canonical, j.canonical());
        j.lines[0].account_id = j.lines[1].account_id;
        assert!(!j.validate());
    }
    #[test]
    fn totals_wider_than_i64() {
        let mut j = journal(i64::MAX, i64::MAX);
        j.lines.extend(journal(i64::MAX, i64::MAX).lines);
        assert!(j.validate());
    }
    proptest! {
        #[test]
        fn exact_balance(a in 1i64..=i64::MAX,b in 1i64..=i64::MAX) { prop_assert_eq!(journal(a,b).validate(), a==b); }
    }
}
