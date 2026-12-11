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

const DEC_MAX_MANTISSA: u128 = (1_u128 << 96) - 1;

const POW10_I128: [i128; 29] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
    10_000_000_000_000_000,
    100_000_000_000_000_000,
    1_000_000_000_000_000_000,
    10_000_000_000_000_000_000,
    100_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000,
    100_000_000_000_000_000_000_000_000,
    1_000_000_000_000_000_000_000_000_000,
    10_000_000_000_000_000_000_000_000_000,
];

#[derive(Clone, Copy, Default)]
struct FastDec {
    m: i128,
    s: u8,
}

impl FastDec {
    const ZERO: Self = Self { m: 0, s: 0 };
    const HALF: Self = Self { m: 5, s: 1 };

    #[inline]
    fn from_decimal(d: Decimal) -> Self {
        Self {
            m: d.mantissa(),
            s: d.scale() as u8,
        }
    }

    #[inline]
    fn mul_exact(self, rhs: Self) -> Option<Self> {
        if self.m == 0 || rhs.m == 0 {
            return Some(Self::ZERO);
        }
        let s = self.s + rhs.s;
        if s > 28 {
            return None;
        }
        let m = self.m.checked_mul(rhs.m)?;
        if m.unsigned_abs() > DEC_MAX_MANTISSA {
            return None;
        }
        Some(Self { m, s })
    }

    #[inline]
    fn add_exact(self, rhs: Self) -> Option<Self> {
        if rhs.m == 0 {
            return Some(self);
        }
        if self.m == 0 {
            return Some(rhs);
        }
        if self.s == rhs.s {
            let m = self.m.checked_add(rhs.m)?;
            if m.unsigned_abs() > DEC_MAX_MANTISSA {
                return None;
            }
            return Some(Self { m, s: self.s });
        }
        if self.s < rhs.s {
            let diff = (rhs.s - self.s) as usize;
            let scaled = self.m.checked_mul(POW10_I128[diff])?;
            let m = scaled.checked_add(rhs.m)?;
            if m.unsigned_abs() > DEC_MAX_MANTISSA {
                return None;
            }
            Some(Self { m, s: rhs.s })
        } else {
            let diff = (self.s - rhs.s) as usize;
            let scaled = rhs.m.checked_mul(POW10_I128[diff])?;
            let m = self.m.checked_add(scaled)?;
            if m.unsigned_abs() > DEC_MAX_MANTISSA {
                return None;
            }
            Some(Self { m, s: self.s })
        }
    }

    #[inline]
    fn to_decimal(self) -> Option<Decimal> {
        if self.m == 0 {
            return Some(Decimal::ZERO);
        }
        Decimal::try_from_i128_with_scale(self.m, u32::from(self.s)).ok()
    }
}

#[derive(Clone, Copy, Default)]
struct FastUnderlyingAgg {
    c1_s: FastDec,
    c2_s: FastDec,
    c1_v: FastDec,
    c2_v: FastDec,
    c_sv: FastDec,
    max_coeff_scale: u8,
}

impl FastUnderlyingAgg {
    #[inline]
    fn finalize_half(&mut self) -> Option<()> {
        if self.c2_s.m != 0 {
            self.c2_s = self.c2_s.mul_exact(FastDec::HALF)?;
            if self.c2_s.s >= 28 {
                return None;
            }
            self.max_coeff_scale = self.max_coeff_scale.max(self.c2_s.s);
        }
        if self.c2_v.m != 0 {
            self.c2_v = self.c2_v.mul_exact(FastDec::HALF)?;
            if self.c2_v.s >= 28 {
                return None;
            }
            self.max_coeff_scale = self.max_coeff_scale.max(self.c2_v.s);
        }
        Some(())
    }

    #[inline]
    fn eval_shock(self, shock: UnderlyingShock) -> Option<FastDec> {
        let r = FastDec::from_decimal(shock.spot_return);
        let dv = FastDec::from_decimal(shock.vol_point_shift);
        if r.m == 0 && dv.m == 0 {
            return Some(FastDec::ZERO);
        }
        let mut acc = FastDec::ZERO;
        if r.m != 0 {
            let r_sq = r.mul_exact(r)?;
            if r_sq.s.saturating_add(self.max_coeff_scale) > 28 {
                return None;
            }
            if self.c1_s.m != 0 {
                acc = acc.add_exact(self.c1_s.mul_exact(r)?)?;
            }
            if self.c2_s.m != 0 {
                acc = acc.add_exact(self.c2_s.mul_exact(r_sq)?)?;
            }
        }
        if dv.m != 0 {
            let dv_sq = dv.mul_exact(dv)?;
            if dv_sq.s.saturating_add(self.max_coeff_scale) > 28 {
                return None;
            }
            if self.c1_v.m != 0 {
                acc = acc.add_exact(self.c1_v.mul_exact(dv)?)?;
            }
            if self.c2_v.m != 0 {
                acc = acc.add_exact(self.c2_v.mul_exact(dv_sq)?)?;
            }
            if r.m != 0 && self.c_sv.m != 0 {
                let r_dv = r.mul_exact(dv)?;
                if r_dv.s.saturating_add(self.max_coeff_scale) > 28 {
                    return None;
                }
                acc = acc.add_exact(self.c_sv.mul_exact(r_dv)?)?;
            }
        }
        Some(acc)
    }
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

    #[inline]
    fn add_pos_fast(pos: &StressPosition, agg: &mut FastUnderlyingAgg) -> Option<()> {
        let scale = FastDec::from_decimal(pos.contracts)
            .mul_exact(FastDec::from_decimal(pos.multiplier))?;
        if scale.m == 0 {
            return Some(());
        }
        let spot = FastDec::from_decimal(pos.spot_price);
        let g = &pos.unit_greeks;

        if !g.delta.0.is_zero() {
            let c1_s = scale
                .mul_exact(FastDec::from_decimal(g.delta.0))?
                .mul_exact(spot)?;
            if c1_s.s >= 28 {
                return None;
            }
            agg.c1_s = agg.c1_s.add_exact(c1_s)?;
            agg.max_coeff_scale = agg.max_coeff_scale.max(agg.c1_s.s);
        }
        if !g.gamma.0.is_zero() || !g.vanna.0.is_zero() {
            let scale_spot = scale.mul_exact(spot)?;
            if !g.gamma.0.is_zero() {
                let c2_s_2x = scale_spot
                    .mul_exact(FastDec::from_decimal(g.gamma.0))?
                    .mul_exact(spot)?;
                if c2_s_2x.s >= 27 {
                    return None;
                }
                agg.c2_s = agg.c2_s.add_exact(c2_s_2x)?;
            }
            if !g.vanna.0.is_zero() {
                let c_sv = scale_spot.mul_exact(FastDec::from_decimal(g.vanna.0))?;
                if c_sv.s >= 28 {
                    return None;
                }
                agg.c_sv = agg.c_sv.add_exact(c_sv)?;
                agg.max_coeff_scale = agg.max_coeff_scale.max(agg.c_sv.s);
            }
        }
        if !g.vega.0.is_zero() {
            let c1_v = scale.mul_exact(FastDec::from_decimal(g.vega.0))?;
            if c1_v.s >= 28 {
                return None;
            }
            agg.c1_v = agg.c1_v.add_exact(c1_v)?;
            agg.max_coeff_scale = agg.max_coeff_scale.max(agg.c1_v.s);
        }
        if !g.volga.0.is_zero() {
            let c2_v_2x = scale.mul_exact(FastDec::from_decimal(g.volga.0))?;
            if c2_v_2x.s >= 27 {
                return None;
            }
            agg.c2_v = agg.c2_v.add_exact(c2_v_2x)?;
        }
        Some(())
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

    fn map_underlyings(positions: &[StressPosition]) -> (Vec<UnderlyingId>, Vec<usize>) {
        let mut underlyings: Vec<UnderlyingId> = Vec::with_capacity(16);
        let mut u_map: BTreeMap<UnderlyingId, usize> = BTreeMap::new();
        let mut pos_u_idx: Vec<usize> = Vec::with_capacity(positions.len());

        for pos in positions {
            let idx = if u_map.is_empty() {
                if let Some(found) = underlyings.iter().position(|&u| u == pos.underlying_id) {
                    found
                } else if underlyings.len() < 16 {
                    let idx = underlyings.len();
                    underlyings.push(pos.underlying_id);
                    idx
                } else {
                    for (i, &u) in underlyings.iter().enumerate() {
                        u_map.insert(u, i);
                    }
                    let idx = underlyings.len();
                    underlyings.push(pos.underlying_id);
                    u_map.insert(pos.underlying_id, idx);
                    idx
                }
            } else if let Some(&idx) = u_map.get(&pos.underlying_id) {
                idx
            } else {
                let idx = underlyings.len();
                underlyings.push(pos.underlying_id);
                u_map.insert(pos.underlying_id, idx);
                idx
            };
            pos_u_idx.push(idx);
        }
        (underlyings, pos_u_idx)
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

        let has_repriced = self
            .scenarios
            .iter()
            .any(|s| !s.full_repriced_values.is_empty());

        // Fast aggregated Taylor path when no scenario supplies full_repriced_values and
        // all position terms fit cleanly in exact `i128` fixed-point without scale saturation.
        if !has_repriced {
            let mut underlyings: Vec<UnderlyingId> = Vec::with_capacity(16);
            let mut u_map: BTreeMap<UnderlyingId, usize> = BTreeMap::new();
            let mut u_aggs: Vec<FastUnderlyingAgg> = Vec::with_capacity(16);
            let mut last_uid: Option<(UnderlyingId, usize)> = None;
            let mut can_use_agg = true;

            for pos in positions {
                let uid = pos.underlying_id;
                let u_idx = if let Some((l_uid, l_idx)) = last_uid
                    && l_uid == uid
                {
                    l_idx
                } else if u_map.is_empty() {
                    if let Some(found) = underlyings.iter().position(|&u| u == uid) {
                        found
                    } else if underlyings.len() < 16 {
                        let idx = underlyings.len();
                        underlyings.push(uid);
                        u_aggs.push(FastUnderlyingAgg::default());
                        idx
                    } else {
                        for (i, &u) in underlyings.iter().enumerate() {
                            u_map.insert(u, i);
                        }
                        let idx = underlyings.len();
                        underlyings.push(uid);
                        u_map.insert(uid, idx);
                        u_aggs.push(FastUnderlyingAgg::default());
                        idx
                    }
                } else if let Some(&idx) = u_map.get(&uid) {
                    idx
                } else {
                    let idx = underlyings.len();
                    underlyings.push(uid);
                    u_map.insert(uid, idx);
                    u_aggs.push(FastUnderlyingAgg::default());
                    idx
                };
                last_uid = Some((uid, u_idx));

                if Self::add_pos_fast(pos, &mut u_aggs[u_idx]).is_none() {
                    can_use_agg = false;
                    break;
                }
            }

            if can_use_agg {
                for agg in &mut u_aggs {
                    if agg.finalize_half().is_none() {
                        can_use_agg = false;
                        break;
                    }
                }
            }

            if can_use_agg {
                let num_u = underlyings.len();
                let mut by_u = vec![FastDec::ZERO; num_u];
                let mut best_by_u = vec![FastDec::ZERO; num_u];
                for scenario in &self.scenarios {
                    let mut total_pnl_fast = FastDec::ZERO;
                    let mut scenario_ok = true;
                    for (u_idx, &uid) in underlyings.iter().enumerate() {
                        let u_pnl = if let Some(&shock) = scenario.underlying_shocks.get(&uid) {
                            let Some(val) = u_aggs[u_idx].eval_shock(shock) else {
                                scenario_ok = false;
                                break;
                            };
                            val
                        } else {
                            FastDec::ZERO
                        };
                        by_u[u_idx] = u_pnl;
                        let Some(next_tot) = total_pnl_fast.add_exact(u_pnl) else {
                            scenario_ok = false;
                            break;
                        };
                        total_pnl_fast = next_tot;
                    }

                    let Some(total_pnl) =
                        scenario_ok.then(|| total_pnl_fast.to_decimal()).flatten()
                    else {
                        let (all_u, pos_u_idx) = Self::map_underlyings(positions);
                        return self.evaluate_per_position(positions, &all_u, &pos_u_idx);
                    };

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
                    let Some(val) = best_by_u[u_idx].to_decimal() else {
                        let (all_u, pos_u_idx) = Self::map_underlyings(positions);
                        return self.evaluate_per_position(positions, &all_u, &pos_u_idx);
                    };
                    report.worst_scenario_by_underlying.insert(uid, val);
                }
                return Ok(report);
            }
        }

        let (underlyings, pos_u_idx) = Self::map_underlyings(positions);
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
