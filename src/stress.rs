//! Deterministic `Decimal` stress-testing engine supporting full revaluation and
//! exact second-order Taylor approximations (`feature = "decimal"`, ADR 0005 §3).

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::greeks::UnitGreeks;
use crate::types::{InstrumentId, RejectReason, RiskError, UnderlyingId};

/// Per-underlying shock specification inside a [`StressScenario`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnderlyingShock {
    /// Fractional spot return `dS / S` (e.g., `-0.15` for `-15%`).
    pub spot_return: Decimal,
    /// Volatility point shift in vol points (e.g., `+5.0` for `+5` vol pts).
    pub vol_point_shift: Decimal,
}

/// Scenario definition for [`StressEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StressScenario {
    /// Unique deterministic scenario ID.
    pub scenario_id: u64,
    /// Shocks per underlying asset family.
    pub underlying_shocks: BTreeMap<UnderlyingId, UnderlyingShock>,
    /// Optional exact full-revaluation instrument prices `V_i(s)` supplied by host pricer.
    pub full_repriced_values: BTreeMap<InstrumentId, Decimal>,
}

/// Derivative position evaluated across stress grids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StressPosition {
    /// Instrument identifier.
    pub instrument_id: InstrumentId,
    /// Underlying asset family identifier.
    pub underlying_id: UnderlyingId,
    /// Signed open contracts `Q_c`.
    pub contracts: Decimal,
    /// Contract multiplier `M > 0`.
    pub multiplier: Decimal,
    /// Current unit mark/fair value `V_i(0)` used by full revaluation.
    pub current_value: Decimal,
    /// Current underlying spot price `S_u > 0` used by Taylor expansion.
    pub spot_price: Decimal,
    /// Unit Greeks used when full repriced value for `(instrument_id, scenario)` is absent.
    pub unit_greeks: UnitGreeks,
}

/// Deterministic portfolio stress report emitted by [`StressEngine::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StressReport {
    /// Maximum portfolio loss across all scenarios (`>= 0`, positive loss amount).
    pub worst_case_loss: Decimal,
    /// Scenario identifier producing `worst_case_loss` (lowest ID on tie).
    pub worst_scenario_id: Option<u64>,
    /// Signed PnL per scenario in `(scenario_id)` order.
    pub scenario_pnls: BTreeMap<u64, Decimal>,
    /// Worst-case loss attributed per underlying in the worst scenario.
    pub worst_scenario_by_underlying: BTreeMap<UnderlyingId, Decimal>,
}

/// Evaluates deterministic SPAN/TIMS-style stress scenarios using exact `Decimal` math.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StressEngine {
    scenarios: Vec<StressScenario>,
}

impl StressEngine {
    /// Constructs a [`StressEngine`] from declared scenarios.
    #[must_use]
    pub fn new(mut scenarios: Vec<StressScenario>) -> Self {
        scenarios.sort_by_key(|s| s.scenario_id);
        Self { scenarios }
    }

    fn position_scenario_pnl(
        pos: &StressPosition,
        scenario: &StressScenario,
    ) -> Result<Decimal, RiskError> {
        if pos.multiplier <= Decimal::ZERO || pos.spot_price <= Decimal::ZERO {
            return Err(RiskError::InvalidInput(
                "StressPosition requires positive multiplier and spot_price",
            ));
        }
        let scale = pos
            .contracts
            .checked_mul(pos.multiplier)
            .ok_or(RiskError::ArithmeticOverflow)?;

        if let Some(&repriced) = scenario.full_repriced_values.get(&pos.instrument_id) {
            let dv = repriced
                .checked_sub(pos.current_value)
                .ok_or(RiskError::ArithmeticOverflow)?;
            return scale.checked_mul(dv).ok_or(RiskError::ArithmeticOverflow);
        }

        let shock = scenario
            .underlying_shocks
            .get(&pos.underlying_id)
            .copied()
            .unwrap_or_default();
        let ds = pos
            .spot_price
            .checked_mul(shock.spot_return)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let dv = shock.vol_point_shift;
        let half = Decimal::new(5, 1);

        let g = &pos.unit_greeks;
        let first_s = g
            .delta
            .0
            .checked_mul(ds)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let second_s = half
            .checked_mul(g.gamma.0)
            .and_then(|v| v.checked_mul(ds))
            .and_then(|v| v.checked_mul(ds))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let first_v = g
            .vega
            .0
            .checked_mul(dv)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let second_v = half
            .checked_mul(g.volga.0)
            .and_then(|v| v.checked_mul(dv))
            .and_then(|v| v.checked_mul(dv))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let cross_sv = g
            .vanna
            .0
            .checked_mul(ds)
            .and_then(|v| v.checked_mul(dv))
            .ok_or(RiskError::ArithmeticOverflow)?;

        let unit_pnl = first_s
            .checked_add(second_s)
            .and_then(|v| v.checked_add(first_v))
            .and_then(|v| v.checked_add(second_v))
            .and_then(|v| v.checked_add(cross_sv))
            .ok_or(RiskError::ArithmeticOverflow)?;
        scale
            .checked_mul(unit_pnl)
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Evaluates full stress grid over `positions`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid inputs or arithmetic overflow.
    pub fn evaluate(&self, positions: &[StressPosition]) -> Result<StressReport, RiskError> {
        let mut report = StressReport::default();

        for scenario in &self.scenarios {
            let mut total_pnl = Decimal::ZERO;
            let mut by_u: BTreeMap<UnderlyingId, Decimal> = BTreeMap::new();

            for pos in positions {
                let pnl = Self::position_scenario_pnl(pos, scenario)?;
                total_pnl = total_pnl
                    .checked_add(pnl)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                let entry = by_u.entry(pos.underlying_id).or_insert(Decimal::ZERO);
                *entry = entry
                    .checked_add(pnl)
                    .ok_or(RiskError::ArithmeticOverflow)?;
            }

            report.scenario_pnls.insert(scenario.scenario_id, total_pnl);
            let loss = if total_pnl < Decimal::ZERO {
                -total_pnl
            } else {
                Decimal::ZERO
            };
            let is_worse = match report.worst_scenario_id {
                None => true,
                Some(_) => loss > report.worst_case_loss,
            };
            if is_worse {
                report.worst_case_loss = loss;
                report.worst_scenario_id = Some(scenario.scenario_id);
                report.worst_scenario_by_underlying = by_u;
            }
        }

        Ok(report)
    }

    /// Gates a candidate portfolio against a maximum stress loss budget.
    pub fn check_stress_budget(
        &self,
        positions_with_candidate: &[StressPosition],
        stress_budget: Decimal,
    ) -> Result<StressReport, RejectReason> {
        let report = self
            .evaluate(positions_with_candidate)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        if report.worst_case_loss > stress_budget {
            return Err(RejectReason::StressBudgetExceeded);
        }
        Ok(report)
    }
}
