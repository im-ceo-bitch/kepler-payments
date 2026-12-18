//! Deterministic payment lifecycle. Provider execution is deliberately outside this module.
use crate::{MinorUnits, Money};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Draft,
    AwaitingAuthorization,
    RequiresAction,
    Authorized,
    PartiallyCaptured,
    Captured,
    Declined,
    Expired,
    Canceled,
    PartiallyCapturedClosed,
    CapturePending,
    CancelPending,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Authorize,
    Capture,
    Cancel,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    InFlight,
    RequiresAction,
    Unknown,
    Succeeded,
    Failed,
}
impl Phase {
    pub const fn active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::InFlight | Self::RequiresAction | Self::Unknown
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub id: Uuid,
    pub kind: OperationKind,
    pub money: Money,
    pub phase: Phase,
    pub provider_route: Option<String>,
    pub provider_operation_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub intent_id: Uuid,
    pub revision: i64,
    pub money: Money,
    pub status: Status,
    pub authorized_minor: MinorUnits,
    pub captured_minor: MinorUnits,
    pub released_minor: MinorUnits,
    pub last_operation: Option<Operation>,
    pub authorization_provider_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Authorize {},
    Capture { money: Money },
    Cancel {},
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    RequiresAction,
    Confirmed,
    Rejected,
    Expired,
}
/// Only the future verified provider integration may construct and submit this evidence.
/// A rejection means definitive proof that this particular operation had no financial effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub provider_route: String,
    pub evidence_id: String,
    pub provider_operation_id: String,
    pub operation_id: Uuid,
    pub money: Money,
    pub outcome: Outcome,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("invalid operation or amount")]
    Invalid,
    #[error("payment state does not allow this operation")]
    Conflict,
}
fn minor(n: i64) -> Result<MinorUnits, TransitionError> {
    MinorUnits::new(n).map_err(|_| TransitionError::Invalid)
}
pub fn valid_reference(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
impl Snapshot {
    pub fn new(intent_id: Uuid, money: Money) -> Self {
        let zero = MinorUnits::new(0).expect("zero is valid");
        Self {
            intent_id,
            revision: 0,
            money,
            status: Status::Draft,
            authorized_minor: zero,
            captured_minor: zero,
            released_minor: zero,
            last_operation: None,
            authorization_provider_id: None,
        }
    }
    pub fn remaining(&self) -> Result<i64, TransitionError> {
        let n = self
            .authorized_minor
            .get()
            .checked_sub(self.captured_minor.get())
            .and_then(|x| x.checked_sub(self.released_minor.get()))
            .ok_or(TransitionError::Invalid)?;
        if n < 0 {
            return Err(TransitionError::Invalid);
        }
        Ok(n)
    }
    fn advance(&mut self) -> Result<(), TransitionError> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(TransitionError::Invalid)?;
        Ok(())
    }
    fn stable_status(&self) -> Result<Status, TransitionError> {
        let captured = self.captured_minor.get();
        let released = self.released_minor.get();
        let remaining = self.remaining()?;
        Ok(if captured == self.money.amount_minor.get() {
            Status::Captured
        } else if captured > 0 && remaining == 0 {
            Status::PartiallyCapturedClosed
        } else if captured > 0 {
            Status::PartiallyCaptured
        } else if released > 0 {
            Status::Canceled
        } else if self.authorized_minor.get() > 0 {
            Status::Authorized
        } else {
            Status::Draft
        })
    }
    pub fn command(&self, command: &Command, operation_id: Uuid) -> Result<Self, TransitionError> {
        if operation_id.is_nil() {
            return Err(TransitionError::Invalid);
        }
        if self
            .last_operation
            .as_ref()
            .is_some_and(|o| o.phase.active())
        {
            return Err(TransitionError::Conflict);
        }
        let mut next = self.clone();
        let (kind, amount, phase, status) = match command {
            Command::Authorize {} if self.status == Status::Draft => (
                OperationKind::Authorize,
                self.money.amount_minor.get(),
                Phase::Queued,
                Status::AwaitingAuthorization,
            ),
            Command::Capture { money }
                if matches!(self.status, Status::Authorized | Status::PartiallyCaptured) =>
            {
                if money.currency != self.money.currency
                    || money.amount_minor.get() == 0
                    || money.amount_minor.get() > self.remaining()?
                {
                    return Err(TransitionError::Invalid);
                }
                (
                    OperationKind::Capture,
                    money.amount_minor.get(),
                    Phase::Queued,
                    Status::CapturePending,
                )
            }
            Command::Cancel {} if self.status == Status::Draft => {
                (OperationKind::Cancel, 0, Phase::Succeeded, Status::Canceled)
            }
            Command::Cancel {}
                if matches!(self.status, Status::Authorized | Status::PartiallyCaptured) =>
            {
                (
                    OperationKind::Cancel,
                    self.remaining()?,
                    Phase::Queued,
                    Status::CancelPending,
                )
            }
            _ => return Err(TransitionError::Conflict),
        };
        // All later operations remain pinned to the original successful authorization route.
        let route = self
            .last_operation
            .as_ref()
            .and_then(|o| o.provider_route.clone());
        next.last_operation = Some(Operation {
            id: operation_id,
            kind,
            money: Money {
                amount_minor: minor(amount)?,
                currency: self.money.currency,
            },
            phase,
            provider_route: route,
            provider_operation_id: None,
        });
        next.status = status;
        next.advance()?;
        Ok(next)
    }
    pub fn claim(&self, id: Uuid, route: &str) -> Result<Self, TransitionError> {
        if !valid_reference(route) {
            return Err(TransitionError::Invalid);
        }
        let mut next = self.clone();
        let op = next
            .last_operation
            .as_mut()
            .filter(|o| o.id == id && o.phase == Phase::Queued)
            .ok_or(TransitionError::Conflict)?;
        if op.provider_route.as_ref().is_some_and(|r| r != route) {
            return Err(TransitionError::Conflict);
        }
        op.provider_route = Some(route.to_owned());
        op.phase = Phase::InFlight;
        next.advance()?;
        Ok(next)
    }
    pub fn unknown(&self, id: Uuid) -> Result<Self, TransitionError> {
        let mut next = self.clone();
        let op = next
            .last_operation
            .as_mut()
            .filter(|o| o.id == id && matches!(o.phase, Phase::InFlight | Phase::RequiresAction))
            .ok_or(TransitionError::Conflict)?;
        op.phase = Phase::Unknown;
        next.status = Status::Unknown;
        next.advance()?;
        Ok(next)
    }
    pub fn resolve(&self, evidence: &Evidence) -> Result<Self, TransitionError> {
        if !valid_reference(&evidence.provider_route)
            || !valid_reference(&evidence.evidence_id)
            || !valid_reference(&evidence.provider_operation_id)
        {
            return Err(TransitionError::Invalid);
        }
        let mut next = self.clone();
        let op = next
            .last_operation
            .as_mut()
            .filter(|o| {
                o.id == evidence.operation_id
                    && matches!(
                        o.phase,
                        Phase::InFlight | Phase::RequiresAction | Phase::Unknown
                    )
            })
            .ok_or(TransitionError::Conflict)?;
        if op.provider_route.as_deref() != Some(evidence.provider_route.as_str())
            || op.money != evidence.money
        {
            return Err(TransitionError::Invalid);
        }
        if op
            .provider_operation_id
            .as_ref()
            .is_some_and(|id| id != &evidence.provider_operation_id)
        {
            return Err(TransitionError::Conflict);
        }
        op.provider_operation_id = Some(evidence.provider_operation_id.clone());
        let amount = op.money.amount_minor.get();
        let kind = op.kind;
        match evidence.outcome {
            Outcome::RequiresAction => {
                if kind != OperationKind::Authorize
                    || !matches!(op.phase, Phase::InFlight | Phase::Unknown)
                {
                    return Err(TransitionError::Conflict);
                }
                op.phase = Phase::RequiresAction;
                next.status = Status::RequiresAction;
            }
            Outcome::Confirmed => {
                op.phase = Phase::Succeeded;
                match kind {
                    OperationKind::Authorize => {
                        next.authorized_minor = minor(amount)?;
                        next.authorization_provider_id =
                            Some(evidence.provider_operation_id.clone());
                    }
                    OperationKind::Capture => {
                        next.captured_minor = minor(
                            next.captured_minor
                                .get()
                                .checked_add(amount)
                                .ok_or(TransitionError::Invalid)?,
                        )?
                    }
                    OperationKind::Cancel => {
                        next.released_minor = minor(
                            next.released_minor
                                .get()
                                .checked_add(amount)
                                .ok_or(TransitionError::Invalid)?,
                        )?
                    }
                }
                next.status = next.stable_status()?;
            }
            Outcome::Expired => {
                if kind != OperationKind::Authorize {
                    return Err(TransitionError::Conflict);
                }
                op.phase = Phase::Failed;
                next.status = Status::Expired;
            }
            Outcome::Rejected => {
                op.phase = Phase::Failed;
                next.status = if kind == OperationKind::Authorize {
                    Status::Declined
                } else {
                    next.stable_status()?
                };
            }
        }
        next.advance()?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Currency;
    use proptest::prelude::*;
    fn money(amount: i64) -> Money {
        Money {
            currency: Currency::Usd,
            amount_minor: minor(amount).unwrap(),
        }
    }
    fn resolve(s: &Snapshot, outcome: Outcome) -> Snapshot {
        let o = s.last_operation.as_ref().unwrap();
        s.resolve(&Evidence {
            provider_route: "bank-account-1".into(),
            evidence_id: "event-1".into(),
            provider_operation_id: "external-1".into(),
            operation_id: o.id,
            money: o.money,
            outcome,
        })
        .unwrap()
    }
    fn claimed(s: &Snapshot, c: Command) -> Snapshot {
        let id = Uuid::new_v4();
        s.command(&c, id)
            .unwrap()
            .claim(id, "bank-account-1")
            .unwrap()
    }
    #[test]
    fn unknown_blocks_all_commands_and_redispatch() {
        let s = claimed(
            &Snapshot::new(Uuid::new_v4(), money(100)),
            Command::Authorize {},
        );
        let id = s.last_operation.as_ref().unwrap().id;
        let unknown = s.unknown(id).unwrap();
        assert_eq!(unknown.status, Status::Unknown);
        for c in [
            Command::Authorize {},
            Command::Cancel {},
            Command::Capture { money: money(1) },
        ] {
            assert!(unknown.command(&c, Uuid::new_v4()).is_err());
        }
        assert!(unknown.claim(id, "bank-account-1").is_err());
        assert!(unknown.claim(id, "bank-account-2").is_err());
        assert_eq!(
            resolve(&unknown, Outcome::Confirmed).status,
            Status::Authorized
        );
    }
    #[test]
    fn partial_capture_then_release_remainder() {
        let s = resolve(
            &claimed(
                &Snapshot::new(Uuid::new_v4(), money(100)),
                Command::Authorize {},
            ),
            Outcome::Confirmed,
        );
        assert!(s
            .command(&Command::Capture { money: money(101) }, Uuid::new_v4())
            .is_err());
        let s = resolve(
            &claimed(&s, Command::Capture { money: money(60) }),
            Outcome::Confirmed,
        );
        assert_eq!(s.status, Status::PartiallyCaptured);
        let s = resolve(&claimed(&s, Command::Cancel {}), Outcome::Confirmed);
        assert_eq!(s.status, Status::PartiallyCapturedClosed);
        assert_eq!(s.captured_minor.get(), 60);
        assert_eq!(s.released_minor.get(), 40);
        assert!(s
            .command(&Command::Capture { money: money(1) }, Uuid::new_v4())
            .is_err());
    }
    #[test]
    fn rejected_capture_restores_authorization_and_requires_new_operation() {
        let s = resolve(
            &claimed(
                &Snapshot::new(Uuid::new_v4(), money(100)),
                Command::Authorize {},
            ),
            Outcome::Confirmed,
        );
        let s = resolve(
            &claimed(&s, Command::Capture { money: money(60) }),
            Outcome::Rejected,
        );
        assert_eq!(s.status, Status::Authorized);
        assert_eq!(s.captured_minor.get(), 0);
        assert!(s
            .command(&Command::Capture { money: money(100) }, Uuid::new_v4())
            .is_ok());
    }
    #[test]
    fn authentication_and_expiry_are_not_money_movement() {
        let s = claimed(
            &Snapshot::new(Uuid::new_v4(), money(100)),
            Command::Authorize {},
        );
        let action = resolve(&s, Outcome::RequiresAction);
        assert_eq!(action.status, Status::RequiresAction);
        assert_eq!(action.authorized_minor.get(), 0);
        assert!(action.command(&Command::Cancel {}, Uuid::new_v4()).is_err());
        let expired = resolve(&action, Outcome::Expired);
        assert_eq!(expired.status, Status::Expired);
        assert_eq!(expired.captured_minor.get(), 0);
        assert!(expired
            .command(&Command::Authorize {}, Uuid::new_v4())
            .is_err());
    }
    #[test]
    fn cancel_draft_never_claims_a_provider() {
        let s = Snapshot::new(Uuid::new_v4(), money(100));
        let id = Uuid::new_v4();
        let closed = s.command(&Command::Cancel {}, id).unwrap();
        assert_eq!(closed.status, Status::Canceled);
        assert!(closed.claim(id, "bank-account-1").is_err());
        assert!(closed
            .command(&Command::Authorize {}, Uuid::new_v4())
            .is_err());
        assert!(serde_json::from_str::<Command>(r#"{"kind":"authorize","amount":"5"}"#).is_err());
    }
    proptest! {
        #[test]
        fn capture_conserves_authorized_amount(total in 1i64..=i64::MAX, candidate in 1i64..=i64::MAX) {
            let amount=candidate.min(total);
            let s=resolve(&claimed(&Snapshot::new(Uuid::new_v4(),money(total)),Command::Authorize {}),Outcome::Confirmed);
            let s=resolve(&claimed(&s,Command::Capture{money:money(amount)}),Outcome::Confirmed);
            prop_assert_eq!(s.captured_minor.get(),amount);
            prop_assert_eq!(s.remaining().unwrap(),total-amount);
        }
    }
}
