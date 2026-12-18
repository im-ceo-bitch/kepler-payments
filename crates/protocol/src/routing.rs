//! Exact, deterministic routing inputs and audit DTOs. No credentials, network or merchant balances.
use crate::{Action, Environment, Method, ProtocolError, Route};
use chrono::{DateTime, Utc};
use kepler_payments_domain::{lifecycle::valid_reference, Currency, MinorUnits, Money};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_ROUTES: usize = 128;
pub const MAX_EXCLUSIONS: usize = 16;
pub fn country_valid(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase())
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub country: String,
    pub method: Method,
    pub require_partial_capture: bool,
    pub max_risk_bps: u16,
    #[serde(default)]
    pub exclude_routes: Vec<Uuid>,
}
impl PlanRequest {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !country_valid(&self.country)
            || self.max_risk_bps > 10_000
            || self.exclude_routes.len() > MAX_EXCLUSIONS
            || self
                .exclude_routes
                .iter()
                .enumerate()
                .any(|(i, id)| id.is_nil() || self.exclude_routes[..i].contains(id))
        {
            return Err(ProtocolError::Invalid);
        }
        Ok(())
    }
    pub fn same_context(&self, other: &Self) -> bool {
        self.country == other.country
            && self.method == other.method
            && self.require_partial_capture == other.require_partial_capture
            && self.max_risk_bps == other.max_risk_bps
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub country: String,
    pub method: Method,
    pub currency: Currency,
    pub enabled: bool,
    pub minimum: MinorUnits,
    pub maximum: MinorUnits,
    pub fixed_fee_minor: MinorUnits,
    pub fee_bps: u16,
    pub risk_bps: u16,
    /// Smaller is preferred; not an override of safety gates.
    pub priority: u16,
    pub contract_ref: String,
}
impl Policy {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !country_valid(&self.country)
            || self.minimum.get() == 0
            || self.minimum > self.maximum
            || self.fixed_fee_minor >= self.minimum
            || self.fee_bps > 10_000
            || self.risk_bps > 10_000
            || self.priority > 1000
            || !valid_reference(&self.contract_ref)
        {
            return Err(ProtocolError::Invalid);
        }
        Ok(())
    }
    /// Conservative quoted cost; round the percentage fee UP to the next minor unit.
    /// This is a routing estimate, never an actual fee or accounting entry.
    pub fn estimate_fee(&self, money: Money) -> Result<MinorUnits, ProtocolError> {
        self.validate()?;
        if money.currency != self.currency
            || money.amount_minor < self.minimum
            || money.amount_minor > self.maximum
        {
            return Err(ProtocolError::Unsupported);
        }
        let n = i128::from(money.amount_minor.get()) * i128::from(self.fee_bps);
        let fee = (n + 9999) / 10000 + i128::from(self.fixed_fee_minor.get());
        MinorUnits::new(i64::try_from(fee).map_err(|_| ProtocolError::Invalid)?)
            .map_err(|_| ProtocolError::Invalid)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Degraded,
    Unavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthReport {
    pub availability: Availability,
    pub latency_ms: u32,
    pub ttl_seconds: u32,
    pub source_ref: String,
}
impl HealthReport {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.latency_ms > 120000
            || !(30..=900).contains(&self.ttl_seconds)
            || !valid_reference(&self.source_ref)
        {
            return Err(ProtocolError::Invalid);
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyVersion {
    pub id: Uuid,
    pub revision: i64,
    pub policy: Policy,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthVersion {
    pub id: Uuid,
    pub revision: i64,
    pub observed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub health: HealthReport,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Statistics {
    pub authorizations: i64,
    pub confirmed: i64,
    pub mean_latency_ms: Option<i64>,
    pub circuit_open: bool,
}
impl Statistics {
    pub fn success_bps(self) -> Result<i64, ProtocolError> {
        if self.authorizations < 0
            || self.confirmed < 0
            || self.confirmed > self.authorizations
            || self
                .mean_latency_ms
                .is_some_and(|x| !(0..=120000).contains(&x))
        {
            return Err(ProtocolError::Invalid);
        }
        // Five prior successes / ten virtual samples; does not misrepresent missing data as observed success.
        Ok(
            (((i128::from(self.confirmed) + 5) * 10_000) / (i128::from(self.authorizations) + 10))
                as i64,
        )
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    Excluded,
    Disabled,
    EnvironmentMismatch,
    CapabilityMissing,
    PolicyMissing,
    PolicyDisabled,
    AmountLimit,
    RiskLimit,
    FeeExceedsAmount,
    HealthMissing,
    HealthExpired,
    Unavailable,
    CircuitOpen,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub route_id: Uuid,
    pub policy: Option<PolicyVersion>,
    pub health: Option<HealthVersion>,
    pub statistics: Statistics,
    pub rejection: Option<Rejection>,
    pub estimated_fee_minor: Option<MinorUnits>,
    pub smoothed_success_bps: Option<i64>,
    pub score: Option<i64>,
}
pub struct Evaluation<'a> {
    pub route: &'a Route,
    pub disabled: bool,
    pub request: &'a PlanRequest,
    pub money: Money,
    pub environment: Environment,
    pub now: DateTime<Utc>,
    pub policy: Option<PolicyVersion>,
    pub health: Option<HealthVersion>,
    pub statistics: Statistics,
}
pub fn evaluate(input: Evaluation<'_>) -> Result<Candidate, ProtocolError> {
    let Evaluation {
        route,
        disabled,
        request,
        money,
        environment,
        now,
        policy,
        health,
        statistics,
    } = input;
    route.validate()?;
    request.validate()?;
    let mut out = Candidate {
        route_id: route.id,
        policy,
        health,
        statistics,
        rejection: None,
        estimated_fee_minor: None,
        smoothed_success_bps: None,
        score: None,
    };
    let reason = if request.exclude_routes.contains(&route.id) {
        Some(Rejection::Excluded)
    } else if disabled {
        Some(Rejection::Disabled)
    } else if route.manifest.environment != environment {
        Some(Rejection::EnvironmentMismatch)
    } else if route
        .manifest
        .require(Action::Authorize, request.method, money, false, true)
        .is_err()
        || route
            .manifest
            .require(
                Action::Capture,
                request.method,
                money,
                request.require_partial_capture,
                true,
            )
            .is_err()
        || route
            .manifest
            .require(Action::Cancel, request.method, money, false, true)
            .is_err()
    {
        Some(Rejection::CapabilityMissing)
    } else if let Some(p) = &out.policy {
        p.policy.validate()?;
        if p.policy.country != request.country
            || p.policy.method != request.method
            || p.policy.currency != money.currency
        {
            return Err(ProtocolError::Mismatch);
        }
        if !p.policy.enabled {
            Some(Rejection::PolicyDisabled)
        } else if money.amount_minor < p.policy.minimum || money.amount_minor > p.policy.maximum {
            Some(Rejection::AmountLimit)
        } else if p.policy.risk_bps > request.max_risk_bps {
            Some(Rejection::RiskLimit)
        } else {
            match p.policy.estimate_fee(money) {
                Ok(fee) if fee < money.amount_minor => {
                    out.estimated_fee_minor = Some(fee);
                    None
                }
                _ => Some(Rejection::FeeExceedsAmount),
            }
        }
    } else {
        Some(Rejection::PolicyMissing)
    };
    if let Some(r) = reason {
        out.rejection = Some(r);
        return Ok(out);
    }
    let Some(h) = &out.health else {
        out.rejection = Some(Rejection::HealthMissing);
        return Ok(out);
    };
    h.health.validate()?;
    if h.expires_at <= now || h.observed_at > now {
        out.rejection = Some(Rejection::HealthExpired);
        return Ok(out);
    }
    if h.health.availability == Availability::Unavailable {
        out.rejection = Some(Rejection::Unavailable);
        return Ok(out);
    }
    if statistics.circuit_open {
        out.rejection = Some(Rejection::CircuitOpen);
        return Ok(out);
    }
    let success = statistics.success_bps()?;
    let p = &out.policy.as_ref().ok_or(ProtocolError::Invalid)?.policy;
    let amount = i128::from(money.amount_minor.get());
    let fee = i128::from(out.estimated_fee_minor.ok_or(ProtocolError::Invalid)?.get());
    let fee_bps = ((fee * 10000 + amount - 1) / amount) as i64;
    let latency = statistics
        .mean_latency_ms
        .unwrap_or(i64::from(h.health.latency_ms))
        .min(10000);
    let degradation = if h.health.availability == Availability::Degraded {
        3000
    } else {
        0
    };
    out.smoothed_success_bps = Some(success);
    out.score = Some(
        4 * fee_bps
            + 3 * (10000 - success)
            + 5 * i64::from(p.risk_bps)
            + latency / 10
            + 10 * i64::from(p.priority)
            + degradation,
    );
    Ok(out)
}
pub fn select(candidates: &[Candidate]) -> Option<Uuid> {
    candidates
        .iter()
        .filter_map(|c| {
            c.score
                .filter(|_| c.rejection.is_none())
                .map(|s| (s, c.route_id))
        })
        .min()
        .map(|(_, id)| id)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub id: Uuid,
    pub intent_id: Uuid,
    pub operation_id: Uuid,
    pub revision: i64,
    pub request: PlanRequest,
    pub money: Money,
    pub environment: Environment,
    pub created_at: DateTime<Utc>,
    pub selected_route_id: Option<Uuid>,
    pub candidates: Vec<Candidate>,
}

/// A checkout token explicitly scoped to a single planning revision and provider route.
/// This is an in-process guard, not a cryptographic assertion from the provider;
/// checkout must obtain the token using that provider's account.
pub struct RoutedInstrument {
    route_id: Uuid,
    decision_id: Uuid,
    instrument: crate::InstrumentRef,
}
impl RoutedInstrument {
    pub fn new(
        route_id: Uuid,
        decision_id: Uuid,
        instrument: crate::InstrumentRef,
    ) -> Result<Self, ProtocolError> {
        if route_id.is_nil() || decision_id.is_nil() {
            return Err(ProtocolError::Invalid);
        }
        Ok(Self {
            route_id,
            decision_id,
            instrument,
        })
    }
    pub fn into_inner(
        self,
        route_id: Uuid,
        decision_id: Option<Uuid>,
    ) -> Result<crate::InstrumentRef, ProtocolError> {
        if self.route_id != route_id || Some(self.decision_id) != decision_id {
            return Err(ProtocolError::Mismatch);
        }
        Ok(self.instrument)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, Manifest, VERSION};
    fn fixture() -> (Route, PlanRequest, Money, PolicyVersion, HealthVersion) {
        let money = Money {
            amount_minor: MinorUnits::new(10001).unwrap(),
            currency: Currency::Usd,
        };
        let route = Route {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            account_ref: "fixture".into(),
            manifest: Manifest {
                protocol_version: VERSION,
                adapter: "fixture".into(),
                environment: Environment::Sandbox,
                capabilities: [Action::Authorize, Action::Capture, Action::Cancel]
                    .into_iter()
                    .map(|action| Capability {
                        action,
                        method: Method::Card,
                        currency: Currency::Usd,
                        minimum: MinorUnits::new(1).unwrap(),
                        maximum: MinorUnits::new(i64::MAX).unwrap(),
                        partial: action == Action::Capture,
                        lookup: true,
                    })
                    .collect(),
            },
        };
        let req = PlanRequest {
            country: "UZ".into(),
            method: Method::Card,
            require_partial_capture: true,
            max_risk_bps: 1000,
            exclude_routes: vec![],
        };
        let policy = PolicyVersion {
            id: Uuid::new_v4(),
            revision: 1,
            policy: Policy {
                country: "UZ".into(),
                method: Method::Card,
                currency: Currency::Usd,
                enabled: true,
                minimum: MinorUnits::new(100).unwrap(),
                maximum: MinorUnits::new(i64::MAX).unwrap(),
                fixed_fee_minor: MinorUnits::new(10).unwrap(),
                fee_bps: 125,
                risk_bps: 100,
                priority: 0,
                contract_ref: "fixture".into(),
            },
        };
        let now = Utc::now();
        let health = HealthVersion {
            id: Uuid::new_v4(),
            revision: 1,
            observed_at: now,
            expires_at: now + chrono::Duration::seconds(60),
            health: HealthReport {
                availability: Availability::Available,
                latency_ms: 100,
                ttl_seconds: 60,
                source_ref: "fixture".into(),
            },
        };
        (route, req, money, policy, health)
    }
    #[test]
    fn exact_fee_and_overflow_boundaries() {
        let (_, _, money, mut p, _) = fixture();
        assert_eq!(p.policy.estimate_fee(money).unwrap().get(), 136);
        let max = Money {
            amount_minor: MinorUnits::new(i64::MAX).unwrap(),
            currency: Currency::Usd,
        };
        p.policy.fee_bps = 10000;
        assert!(p.policy.estimate_fee(max).is_err());
        p.policy.fixed_fee_minor = MinorUnits::new(0).unwrap();
        assert_eq!(p.policy.estimate_fee(max).unwrap(), max.amount_minor);
    }
    #[test]
    fn eligibility_fail_closed_and_weighted_selection() {
        let (r, req, money, p, h) = fixture();
        let now = h.observed_at;
        let eval = |route: &Route,
                    req: &PlanRequest,
                    policy: Option<PolicyVersion>,
                    health: Option<HealthVersion>,
                    stat: Statistics,
                    env,
                    disabled| {
            evaluate(Evaluation {
                route,
                disabled,
                request: req,
                money,
                environment: env,
                now,
                policy,
                health,
                statistics: stat,
            })
            .unwrap()
        };
        let stat = Statistics::default();
        let candidate = eval(
            &r,
            &req,
            Some(p.clone()),
            Some(h.clone()),
            stat,
            Environment::Sandbox,
            false,
        );
        assert_eq!(candidate.smoothed_success_bps, Some(5000));
        assert_eq!(candidate.rejection, None);
        assert_eq!(
            eval(
                &r,
                &req,
                None,
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::PolicyMissing)
        );
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                None,
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::HealthMissing)
        );
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                Some(h.clone()),
                stat,
                Environment::Live,
                false
            )
            .rejection,
            Some(Rejection::EnvironmentMismatch)
        );
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                true
            )
            .rejection,
            Some(Rejection::Disabled)
        );
        let mut expired = h.clone();
        expired.expires_at = now;
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                Some(expired),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::HealthExpired)
        );
        let mut down = h.clone();
        down.health.availability = Availability::Unavailable;
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                Some(down),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::Unavailable)
        );
        assert_eq!(
            eval(
                &r,
                &req,
                Some(p.clone()),
                Some(h.clone()),
                Statistics {
                    circuit_open: true,
                    ..stat
                },
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::CircuitOpen)
        );
        let mut risky = p.clone();
        risky.policy.risk_bps = 1001;
        assert_eq!(
            eval(
                &r,
                &req,
                Some(risky),
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::RiskLimit)
        );
        let mut limited = p.clone();
        limited.policy.maximum = MinorUnits::new(1000).unwrap();
        assert_eq!(
            eval(
                &r,
                &req,
                Some(limited),
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::AmountLimit)
        );
        let mut bad = r.clone();
        bad.manifest
            .capabilities
            .iter_mut()
            .find(|c| c.action == Action::Capture)
            .unwrap()
            .partial = false;
        assert_eq!(
            eval(
                &bad,
                &req,
                Some(p.clone()),
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::CapabilityMissing)
        );
        let mut excluded = req.clone();
        excluded.exclude_routes.push(r.id);
        assert_eq!(
            eval(
                &r,
                &excluded,
                Some(p.clone()),
                Some(h.clone()),
                stat,
                Environment::Sandbox,
                false
            )
            .rejection,
            Some(Rejection::Excluded)
        );
        let reliable = eval(
            &r,
            &req,
            Some(p),
            Some(h),
            Statistics {
                authorizations: 100,
                confirmed: 99,
                mean_latency_ms: Some(100),
                circuit_open: false,
            },
            Environment::Sandbox,
            false,
        );
        assert!(reliable.score < candidate.score);
        let mut alt = candidate.clone();
        alt.route_id = Uuid::new_v4();
        assert_eq!(
            select(&[alt.clone(), candidate.clone()]),
            Some(alt.route_id.min(candidate.route_id))
        );
        assert_eq!(
            select(&[candidate, alt.clone()]),
            Some(alt.route_id.min(r.id))
        );
    }
    #[test]
    fn routed_token_cannot_cross_decisions_or_routes() {
        let route = Uuid::new_v4();
        let plan = Uuid::new_v4();
        let token = || {
            RoutedInstrument::new(
                route,
                plan,
                crate::InstrumentRef::new("tok_fixture".into()).unwrap(),
            )
            .unwrap()
        };
        assert!(token().into_inner(Uuid::new_v4(), Some(plan)).is_err());
        assert!(token().into_inner(route, Some(Uuid::new_v4())).is_err());
        assert_eq!(
            token().into_inner(route, Some(plan)).unwrap().expose(),
            "tok_fixture"
        );
    }
}
