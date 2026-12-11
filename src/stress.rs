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

#[derive(Clone, Copy, Default)]
struct TaylorCoeffs {
    c1_s: Decimal,
    c2_s: Decimal,
    c1_v: Decimal,
    c2_v: Decimal,
    c_sv: Decimal,
}

#[derive(Clone, Copy, Default)]
struct ShockTerms {
    r: Decimal,
    r_sq: Decimal,
    dv: Decimal,
    dv_sq: Decimal,
    r_dv: Decimal,
    max_scale: u32,
    valid: bool,
}

impl ShockTerms {
    fn from_shock(shock: UnderlyingShock) -> Self {
        let r = shock.spot_return;
        let dv = shock.vol_point_shift;
        if let (Some(r_sq), Some(dv_sq), Some(r_dv)) =
            (r.checked_mul(r), dv.checked_mul(dv), r.checked_mul(dv))
        {
            let max_scale = r_sq.scale().max(dv_sq.scale()).max(r_dv.scale());
            Self {
                r,
                r_sq,
                dv,
                dv_sq,
                r_dv,
                max_scale,
                valid: true,
            }
        } else {
            Self {
                r,
                dv,
                valid: false,
                ..Self::default()
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PrecomputedPos {
    scale: Decimal,
    coeffs: TaylorCoeffs,
    max_scale: u32,
}

#[derive(Clone, Copy, Default)]
struct UnderlyingAgg {
    coeffs: TaylorCoeffs,
    max_scale: u32,
}

impl UnderlyingAgg {
    fn add_pos(&mut self, p: &PrecomputedPos) -> Option<()> {
        self.coeffs.c1_s = self.coeffs.c1_s.checked_add(p.coeffs.c1_s)?;
        self.coeffs.c2_s = self.coeffs.c2_s.checked_add(p.coeffs.c2_s)?;
        self.coeffs.c1_v = self.coeffs.c1_v.checked_add(p.coeffs.c1_v)?;
        self.coeffs.c2_v = self.coeffs.c2_v.checked_add(p.coeffs.c2_v)?;
        self.coeffs.c_sv = self.coeffs.c_sv.checked_add(p.coeffs.c_sv)?;
        self.max_scale = self.max_scale.max(p.max_scale);
        Some(())
    }
}

impl TaylorCoeffs {
    #[inline]
    fn eval(self, shock: ShockTerms) -> Option<Decimal> {
        let t1 = self.c1_s.checked_mul(shock.r)?;
        let t2 = self.c2_s.checked_mul(shock.r_sq)?;
        let t3 = self.c1_v.checked_mul(shock.dv)?;
        let t4 = self.c2_v.checked_mul(shock.dv_sq)?;
        let t5 = self.c_sv.checked_mul(shock.r_dv)?;
        t1.checked_add(t2)?
            .checked_add(t3)?
            .checked_add(t4)?
            .checked_add(t5)
    }
}

impl StressEngine {
    /// Constructs a [`StressEngine`] from declared scenarios.
    #[must_use]
    pub fn new(mut scenarios: Vec<StressScenario>) -> Self {
        scenarios.sort_by_key(|s| s.scenario_id);
        Self { scenarios }
    }

    fn precompute_pos(pos: &StressPosition) -> Option<PrecomputedPos> {
        let half = Decimal::new(5, 1);
        let scale = pos.contracts.checked_mul(pos.multiplier)?;
        let g = &pos.unit_greeks;
        let spot = pos.spot_price;
        let c1_s = scale.checked_mul(g.delta.0)?.checked_mul(spot)?;
        let c2_s = half
            .checked_mul(scale)?
            .checked_mul(g.gamma.0)?
            .checked_mul(spot)?
            .checked_mul(spot)?;
        let c1_v = scale.checked_mul(g.vega.0)?;
        let c2_v = half.checked_mul(scale)?.checked_mul(g.volga.0)?;
        let c_sv = scale.checked_mul(g.vanna.0)?.checked_mul(spot)?;
        // Only use precomputed terms when intermediate scales stayed exact (< 28).
        if c1_s.scale() == 28
            || c2_s.scale() == 28
            || c1_v.scale() == 28
            || c2_v.scale() == 28
            || c_sv.scale() == 28
        {
            return None;
        }
        let max_scale = c1_s
            .scale()
            .max(c2_s.scale())
            .max(c1_v.scale())
            .max(c2_v.scale())
            .max(c_sv.scale());
        Some(PrecomputedPos {
            scale,
            coeffs: TaylorCoeffs {
                c1_s,
                c2_s,
                c1_v,
                c2_v,
                c_sv,
            },
            max_scale,
        })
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
        // Validate all positions once up front.
        for pos in positions {
            if pos.multiplier <= Decimal::ZERO || pos.spot_price <= Decimal::ZERO {
                return Err(RiskError::InvalidInput(
                    "StressPosition requires positive multiplier and spot_price",
                ));
            }
        }

        let mut report = StressReport::default();
        if self.scenarios.is_empty() {
            return Ok(report);
        }

        // Collect unique underlyings once and map each position to its underlying index.
        let mut underlyings: Vec<UnderlyingId> = Vec::with_capacity(16);
        let mut u_map: BTreeMap<UnderlyingId, usize> = BTreeMap::new();
        let mut pos_u_idx: Vec<usize> = Vec::with_capacity(positions.len());

        for pos in positions {
            let idx = if let Some(found) = underlyings.iter().position(|&u| u == pos.underlying_id)
            {
                found
            } else if underlyings.len() < 16 && u_map.is_empty() {
                let idx = underlyings.len();
                underlyings.push(pos.underlying_id);
                idx
            } else {
                if u_map.is_empty() {
                    for (i, &u) in underlyings.iter().enumerate() {
                        u_map.insert(u, i);
                    }
                }
                if let Some(&idx) = u_map.get(&pos.underlying_id) {
                    idx
                } else {
                    let idx = underlyings.len();
                    underlyings.push(pos.underlying_id);
                    u_map.insert(pos.underlying_id, idx);
                    idx
                }
            };
            pos_u_idx.push(idx);
        }

        let num_u = underlyings.len();
        let has_repriced = self
            .scenarios
            .iter()
            .any(|s| !s.full_repriced_values.is_empty());

        // Fast aggregated Taylor path when no scenario supplies full_repriced_values and
        // all position terms fit cleanly without Decimal overflow or scale saturation.
        if !has_repriced {
            let mut u_aggs = vec![UnderlyingAgg::default(); num_u];
            let mut can_use_agg = true;
            for (pos, &u_idx) in positions.iter().zip(pos_u_idx.iter()) {
                if let Some(pre) = Self::precompute_pos(pos) {
                    if u_aggs[u_idx].add_pos(&pre).is_none() {
                        can_use_agg = false;
                        break;
                    }
                } else {
                    can_use_agg = false;
                    break;
                }
            }

            if can_use_agg {
                let mut by_u = vec![Decimal::ZERO; num_u];
                let mut best_by_u = vec![Decimal::ZERO; num_u];
                for scenario in &self.scenarios {
                    let mut total_pnl = Decimal::ZERO;
                    let mut scenario_ok = true;
                    for (u_idx, &uid) in underlyings.iter().enumerate() {
                        let shock = scenario
                            .underlying_shocks
                            .get(&uid)
                            .copied()
                            .unwrap_or_default();
                        let st = ShockTerms::from_shock(shock);
                        if !st.valid {
                            scenario_ok = false;
                            break;
                        }
                        let agg = &u_aggs[u_idx];
                        if agg.max_scale.saturating_add(st.max_scale) > 28 {
                            scenario_ok = false;
                            break;
                        }
                        let Some(u_pnl) = agg.coeffs.eval(st) else {
                            scenario_ok = false;
                            break;
                        };
                        by_u[u_idx] = u_pnl;
                        let Some(next_tot) = total_pnl.checked_add(u_pnl) else {
                            scenario_ok = false;
                            break;
                        };
                        total_pnl = next_tot;
                    }

                    if !scenario_ok {
                        // Fall back to exact per-position evaluation for this grid.
                        return self.evaluate_per_position(positions, &underlyings, &pos_u_idx);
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
                        best_by_u.copy_from_slice(&by_u);
                    }
                }

                for (u_idx, &uid) in underlyings.iter().enumerate() {
                    report
                        .worst_scenario_by_underlying
                        .insert(uid, best_by_u[u_idx]);
                }
                return Ok(report);
            }
        }

        self.evaluate_per_position(positions, &underlyings, &pos_u_idx)
    }

    fn evaluate_per_position(
        &self,
        positions: &[StressPosition],
        underlyings: &[UnderlyingId],
        pos_u_idx: &[usize],
    ) -> Result<StressReport, RiskError> {
        let mut report = StressReport::default();
        let num_u = underlyings.len();
        let mut by_u = vec![Decimal::ZERO; num_u];
        let mut best_by_u = vec![Decimal::ZERO; num_u];
        let mut shock_terms = vec![ShockTerms::default(); num_u];

        let precomputed: Vec<Option<PrecomputedPos>> =
            positions.iter().map(Self::precompute_pos).collect();

        for scenario in &self.scenarios {
            by_u.fill(Decimal::ZERO);
            for (u_idx, &uid) in underlyings.iter().enumerate() {
                let shock = scenario
                    .underlying_shocks
                    .get(&uid)
                    .copied()
                    .unwrap_or_default();
                shock_terms[u_idx] = ShockTerms::from_shock(shock);
            }

            let mut total_pnl = Decimal::ZERO;
            let has_scen_repriced = !scenario.full_repriced_values.is_empty();

            for (idx, pos) in positions.iter().enumerate() {
                let u_idx = pos_u_idx[idx];
                let pnl = if let Some(&repriced) = has_scen_repriced
                    .then(|| scenario.full_repriced_values.get(&pos.instrument_id))
                    .flatten()
                {
                    let scale = if let Some(pre) = precomputed[idx] {
                        pre.scale
                    } else {
                        pos.contracts
                            .checked_mul(pos.multiplier)
                            .ok_or(RiskError::ArithmeticOverflow)?
                    };
                    let dv = repriced
                        .checked_sub(pos.current_value)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    scale.checked_mul(dv).ok_or(RiskError::ArithmeticOverflow)?
                } else {
                    Self::eval_pos_taylor_or_exact(
                        pos,
                        scenario,
                        precomputed[idx],
                        shock_terms[u_idx],
                    )?
                };
                total_pnl = total_pnl
                    .checked_add(pnl)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                by_u[u_idx] = by_u[u_idx]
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
                best_by_u.copy_from_slice(&by_u);
            }
        }

        for (u_idx, &uid) in underlyings.iter().enumerate() {
            report
                .worst_scenario_by_underlying
                .insert(uid, best_by_u[u_idx]);
        }

        Ok(report)
    }

    #[inline]
    fn eval_pos_taylor_or_exact(
        pos: &StressPosition,
        scenario: &StressScenario,
        pre: Option<PrecomputedPos>,
        shock: ShockTerms,
    ) -> Result<Decimal, RiskError> {
        if let Some(p) = pre {
            if shock.valid && p.max_scale.saturating_add(shock.max_scale) <= 28 {
                if let Some(pnl) = p.coeffs.eval(shock) {
                    return Ok(pnl);
                }
            }
        }
        Self::position_scenario_pnl(pos, scenario)
    }

    /// Gates a candidate portfolio against a maximum stress loss budget.
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] when no stress scenarios are configured or inputs
    /// are invalid, [`RejectReason::ArithmeticOverflow`] on overflow, or
    /// [`RejectReason::StressBudgetExceeded`] when `worst_case_loss > stress_budget`.
    pub fn check_stress_budget(
        &self,
        positions_with_candidate: &[StressPosition],
        stress_budget: Decimal,
    ) -> Result<StressReport, RejectReason> {
        if self.scenarios.is_empty() {
            return Err(RejectReason::InvalidState);
        }
        let report = self
            .evaluate(positions_with_candidate)
            .map_err(|err| match err {
                RiskError::InvalidInput(_) | RiskError::InvalidConfig(_) => {
                    RejectReason::InvalidState
                }
                _ => RejectReason::ArithmeticOverflow,
            })?;
        if report.worst_case_loss > stress_budget {
            return Err(RejectReason::StressBudgetExceeded);
        }
        Ok(report)
    }
}
