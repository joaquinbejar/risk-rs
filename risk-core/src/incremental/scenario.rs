//! Flat stride-`S` `DenseScenarioCache` for portfolio scenario evaluation.

use crate::types::{FeeTreatment, RiskError};

const DENSE_SCENARIO_SUM_LIMIT: u128 = 1_u128 << 96;

/// Configuration for [`DenseScenarioCache`] flat scenario storage (ADR 0003 §4.B).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DenseScenarioConfig {
    /// Decimal places of cash (`<= 18`).
    pub cash_dp: u32,
    /// Product scale `K` of intermediate scenario terms (`<= 28`).
    pub product_scale_k: u32,
    /// Number of scenarios `S >= 1` (stride of the flat `Vec<i128>` slab).
    pub num_scenarios: usize,
    /// Short option floor rate in basis points (`0..=10_000`).
    pub short_option_floor_bps: u32,
    /// Linear leg floor rate in basis points (`0..=10_000`).
    pub linear_floor_bps: u32,
    /// Fee treatment governing scenario order terms and `D_adm`.
    pub fee_treatment: FeeTreatment,
    /// Strictly ascending price/vol grid nodes validating scenario layout.
    pub grid_moves_bps: Vec<i32>,
}

impl DenseScenarioConfig {
    /// Validates domain limits (`dp <= 18`, `K <= 28`, strictly ascending grid, floors in `[0, 1]`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on any domain violation.
    pub fn validate(&self) -> Result<(), RiskError> {
        if self.cash_dp > 18 || self.product_scale_k > 28 {
            return Err(RiskError::InvalidConfig(
                "DenseScenarioCache requires cash_dp <= 18 and product_scale_k <= 28",
            ));
        }
        if self.num_scenarios == 0 || self.grid_moves_bps.is_empty() {
            return Err(RiskError::InvalidConfig(
                "DenseScenarioCache requires at least one scenario and non-empty grid",
            ));
        }
        if self.short_option_floor_bps > 10_000 || self.linear_floor_bps > 10_000 {
            return Err(RiskError::InvalidConfig(
                "floor rates must lie within [0, 10_000] bps",
            ));
        }
        for w in self.grid_moves_bps.windows(2) {
            if w[1] <= w[0] {
                return Err(RiskError::InvalidConfig(
                    "scenario grid moves must be strictly ascending",
                ));
            }
        }
        Ok(())
    }
}

/// Flat stride-`S` `Vec<i128>` slab evaluating portfolio scenario requirements `B(P, O)`
/// without per-account `[i128; 32]` inline buffers (ADR 0003 §4.B).
#[derive(Debug, Clone)]
pub struct DenseScenarioCache {
    config: DenseScenarioConfig,
    /// Flat row-major scenario PnL buffer: length = `num_scenarios` for portfolio sums `R_s`.
    portfolio_r_s: Vec<i128>,
    /// Pre-allocated scratch buffer of length `num_scenarios` for atomic `evaluate_portfolio_b`.
    scratch_r_s: Vec<i128>,
    d_adm: i128,
    short_option_floor: i128,
    linear_floor: i128,
}

impl DenseScenarioCache {
    /// Pre-allocates the flat stride-`S` scenario slab.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when domain validation fails.
    #[inline(never)]
    pub fn new(config: DenseScenarioConfig) -> Result<Self, RiskError> {
        config.validate()?;
        let s = config.num_scenarios;
        Ok(Self {
            config,
            portfolio_r_s: vec![0; s],
            scratch_r_s: vec![0; s],
            d_adm: 0,
            short_option_floor: 0,
            linear_floor: 0,
        })
    }

    /// Resets the scenario slab and cached `d_adm` / floor totals to zero.
    pub fn reset(&mut self) {
        self.portfolio_r_s.fill(0);
        self.d_adm = 0;
        self.short_option_floor = 0;
        self.linear_floor = 0;
    }

    /// Returns the number of scenarios `S`.
    #[must_use]
    pub const fn num_scenarios(&self) -> usize {
        self.config.num_scenarios
    }

    /// Applies an incremental leg delta `(old_leg, new_leg)` in `O(S)` without resetting or
    /// re-summing the rest of the portfolio.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on length mismatch or [`RiskError::ArithmeticOverflow`]
    /// if values or running sums violate `< 2^96`.
    pub fn apply_leg_delta(
        &mut self,
        old_leg: Option<&[i128]>,
        new_leg: Option<&[i128]>,
    ) -> Result<(), RiskError> {
        let s = self.config.num_scenarios;
        if let Some(old) = old_leg
            && old.len() != s
        {
            return Err(RiskError::InvalidInput(
                "leg scenario slice length must equal num_scenarios S",
            ));
        }
        if let Some(new) = new_leg
            && new.len() != s
        {
            return Err(RiskError::InvalidInput(
                "leg scenario slice length must equal num_scenarios S",
            ));
        }
        match (old_leg, new_leg) {
            (Some(old), Some(new)) => {
                // Pass 1: validate all scenarios before mutating `portfolio_r_s`.
                for (&cur, (&o, &n)) in self.portfolio_r_s.iter().zip(old.iter().zip(new.iter())) {
                    if o.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT
                        || n.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT
                    {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = cur
                        .checked_sub(o)
                        .and_then(|v| v.checked_add(n))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
                // Pass 2: infallible mutation.
                for (dst, (&o, &n)) in self
                    .portfolio_r_s
                    .iter_mut()
                    .zip(old.iter().zip(new.iter()))
                {
                    *dst = *dst - o + n;
                }
            }
            (Some(old), None) => {
                for (&cur, &o) in self.portfolio_r_s.iter().zip(old.iter()) {
                    if o.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = cur.checked_sub(o).ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
                for (dst, &o) in self.portfolio_r_s.iter_mut().zip(old.iter()) {
                    *dst -= o;
                }
            }
            (None, Some(new)) => {
                for (&cur, &n) in self.portfolio_r_s.iter().zip(new.iter()) {
                    if n.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = cur.checked_add(n).ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
                for (dst, &n) in self.portfolio_r_s.iter_mut().zip(new.iter()) {
                    *dst += n;
                }
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// Incrementally adds one leg vector of length `S` into `portfolio_r_s`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on length mismatch or `< 2^96` domain violation.
    pub fn add_leg_delta(&mut self, leg_losses_delta: &[i128]) -> Result<(), RiskError> {
        self.apply_leg_delta(None, Some(leg_losses_delta))
    }

    /// Incrementally subtracts one leg vector of length `S` from `portfolio_r_s`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on length mismatch or `< 2^96` domain violation.
    pub fn sub_leg_delta(&mut self, leg_losses_delta: &[i128]) -> Result<(), RiskError> {
        self.apply_leg_delta(Some(leg_losses_delta), None)
    }

    /// Incrementally applies an order delta `(old_order, new_order)` to `portfolio_r_s` and
    /// `d_adm` in `O(S)`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on length mismatch or [`RiskError::ArithmeticOverflow`]
    /// on overflow / `< 2^96` bound violation.
    pub fn apply_order_delta(
        &mut self,
        old_order_losses: Option<&[i128]>,
        old_d_adm: i128,
        new_order_losses: Option<&[i128]>,
        new_d_adm: i128,
    ) -> Result<(), RiskError> {
        let s = self.config.num_scenarios;
        if let Some(old) = old_order_losses
            && old.len() != s
        {
            return Err(RiskError::InvalidInput(
                "order scenario slice length must equal num_scenarios S",
            ));
        }
        if let Some(new) = new_order_losses
            && new.len() != s
        {
            return Err(RiskError::InvalidInput(
                "order scenario slice length must equal num_scenarios S",
            ));
        }

        let old_d = if old_order_losses.is_some() && old_d_adm > 0 {
            old_d_adm
        } else {
            0
        };
        let new_d = if new_order_losses.is_some() && new_d_adm > 0 {
            new_d_adm
        } else {
            0
        };
        let next_d_adm = self
            .d_adm
            .checked_sub(old_d)
            .and_then(|v| v.checked_add(new_d))
            .ok_or(RiskError::ArithmeticOverflow)?;

        match (old_order_losses, new_order_losses) {
            (Some(old), Some(new)) => {
                // Pass 1: validate all scenarios before mutating `portfolio_r_s` or `d_adm`.
                for (&cur, (&o, &n)) in self.portfolio_r_s.iter().zip(old.iter().zip(new.iter())) {
                    let o_pos = if o > 0 { o } else { 0 };
                    let n_pos = if n > 0 { n } else { 0 };
                    let next = cur
                        .checked_sub(o_pos)
                        .and_then(|v| v.checked_add(n_pos))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
                // Pass 2: infallible mutation.
                for (dst, (&o, &n)) in self
                    .portfolio_r_s
                    .iter_mut()
                    .zip(old.iter().zip(new.iter()))
                {
                    let o_pos = if o > 0 { o } else { 0 };
                    let n_pos = if n > 0 { n } else { 0 };
                    *dst = *dst - o_pos + n_pos;
                }
            }
            (Some(old), None) => {
                for (&cur, &o) in self.portfolio_r_s.iter().zip(old.iter()) {
                    if o > 0 {
                        let next = cur.checked_sub(o).ok_or(RiskError::ArithmeticOverflow)?;
                        if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                            return Err(RiskError::ArithmeticOverflow);
                        }
                    }
                }
                for (dst, &o) in self.portfolio_r_s.iter_mut().zip(old.iter()) {
                    if o > 0 {
                        *dst -= o;
                    }
                }
            }
            (None, Some(new)) => {
                for (&cur, &n) in self.portfolio_r_s.iter().zip(new.iter()) {
                    if n > 0 {
                        let next = cur.checked_add(n).ok_or(RiskError::ArithmeticOverflow)?;
                        if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                            return Err(RiskError::ArithmeticOverflow);
                        }
                    }
                }
                for (dst, &n) in self.portfolio_r_s.iter_mut().zip(new.iter()) {
                    if n > 0 {
                        *dst += n;
                    }
                }
            }
            (None, None) => {}
        }

        self.d_adm = next_d_adm;
        Ok(())
    }

    /// Incrementally adds one order's scenario losses and `d_adm` term in `O(S)`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on length mismatch or `< 2^96` domain violation.
    pub fn add_order(&mut self, order_losses: &[i128], d_adm: i128) -> Result<(), RiskError> {
        self.apply_order_delta(None, 0, Some(order_losses), d_adm)
    }

    /// Incrementally removes one order's scenario losses and `d_adm` term in `O(S)`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on length mismatch or `< 2^96` domain violation.
    pub fn remove_order(&mut self, order_losses: &[i128], d_adm: i128) -> Result<(), RiskError> {
        self.apply_order_delta(Some(order_losses), d_adm, None, 0)
    }

    /// Sets cached `short_option_floor` and `linear_floor` totals.
    pub fn set_floors(&mut self, short_option_floor: i128, linear_floor: i128) {
        self.short_option_floor = short_option_floor;
        self.linear_floor = linear_floor;
    }

    /// Adjusts cached `short_option_floor` and `linear_floor` by signed deltas.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn add_floor_deltas(
        &mut self,
        short_delta: i128,
        linear_delta: i128,
    ) -> Result<(), RiskError> {
        self.short_option_floor = self
            .short_option_floor
            .checked_add(short_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        self.linear_floor = self
            .linear_floor
            .checked_add(linear_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        Ok(())
    }

    /// Returns the current portfolio `B(P, O)` from cached `portfolio_r_s`, `d_adm`, and floors
    /// in `O(S)`.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if floor addition overflows.
    pub fn current_b(&self) -> Result<i128, RiskError> {
        let max_r = self
            .portfolio_r_s
            .iter()
            .copied()
            .fold(0_i128, |acc, r| if r > acc { r } else { acc });
        let base = if self.d_adm > max_r {
            self.d_adm
        } else {
            max_r
        };
        base.checked_add(self.short_option_floor)
            .and_then(|v| v.checked_add(self.linear_floor))
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Evaluates projected `B(P, O U {cand})` in `O(S)` without mutating cached state.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on length mismatch or [`RiskError::ArithmeticOverflow`]
    /// on `< 2^96` bound violation / `i128` overflow.
    pub fn evaluate_candidate_delta(
        &self,
        cand_order_losses: &[i128],
        cand_d_adm: i128,
        cand_short_floor_delta: i128,
        cand_linear_floor_delta: i128,
    ) -> Result<i128, RiskError> {
        if cand_order_losses.len() != self.config.num_scenarios {
            return Err(RiskError::InvalidInput(
                "candidate scenario slice length must equal num_scenarios S",
            ));
        }
        let mut max_r = 0_i128;
        for (&cur, &cand) in self.portfolio_r_s.iter().zip(cand_order_losses.iter()) {
            let r = if cand > 0 {
                let next = cur.checked_add(cand).ok_or(RiskError::ArithmeticOverflow)?;
                if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                    return Err(RiskError::ArithmeticOverflow);
                }
                next
            } else {
                cur
            };
            if r > max_r {
                max_r = r;
            }
        }
        let cand_d = if cand_d_adm > 0 { cand_d_adm } else { 0 };
        let next_d_adm = self
            .d_adm
            .checked_add(cand_d)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let base = if next_d_adm > max_r {
            next_d_adm
        } else {
            max_r
        };
        let short_f = self
            .short_option_floor
            .checked_add(cand_short_floor_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let lin_f = self
            .linear_floor
            .checked_add(cand_linear_floor_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        base.checked_add(short_f)
            .and_then(|v| v.checked_add(lin_f))
            .ok_or(RiskError::ArithmeticOverflow)
    }

    /// Evaluates portfolio `B(P, O)` over explicit leg/order scenario vectors and checks
    /// the `< 2^96` partial-sum domain bound.
    ///
    /// Atomically updates the cached slab, `d_adm`, and floors only after all validations
    /// and arithmetic succeed; on any error the cached state remains unchanged.
    ///
    /// Each slice in `leg_losses_by_scenario` and `order_losses_by_scenario` has stride `S`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on stride mismatch or [`RiskError::ArithmeticOverflow`]
    /// if scenario values violate `< 2^96` bound or `i128` addition overflows.
    pub fn evaluate_portfolio_b(
        &mut self,
        leg_losses_by_scenario: &[i128],
        order_losses_by_scenario: &[i128],
        order_d_adm_terms: &[i128],
        short_option_floor: i128,
        linear_floor: i128,
    ) -> Result<i128, RiskError> {
        let s = self.config.num_scenarios;
        if !leg_losses_by_scenario.len().is_multiple_of(s)
            || !order_losses_by_scenario.len().is_multiple_of(s)
        {
            return Err(RiskError::InvalidInput(
                "scenario vector length must be a multiple of num_scenarios stride S",
            ));
        }
        self.scratch_r_s.fill(0);

        for leg_chunk in leg_losses_by_scenario.chunks_exact(s) {
            for (dst, &val) in self.scratch_r_s.iter_mut().zip(leg_chunk.iter()) {
                if val.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                    return Err(RiskError::ArithmeticOverflow);
                }
                *dst = dst.checked_add(val).ok_or(RiskError::ArithmeticOverflow)?;
                if dst.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                    return Err(RiskError::ArithmeticOverflow);
                }
            }
        }

        for ord_chunk in order_losses_by_scenario.chunks_exact(s) {
            for (dst, &val) in self.scratch_r_s.iter_mut().zip(ord_chunk.iter()) {
                if val > 0 {
                    *dst = dst.checked_add(val).ok_or(RiskError::ArithmeticOverflow)?;
                    if dst.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                }
            }
        }

        let mut d_adm = 0_i128;
        for &d in order_d_adm_terms {
            if d > 0 {
                d_adm = d_adm.checked_add(d).ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        let max_r = self
            .scratch_r_s
            .iter()
            .copied()
            .fold(0_i128, |acc, r| if r > acc { r } else { acc });
        let base = if d_adm > max_r { d_adm } else { max_r };
        let result_b = base
            .checked_add(short_option_floor)
            .and_then(|v| v.checked_add(linear_floor))
            .ok_or(RiskError::ArithmeticOverflow)?;

        core::mem::swap(&mut self.portfolio_r_s, &mut self.scratch_r_s);
        self.d_adm = d_adm;
        self.short_option_floor = short_option_floor;
        self.linear_floor = linear_floor;
        Ok(result_b)
    }

    /// Evaluates the XM3-13b portfolio risk-reducing condition (ADR 0003 §3.3):
    /// `order_cost_term + b_after <= b_before`.
    ///
    /// Under `FeeTreatment::RestingFeesIncluded`, `order_cost_term = q_o * (d_lot + fee_comb_o)`.
    /// Under `FeeTreatment::Adr0014`, `order_cost_term = d_o` (verbatim fee-free XM3-13b).
    #[inline]
    #[must_use]
    pub fn check_xm3_13b_reducing(order_cost_term: i128, b_before: i128, b_after: i128) -> bool {
        let Some(lhs) = order_cost_term.checked_add(b_after) else {
            return false;
        };
        lhs <= b_before
    }
}
