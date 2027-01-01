//! Stress scenario, position, and report payload types.

use std::collections::BTreeMap;

use risk_core::{InstrumentId, RiskError, UnderlyingId};
use rust_decimal::Decimal;

use crate::greeks::UnitGreeks;

/// Per-underlying shock specification inside a [`StressScenario`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnderlyingShock {
    /// Fractional spot return `dS / S` (e.g., `-0.15` for `-15%`).
    pub spot_return: Decimal,
    /// Volatility point shift in vol points (e.g., `+5.0` for `+5` vol pts).
    pub vol_point_shift: Decimal,
}

/// Scenario definition for [`StressEngine`](crate::StressEngine).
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

impl StressScenario {
    /// Builds the joint grid of every spot return with every volatility shift, applied at once to
    /// all `underlyings`.
    ///
    /// Scenario IDs are consecutive from `first_scenario_id`; the volatility shift varies fastest.
    /// `full_repriced_values` is left empty for the caller to fill.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] when an argument list is empty or a spot return is
    /// below `-1`, and [`RiskError::ArithmeticOverflow`] when the IDs overflow.
    pub fn joint_spot_vol_grid(
        first_scenario_id: u64,
        underlyings: &[UnderlyingId],
        spot_returns: &[Decimal],
        vol_point_shifts: &[Decimal],
    ) -> Result<Vec<Self>, RiskError> {
        if underlyings.is_empty() || spot_returns.is_empty() || vol_point_shifts.is_empty() {
            return Err(RiskError::InvalidInput(
                "joint stress grid requires underlyings, spot returns, and vol shifts",
            ));
        }
        if spot_returns.iter().any(|r| *r < Decimal::NEGATIVE_ONE) {
            return Err(RiskError::InvalidInput(
                "joint stress grid spot return cannot be below -1",
            ));
        }
        let mut grid = Vec::new();
        let mut next_id = Some(first_scenario_id);
        for &spot_return in spot_returns {
            for &vol_point_shift in vol_point_shifts {
                let scenario_id = next_id.ok_or(RiskError::ArithmeticOverflow)?;
                let shock = UnderlyingShock {
                    spot_return,
                    vol_point_shift,
                };
                grid.push(Self {
                    scenario_id,
                    underlying_shocks: underlyings.iter().map(|&u| (u, shock)).collect(),
                    full_repriced_values: BTreeMap::new(),
                });
                next_id = scenario_id.checked_add(1);
            }
        }
        Ok(grid)
    }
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

/// Deterministic portfolio stress report emitted by [`StressEngine::evaluate`](crate::StressEngine::evaluate).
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
