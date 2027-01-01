//! Completeness requirements on stress inputs.

use risk_core::{InstrumentId, RiskError, UnderlyingId};

use super::engine::StressEngine;
use super::scenario::{StressPosition, StressScenario};

/// What [`StressEngine`] does when a scenario lacks an input for a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StressMode {
    /// A missing shock counts as zero and a missing repriced value uses the Taylor expansion.
    #[default]
    Permissive,
    /// Every position needs a repriced value or an explicit shock of its underlying. The Taylor
    /// expansion is still used when only the shock is present.
    RequireShocks,
    /// Every position needs both an explicit shock of its underlying and a repriced value, so
    /// neither a zero shock nor the Taylor expansion is ever assumed.
    Strict,
}

/// Input that a [`StressMode`] requires and a scenario does not provide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MissingStressInput {
    /// No shock for the underlying of a position.
    Shock {
        /// Scenario lacking the shock.
        scenario_id: u64,
        /// Underlying without a shock.
        underlying_id: UnderlyingId,
    },
    /// No full-revaluation value for a position.
    RepricedValue {
        /// Scenario lacking the value.
        scenario_id: u64,
        /// Instrument without a repriced value.
        instrument_id: InstrumentId,
    },
}

fn missing_for(
    mode: StressMode,
    scenario: &StressScenario,
    pos: &StressPosition,
) -> [Option<MissingStressInput>; 2] {
    let has_shock = scenario.underlying_shocks.contains_key(&pos.underlying_id);
    let has_value = scenario
        .full_repriced_values
        .contains_key(&pos.instrument_id);
    let (need_shock, need_value) = match mode {
        StressMode::Permissive => (false, false),
        StressMode::RequireShocks => (!has_value, false),
        StressMode::Strict => (true, true),
    };
    [
        (need_shock && !has_shock).then_some(MissingStressInput::Shock {
            scenario_id: scenario.scenario_id,
            underlying_id: pos.underlying_id,
        }),
        (need_value && !has_value).then_some(MissingStressInput::RepricedValue {
            scenario_id: scenario.scenario_id,
            instrument_id: pos.instrument_id,
        }),
    ]
}

impl StressEngine {
    /// Sets the completeness requirement of every later evaluation.
    #[must_use]
    pub fn with_mode(mut self, mode: StressMode) -> Self {
        self.mode = mode;
        self
    }

    /// Completeness requirement in force.
    #[must_use]
    pub const fn mode(&self) -> StressMode {
        self.mode
    }

    /// Lists the inputs that the current [`StressMode`] requires for `positions` and that are
    /// missing, sorted and without duplicates. Always empty in [`StressMode::Permissive`].
    #[must_use]
    pub fn missing_inputs(&self, positions: &[StressPosition]) -> Vec<MissingStressInput> {
        let mut missing: Vec<MissingStressInput> = self
            .scenarios
            .iter()
            .flat_map(|s| positions.iter().map(move |p| missing_for(self.mode, s, p)))
            .flatten()
            .flatten()
            .collect();
        missing.sort_unstable();
        missing.dedup();
        missing
    }

    pub(super) fn require_inputs(&self, positions: &[StressPosition]) -> Result<(), RiskError> {
        if self.mode == StressMode::Permissive {
            return Ok(());
        }
        for scenario in &self.scenarios {
            for pos in positions {
                match missing_for(self.mode, scenario, pos) {
                    [Some(_), _] => {
                        return Err(RiskError::InvalidInput(
                            "stress scenario has no shock for the underlying of a position",
                        ));
                    }
                    [_, Some(_)] => {
                        return Err(RiskError::InvalidInput(
                            "stress scenario has no repriced value for a position",
                        ));
                    }
                    [None, None] => {}
                }
            }
        }
        Ok(())
    }
}
