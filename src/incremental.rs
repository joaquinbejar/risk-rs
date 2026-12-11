//! Exact $O(1)$ / $O(S)$ incremental admission aggregates ("Fast Exact Path",
//! ADR 0002 §2 & ADR 0003 §4) with `2^126` overflow immunity and transparent
//! fallback to [`MarginOracle`].

use std::collections::BTreeMap;

use crate::traits::{
    FeeModel, MarginOracle, MarginQuery, RestingOrderExposure, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, NewOrderInput,
    PositionEntry, RejectReason, RiskError, SellFeeBound, Side,
};

const ABS_GUARD_LIMIT: u128 = 1_u128 << 126;
const BPS_SCALE: u128 = 10_000;
const DENSE_SCENARIO_SUM_LIMIT: u128 = 1_u128 << 96;

/// Progressive linear margin tier (`0 < mm_bps <= im_bps <= 10_000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearMarginTier {
    /// Lower notional bound in cash quanta (`tiers[0].floor_notional` must be `0`).
    pub floor_notional: u128,
    /// Initial margin rate in basis points (`<= 10_000`).
    pub im_bps: u32,
    /// Maintenance margin rate in basis points (`<= im_bps`).
    pub mm_bps: u32,
}

/// Validates and evaluates progressive piecewise-linear margin tiers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearTierTable {
    tiers: Vec<LinearMarginTier>,
    cash_quantum: u128,
}

#[derive(Clone, Copy)]
struct U256([u64; 4]);

impl U256 {
    const ZERO: Self = Self([0; 4]);

    #[inline]
    fn from_u128(v: u128) -> Self {
        Self([v as u64, (v >> 64) as u64, 0, 0])
    }

    #[inline]
    fn is_zero(self) -> bool {
        self.0 == [0; 4]
    }

    fn mul_u128(a: u128, b: u128) -> Self {
        let a0 = a & 0xFFFF_FFFF_FFFF_FFFF;
        let a1 = a >> 64;
        let b0 = b & 0xFFFF_FFFF_FFFF_FFFF;
        let b1 = b >> 64;

        let p00 = a0 * b0;
        let p01 = a0 * b1;
        let p10 = a1 * b0;
        let p11 = a1 * b1;

        let l0 = p00 as u64;
        let mid = (p00 >> 64) + (p01 & 0xFFFF_FFFF_FFFF_FFFF) + (p10 & 0xFFFF_FFFF_FFFF_FFFF);
        let l1 = mid as u64;
        let hi = (mid >> 64) + (p01 >> 64) + (p10 >> 64) + p11;
        let l2 = hi as u64;
        let l3 = (hi >> 64) as u64;
        Self([l0, l1, l2, l3])
    }

    fn checked_add(self, rhs: Self) -> Option<Self> {
        let mut out = [0_u64; 4];
        let mut carry = 0_u128;
        for i in 0..4 {
            let sum = u128::from(self.0[i]) + u128::from(rhs.0[i]) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
        }
        if carry != 0 {
            return None;
        }
        Some(Self(out))
    }

    fn bit(&self, idx: usize) -> u64 {
        (self.0[idx / 64] >> (idx % 64)) & 1
    }

    fn set_bit(&mut self, idx: usize) {
        self.0[idx / 64] |= 1_u64 << (idx % 64);
    }

    fn shl1(&mut self) {
        let c0 = self.0[0] >> 63;
        let c1 = self.0[1] >> 63;
        let c2 = self.0[2] >> 63;
        self.0[0] <<= 1;
        self.0[1] = (self.0[1] << 1) | c0;
        self.0[2] = (self.0[2] << 1) | c1;
        self.0[3] = (self.0[3] << 1) | c2;
    }

    fn ge(&self, rhs: &Self) -> bool {
        for i in (0..4).rev() {
            if self.0[i] != rhs.0[i] {
                return self.0[i] > rhs.0[i];
            }
        }
        true
    }

    fn sub_assign(&mut self, rhs: &Self) {
        let mut borrow = 0_u128;
        for i in 0..4 {
            let a = u128::from(self.0[i]);
            let b = u128::from(rhs.0[i]) + borrow;
            if a >= b {
                self.0[i] = (a - b) as u64;
                borrow = 0;
            } else {
                self.0[i] = ((1_u128 << 64) + a - b) as u64;
                borrow = 1;
            }
        }
    }

    fn div_ceil_to_u128(self, den: Self) -> Result<u128, RiskError> {
        if den.is_zero() {
            return Err(RiskError::InvalidInput("denominator must be positive"));
        }
        if self.is_zero() {
            return Ok(0);
        }
        let mut q = Self::ZERO;
        let mut r = Self::ZERO;
        for i in (0..256).rev() {
            r.shl1();
            r.0[0] |= self.bit(i);
            if r.ge(&den) {
                r.sub_assign(&den);
                q.set_bit(i);
            }
        }
        if !r.is_zero() {
            q = q
                .checked_add(Self::from_u128(1))
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        if q.0[2] != 0 || q.0[3] != 0 {
            return Err(RiskError::ArithmeticOverflow);
        }
        Ok(u128::from(q.0[0]) | (u128::from(q.0[1]) << 64))
    }
}

impl LinearTierTable {
    /// Builds a single flat tier (`[0, inf)` at `(im_bps, mm_bps)`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on invalid rates or zero `cash_quantum`.
    pub fn flat(im_bps: u32, mm_bps: u32, cash_quantum: u128) -> Result<Self, RiskError> {
        Self::new(
            vec![LinearMarginTier {
                floor_notional: 0,
                im_bps,
                mm_bps,
            }],
            cash_quantum,
        )
    }

    /// Validates that tiers start at `0`, strictly ascend in `floor_notional`, have
    /// `0 < mm_bps <= im_bps <= 10_000`, and have non-decreasing `im_bps` (convexity).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if convexity or range invariants fail.
    pub fn new(tiers: Vec<LinearMarginTier>, cash_quantum: u128) -> Result<Self, RiskError> {
        if tiers.is_empty() || cash_quantum == 0 {
            return Err(RiskError::InvalidConfig(
                "linear margin table requires non-empty tiers and cash_quantum > 0",
            ));
        }
        if tiers[0].floor_notional != 0 {
            return Err(RiskError::InvalidConfig(
                "linear margin table must start at floor_notional = 0",
            ));
        }
        for (idx, tier) in tiers.iter().enumerate() {
            if tier.mm_bps == 0 || tier.mm_bps > tier.im_bps || tier.im_bps > 10_000 {
                return Err(RiskError::InvalidConfig(
                    "tier rates must satisfy 0 < mm_bps <= im_bps <= 10_000",
                ));
            }
            if idx > 0 {
                let prev = &tiers[idx - 1];
                if tier.floor_notional <= prev.floor_notional {
                    return Err(RiskError::InvalidConfig(
                        "tier floor_notional must be strictly ascending",
                    ));
                }
                if tier.im_bps < prev.im_bps || tier.mm_bps < prev.mm_bps {
                    return Err(RiskError::InvalidConfig(
                        "tier margin rates must be non-decreasing for convexity (WorstCaseFillSubset)",
                    ));
                }
            }
        }
        Ok(Self {
            tiers,
            cash_quantum,
        })
    }

    /// Cash quantum unit configured for this table.
    #[must_use]
    pub const fn cash_quantum(&self) -> u128 {
        self.cash_quantum
    }

    fn compute_margins_u256(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        let q_n = raw_num / contract_den;
        let r_n = raw_num % contract_den;
        let mut im_num = U256::ZERO;
        let mut mm_num = U256::ZERO;

        for (idx, tier) in self.tiers.iter().enumerate() {
            if q_n < tier.floor_notional || (q_n == tier.floor_notional && r_n == 0) {
                break;
            }
            let upper = self
                .tiers
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let slice_num = if q_n >= upper {
                (upper - tier.floor_notional) * contract_den
            } else {
                raw_num - tier.floor_notional * contract_den
            };
            im_num = im_num
                .checked_add(U256::mul_u128(slice_num, u128::from(tier.im_bps)))
                .ok_or(RiskError::ArithmeticOverflow)?;
            if compute_mm {
                mm_num = mm_num
                    .checked_add(U256::mul_u128(slice_num, u128::from(tier.mm_bps)))
                    .ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        let den_u256 = U256::mul_u128(
            contract_den
                .checked_mul(BPS_SCALE)
                .ok_or(RiskError::ArithmeticOverflow)?,
            self.cash_quantum,
        );
        let im_units = im_num.div_ceil_to_u128(den_u256)?;
        let im_quanta = im_units
            .checked_mul(self.cash_quantum)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let im = i128::try_from(im_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;

        let mm = if compute_mm {
            let mm_units = mm_num.div_ceil_to_u128(den_u256)?;
            let mm_quanta = mm_units
                .checked_mul(self.cash_quantum)
                .ok_or(RiskError::ArithmeticOverflow)?;
            i128::try_from(mm_quanta).map_err(|_| RiskError::ArithmeticOverflow)?
        } else {
            0
        };
        Ok((im, mm))
    }

    #[inline]
    fn compute_margins_inner(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, and contract_den must be positive",
            ));
        }
        if lots == 0 || mark_ticks == 0 {
            return Ok((0, 0));
        }
        let raw_num = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;

        let q_n = raw_num / contract_den;
        let r_n = raw_num % contract_den;

        let mut im_num = 0_u128;
        let mut mm_num = 0_u128;
        for (idx, tier) in self.tiers.iter().enumerate() {
            if q_n < tier.floor_notional || (q_n == tier.floor_notional && r_n == 0) {
                break;
            }
            let upper = self
                .tiers
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let slice_num = if q_n >= upper {
                (upper - tier.floor_notional) * contract_den
            } else {
                raw_num - tier.floor_notional * contract_den
            };
            let Some(im_term) = slice_num.checked_mul(u128::from(tier.im_bps)) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            let Some(next_im) = im_num.checked_add(im_term) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            im_num = next_im;
            if compute_mm {
                let Some(mm_term) = slice_num.checked_mul(u128::from(tier.mm_bps)) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                let Some(next_mm) = mm_num.checked_add(mm_term) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                mm_num = next_mm;
            }
        }

        if contract_den == 1 && self.cash_quantum == 1 {
            let im = quantize_fee_quanta(im_num, BPS_SCALE, 1, true)?;
            let mm = if compute_mm {
                quantize_fee_quanta(mm_num, BPS_SCALE, 1, true)?
            } else {
                0
            };
            return Ok((im, mm));
        }

        let Some(den) = contract_den.checked_mul(BPS_SCALE) else {
            return self.compute_margins_u256(raw_num, contract_den, compute_mm);
        };
        if den.checked_mul(self.cash_quantum).is_none() {
            return self.compute_margins_u256(raw_num, contract_den, compute_mm);
        }
        let im = quantize_fee_quanta(im_num, den, self.cash_quantum, true)?;
        let mm = if compute_mm {
            quantize_fee_quanta(mm_num, den, self.cash_quantum, true)?
        } else {
            0
        };
        Ok((im, mm))
    }

    /// Computes exact `(initial_margin, maintenance_margin)` for signed lots `lots`,
    /// rounding up once to `cash_quantum`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers or [`RiskError::ArithmeticOverflow`]
    /// if notional/tier multiplication overflows.
    pub fn margin_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<(i128, i128), RiskError> {
        self.compute_margins_inner(lots, mark_ticks, lot_size, contract_num, contract_den, true)
    }

    /// Computes exact initial margin only for signed lots `lots`, rounding up once to
    /// `cash_quantum`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers or [`RiskError::ArithmeticOverflow`]
    /// if notional/tier multiplication overflows.
    pub fn im_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        self.compute_margins_inner(
            lots,
            mark_ticks,
            lot_size,
            contract_num,
            contract_den,
            false,
        )
        .map(|(im, _)| im)
    }
}

/// Telemetry counters matching Xynthex `M2Stats` (`answered`, `fallbacks`, `builds`, `deferred`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CacheStats {
    /// Number of admission queries answered directly by the fast exact cache.
    pub answered: u64,
    /// Number of queries that fell back to [`MarginOracle`] (`ABS >= 2^126`, uncertified fee, etc.).
    pub fallbacks: u64,
    /// Number of full per-account cache rebuilds from resting positions/orders.
    pub builds: u64,
    /// Number of deferred rebuilds triggered by mark/index epoch advances.
    pub deferred: u64,
}

/// Computes signed per-lot mark loss `d_lot` (positive = adverse relative to mark)
/// and unsigned 1-lot cash principal ceiling for buy reservations.
#[inline]
pub fn per_lot_mark_delta_and_principal(
    side: Side,
    limit_ticks: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_quantum: u128,
) -> Result<(i128, i128), RiskError> {
    if lot_size == 0 || contract_num == 0 || contract_den == 0 || cash_quantum == 0 {
        return Err(RiskError::InvalidInput(
            "lot_size, contract_num, contract_den, and cash_quantum must be positive",
        ));
    }
    let scale = lot_size
        .checked_mul(contract_num)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let principal_num = limit_ticks
        .checked_mul(scale)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let principal = quantize_fee_quanta(principal_num, contract_den, cash_quantum, true)?;

    let d_lot = match side {
        Side::Buy => {
            if limit_ticks >= mark_ticks {
                let diff = limit_ticks - mark_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                quantize_fee_quanta(num, contract_den, cash_quantum, true)?
            } else {
                let diff = mark_ticks - limit_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                -quantize_fee_quanta(num, contract_den, cash_quantum, false)?
            }
        }
        Side::Sell => {
            if mark_ticks >= limit_ticks {
                let diff = mark_ticks - limit_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                quantize_fee_quanta(num, contract_den, cash_quantum, true)?
            } else {
                let diff = limit_ticks - mark_ticks;
                let num = diff
                    .checked_mul(scale)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                -quantize_fee_quanta(num, contract_den, cash_quantum, false)?
            }
        }
    };
    Ok((d_lot, principal))
}

/// Computes `(frag_loss_o, raw_loss_o, res_o, per_lot_fee_term, per_lot_combined_signed)` for a
/// single order under `fee_treatment` and `FeeModel` invariants (ADR 0003 §2 & §3).
#[allow(clippy::too_many_arguments)]
pub fn compute_order_risk_terms(
    instrument: InstrumentId,
    kind: InstrumentKind,
    side: Side,
    qty_lots: u64,
    limit_ticks: u128,
    mark_ticks: u128,
    index_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_quantum: u128,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> Result<(i128, i128, i128, i128, i128), RejectReason> {
    if lot_size == 0
        || contract_num == 0
        || contract_den == 0
        || cash_quantum == 0
        || (kind != InstrumentKind::Option && mark_ticks == 0)
    {
        return Err(RejectReason::InvalidState);
    }
    let (d_lot, principal_per_lot) = per_lot_mark_delta_and_principal(
        side,
        limit_ticks,
        mark_ticks,
        lot_size,
        contract_num,
        contract_den,
        cash_quantum,
    )
    .map_err(|err| match err {
        RiskError::InvalidInput(_) | RiskError::InvalidConfig(_) => RejectReason::InvalidState,
        _ => RejectReason::ArithmeticOverflow,
    })?;

    let qty_i128 = i128::from(qty_lots);
    let cq_i128 = i128::try_from(cash_quantum).map_err(|_| RejectReason::ArithmeticOverflow)?;
    let raw_d_order = qty_i128
        .checked_mul(d_lot)
        .ok_or(RejectReason::ArithmeticOverflow)?;

    let is_spot_buy = kind == InstrumentKind::Spot && side == Side::Buy;

    match fee_treatment {
        FeeTreatment::RestingFeesIncluded => {
            let fee_ind = fee_model
                .max_fee_per_lot_index_independent(instrument, side, limit_ticks)
                .map_err(|_| RejectReason::InvalidState)?;
            let frag_fee = qty_i128
                .checked_mul(fee_ind)
                .ok_or(RejectReason::ArithmeticOverflow)?;

            let per_lot_combined_signed = match (side, fee_model.sell_fee_bound(instrument)) {
                (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => d_lot
                    .checked_add(fee_ind)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => d_lot
                    .checked_add(fee_ind)
                    .and_then(|v| v.checked_add(cq_i128))
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => fee_model
                    .certified_max_loss_plus_fee_per_lot(
                        instrument,
                        Side::Sell,
                        limit_ticks,
                        mark_ticks,
                        index_ticks,
                    )
                    .map_err(|_| RejectReason::InvalidState)?
                    .ok_or(RejectReason::FeeUncertified)?,
            };

            let res_o = if is_spot_buy {
                let per_lot_res = principal_per_lot
                    .checked_add(fee_ind)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                qty_i128
                    .checked_mul(per_lot_res)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            } else {
                0
            };

            let frag_loss_o = if is_spot_buy {
                0
            } else {
                let pos_per_lot = if per_lot_combined_signed > 0 {
                    per_lot_combined_signed
                } else {
                    0
                };
                qty_i128
                    .checked_mul(pos_per_lot)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            };

            Ok((
                frag_loss_o,
                raw_d_order,
                res_o,
                frag_fee,
                per_lot_combined_signed,
            ))
        }
        FeeTreatment::Adr0014 => {
            let cand_max_fee = fee_model
                .max_fee_order(instrument, side, limit_ticks, qty_lots, index_ticks)
                .map_err(|_| RejectReason::InvalidState)?;
            let fee_at_idx = fee_model
                .max_fee_per_lot_at_index(instrument, side, limit_ticks, index_ticks)
                .map_err(|_| RejectReason::InvalidState)?;

            let res_o = if is_spot_buy {
                let per_lot_res = principal_per_lot
                    .checked_add(fee_at_idx)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                qty_i128
                    .checked_mul(per_lot_res)
                    .ok_or(RejectReason::ArithmeticOverflow)?
            } else {
                0
            };

            let raw_loss_pos = if is_spot_buy {
                0
            } else if raw_d_order > 0 {
                raw_d_order
            } else {
                0
            };
            // Note: Adr0014 excludes resting fees from D_adm/dv_i; candidate deducts cand_max_fee.
            Ok((raw_loss_pos, raw_d_order, res_o, cand_max_fee, d_lot))
        }
    }
}

/// Cached per-instrument aggregate state for O(1) incremental additive evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct LineAggregate {
    instrument_id: InstrumentId,
    kind: InstrumentKind,
    q_lots: i64,
    mark_price_ticks: u128,
    index_price_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    tick_size: u128,
    buys_lots: u64,
    sells_lots: u64,
    reducing_buys: u64,
    reducing_sells: u64,
    res_quanta: i128,
    frag_loss_sum: i128,
    raw_loss_pos_sum: i128,
    cash_buy_net: i128,
    cash_sell_net: i128,
    value_old: i128,
    value_new: i128,
    dv_quanta: i128,
    im0: i128,
    mm0: i128,
    im_b: i128,
    im_s: i128,
    im_req: i128,
    mm_req: i128,
    req_line: i128,
    line_abs: u128,
    accum_bad: bool,
    bad_line: bool,
}

impl LineAggregate {
    #[inline]
    fn from_position(pos: &PositionEntry) -> Self {
        Self {
            instrument_id: pos.instrument_id,
            kind: pos.kind,
            q_lots: pos.position_lots,
            mark_price_ticks: pos.mark_price_ticks,
            index_price_ticks: pos.index_price_ticks,
            lot_size: pos.lot_size,
            contract_num: pos.contract_num,
            contract_den: pos.contract_den,
            tick_size: pos.tick_size,
            ..Self::default()
        }
    }

    #[inline]
    fn from_resting(ord: &RestingOrderExposure) -> Self {
        Self {
            instrument_id: ord.instrument_id,
            kind: ord.kind,
            q_lots: 0,
            mark_price_ticks: ord.mark_price_ticks,
            index_price_ticks: ord.index_price_ticks,
            lot_size: ord.lot_size,
            contract_num: ord.contract_num,
            contract_den: ord.contract_den,
            tick_size: ord.tick_size,
            ..Self::default()
        }
    }

    #[inline]
    fn from_candidate(cand: &NewOrderInput) -> Self {
        Self {
            instrument_id: cand.instrument_id,
            kind: cand.kind,
            q_lots: 0,
            mark_price_ticks: cand.mark_price_ticks,
            index_price_ticks: cand.index_price_ticks,
            lot_size: cand.lot_size,
            contract_num: cand.contract_num,
            contract_den: cand.contract_den,
            tick_size: cand.tick_size,
            ..Self::default()
        }
    }

    #[inline]
    fn is_empty_line(&self) -> bool {
        self.q_lots == 0
            && self.buys_lots == 0
            && self.sells_lots == 0
            && self.res_quanta == 0
            && self.frag_loss_sum == 0
            && self.raw_loss_pos_sum == 0
    }

    #[inline]
    fn terms_valid(&self) -> bool {
        self.lot_size > 0
            && self.contract_num > 0
            && self.contract_den > 0
            && self.tick_size > 0
            && (self.kind == InstrumentKind::Option || self.mark_price_ticks > 0)
    }

    fn apply_resting_order(&mut self, cash_quantum: u128, ord: &RestingOrderExposure) {
        if ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            self.accum_bad = true;
            return;
        }
        match ord.side {
            Side::Buy => {
                let Some(next_b) = self.buys_lots.checked_add(ord.qty_lots) else {
                    self.accum_bad = true;
                    return;
                };
                self.buys_lots = next_b;
                if self.q_lots < 0 {
                    let Some(next_rb) = self.reducing_buys.checked_add(ord.qty_lots) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.reducing_buys = next_rb;
                }
            }
            Side::Sell => {
                let Some(next_s) = self.sells_lots.checked_add(ord.qty_lots) else {
                    self.accum_bad = true;
                    return;
                };
                self.sells_lots = next_s;
                if self.q_lots > 0 {
                    let Some(next_rs) = self.reducing_sells.checked_add(ord.qty_lots) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.reducing_sells = next_rs;
                }
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            let Some(next_res) = self.res_quanta.checked_add(ord.res_quanta) else {
                self.accum_bad = true;
                return;
            };
            self.res_quanta = next_res;
        } else {
            let Some(next_frag) = self.frag_loss_sum.checked_add(ord.frag_loss_quanta) else {
                self.accum_bad = true;
                return;
            };
            self.frag_loss_sum = next_frag;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            let Some(next_raw) = self.raw_loss_pos_sum.checked_add(raw_pos) else {
                self.accum_bad = true;
                return;
            };
            self.raw_loss_pos_sum = next_raw;
            let Ok(cash_move) = IncrementalAccountCache::order_cash_signed_cq(
                cash_quantum,
                ord.side,
                ord.qty_lots,
                ord.limit_price_ticks,
                ord.lot_size,
                ord.contract_num,
                ord.contract_den,
            ) else {
                self.accum_bad = true;
                return;
            };
            match ord.side {
                Side::Buy => {
                    let Some(next_cb) = self.cash_buy_net.checked_add(cash_move) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.cash_buy_net = next_cb;
                }
                Side::Sell => {
                    let Some(next_cs) = self.cash_sell_net.checked_add(cash_move) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.cash_sell_net = next_cs;
                }
            }
        }
    }

    fn apply_resting_order_checked(
        &mut self,
        cash_quantum: u128,
        ord: &RestingOrderExposure,
    ) -> Result<(), RiskError> {
        let cash_move =
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                0
            } else {
                IncrementalAccountCache::order_cash_signed_cq(
                    cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?
            };
        match ord.side {
            Side::Buy => {
                self.buys_lots = self
                    .buys_lots
                    .checked_add(ord.qty_lots)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                if self.q_lots < 0 {
                    self.reducing_buys = self.reducing_buys.saturating_add(ord.qty_lots);
                }
            }
            Side::Sell => {
                self.sells_lots = self
                    .sells_lots
                    .checked_add(ord.qty_lots)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                if self.q_lots > 0 {
                    self.reducing_sells = self.reducing_sells.saturating_add(ord.qty_lots);
                }
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            self.res_quanta = self
                .res_quanta
                .checked_add(ord.res_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
        } else {
            self.frag_loss_sum = self
                .frag_loss_sum
                .checked_add(ord.frag_loss_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            self.raw_loss_pos_sum = self
                .raw_loss_pos_sum
                .checked_add(raw_pos)
                .ok_or(RiskError::ArithmeticOverflow)?;
            match ord.side {
                Side::Buy => {
                    self.cash_buy_net = self
                        .cash_buy_net
                        .checked_add(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    self.cash_sell_net = self
                        .cash_sell_net
                        .checked_add(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
        }
        Ok(())
    }

    fn remove_resting_order_checked(
        &mut self,
        cash_quantum: u128,
        ord: &RestingOrderExposure,
    ) -> Result<(), RiskError> {
        let cash_move =
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                0
            } else {
                IncrementalAccountCache::order_cash_signed_cq(
                    cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?
            };
        match ord.side {
            Side::Buy => {
                if self.buys_lots < ord.qty_lots {
                    return Err(RiskError::InvalidInput("remove_order exceeds buys_lots"));
                }
                self.buys_lots -= ord.qty_lots;
                self.reducing_buys = self.reducing_buys.saturating_sub(ord.qty_lots);
            }
            Side::Sell => {
                if self.sells_lots < ord.qty_lots {
                    return Err(RiskError::InvalidInput("remove_order exceeds sells_lots"));
                }
                self.sells_lots -= ord.qty_lots;
                self.reducing_sells = self.reducing_sells.saturating_sub(ord.qty_lots);
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            self.res_quanta = self
                .res_quanta
                .checked_sub(ord.res_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
        } else {
            self.frag_loss_sum = self
                .frag_loss_sum
                .checked_sub(ord.frag_loss_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            self.raw_loss_pos_sum = self
                .raw_loss_pos_sum
                .checked_sub(raw_pos)
                .ok_or(RiskError::ArithmeticOverflow)?;
            match ord.side {
                Side::Buy => {
                    self.cash_buy_net = self
                        .cash_buy_net
                        .checked_sub(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    self.cash_sell_net = self
                        .cash_sell_net
                        .checked_sub(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
        }
        Ok(())
    }
}

/// Per-account exact fixed-point incremental evaluator (ADR 0003 §4.A).
#[derive(Debug, Clone)]
pub struct IncrementalAccountCache {
    account: AccountId,
    semantics: FillSubsetSemantics,
    fee_treatment: FeeTreatment,
    tier_table: LinearTierTable,
    lines: BTreeMap<InstrumentId, LineAggregate>,
    total_res: i128,
    total_req_lines: i128,
    abs_sum: u128,
    bad_count: usize,
    marks_epoch: u64,
    built: bool,
    incremental_dirty: bool,
    tracked_positions_len: usize,
    tracked_resting_len: usize,
    tracked_positions_ptr: usize,
    tracked_resting_ptr: usize,
    tracked_positions_digest: u64,
    tracked_resting_digest: u64,
    stats: CacheStats,
}

#[inline]
fn mix_u64(acc: u64, val: u64) -> u64 {
    let mut x = acc ^ val;
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x.rotate_left(27)
}

#[inline]
fn mix_u128(acc: u64, val: u128) -> u64 {
    let lo = mix_u64(acc, val as u64);
    mix_u64(lo, (val >> 64) as u64)
}

impl IncrementalAccountCache {
    /// Creates an incremental cache for `account`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] for the invalid combination
    /// `(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::RestingFeesIncluded)`.
    pub fn new(
        account: AccountId,
        semantics: FillSubsetSemantics,
        fee_treatment: FeeTreatment,
        tier_table: LinearTierTable,
    ) -> Result<Self, RiskError> {
        if semantics == FillSubsetSemantics::AllOrdersFilled
            && fee_treatment == FeeTreatment::RestingFeesIncluded
        {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is forbidden; AllOrdersFilled requires FeeTreatment::Adr0014",
            ));
        }
        Ok(Self {
            account,
            semantics,
            fee_treatment,
            tier_table,
            lines: BTreeMap::new(),
            total_res: 0,
            total_req_lines: 0,
            abs_sum: 0,
            bad_count: 0,
            marks_epoch: 0,
            built: false,
            incremental_dirty: false,
            tracked_positions_len: 0,
            tracked_resting_len: 0,
            tracked_positions_ptr: 0,
            tracked_resting_ptr: 0,
            tracked_positions_digest: 0,
            tracked_resting_digest: 0,
            stats: CacheStats::default(),
        })
    }

    /// Returns telemetry counters (`answered`, `fallbacks`, `builds`, `deferred`).
    #[must_use]
    pub const fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Returns the current marks epoch stored in the cache.
    #[must_use]
    pub const fn marks_epoch(&self) -> u64 {
        self.marks_epoch
    }

    fn positions_digest(positions: &[PositionEntry]) -> u64 {
        let mut h = 0x517C_C1B7_2722_0A95_u64;
        for p in positions {
            h = mix_u64(h, p.instrument_id.0);
            h = mix_u64(h, p.position_lots as u64);
            h = mix_u128(h, p.mark_price_ticks);
            h = mix_u128(h, p.index_price_ticks);
            h = mix_u128(h, p.lot_size);
            h = mix_u128(h, p.contract_num);
            h = mix_u128(h, p.contract_den);
            h = mix_u128(h, p.tick_size);
        }
        h
    }

    fn resting_digest(resting: &[RestingOrderExposure]) -> u64 {
        let mut h = 0x9E37_79B9_7F4A_7C15_u64;
        for r in resting {
            h = mix_u64(h, r.instrument_id.0);
            h = mix_u64(h, r.qty_lots);
            h = mix_u128(h, r.limit_price_ticks);
            h = mix_u128(h, r.mark_price_ticks);
            h = mix_u128(h, r.index_price_ticks);
            h = mix_u128(h, r.frag_loss_quanta as u128);
            h = mix_u128(h, r.raw_loss_quanta as u128);
            h = mix_u128(h, r.res_quanta as u128);
        }
        h
    }

    /// Rebuilds the incremental cache from current host positions and resting orders.
    pub fn rebuild(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        marks_epoch: u64,
    ) {
        self.lines.clear();
        self.marks_epoch = marks_epoch;
        self.built = true;
        self.incremental_dirty = false;
        self.tracked_positions_len = positions.len();
        self.tracked_resting_len = resting.len();
        self.tracked_positions_ptr = positions.as_ptr() as usize;
        self.tracked_resting_ptr = resting.as_ptr() as usize;
        self.tracked_positions_digest = Self::positions_digest(positions);
        self.tracked_resting_digest = Self::resting_digest(resting);
        self.stats.builds = self.stats.builds.saturating_add(1);

        for pos in positions {
            let line = LineAggregate::from_position(pos);
            self.lines.insert(pos.instrument_id, line);
        }

        let cash_quantum = self.tier_table.cash_quantum;
        for ord in resting {
            let line = self
                .lines
                .entry(ord.instrument_id)
                .or_insert_with(|| LineAggregate::from_resting(ord));
            line.apply_resting_order(cash_quantum, ord);
        }

        self.recompute_totals();
    }

    #[inline]
    pub(crate) fn order_cash_signed_cq(
        cash_quantum: u128,
        side: Side,
        qty: u64,
        limit_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 || cash_quantum == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, contract_den, and cash_quantum must be positive",
            ));
        }
        let raw = u128::from(qty)
            .checked_mul(limit_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let ceil = matches!(side, Side::Buy);
        let q = quantize_fee_quanta(raw, contract_den, cash_quantum, ceil)?;
        Ok(match side {
            Side::Buy => -q,
            Side::Sell => q,
        })
    }

    #[inline]
    pub(crate) fn signed_value_cq(
        cash_quantum: u128,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 || cash_quantum == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, contract_den, and cash_quantum must be positive",
            ));
        }
        if lots == 0 || mark_ticks == 0 {
            return Ok(0);
        }
        let raw = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mag = quantize_fee_quanta(raw, contract_den, cash_quantum, false)?;
        Ok(if lots < 0 { -mag } else { mag })
    }

    #[inline]
    fn line_abs_from(line: &LineAggregate) -> u128 {
        line.cash_buy_net
            .unsigned_abs()
            .saturating_add(line.cash_sell_net.unsigned_abs())
            .saturating_add(line.value_new.unsigned_abs())
            .saturating_add(line.value_old.unsigned_abs())
            .saturating_add(line.dv_quanta.unsigned_abs())
            .saturating_add(line.im_req.unsigned_abs())
            .saturating_add(line.mm_req.unsigned_abs())
    }

    fn recompute_line_with(
        tier_table: &LinearTierTable,
        semantics: FillSubsetSemantics,
        fee_treatment: FeeTreatment,
        line: &mut LineAggregate,
    ) -> Result<(i128, i128, u128), RiskError> {
        if line.accum_bad || !line.terms_valid() {
            return Err(RiskError::InvalidInput("invalid or overflowed line state"));
        }

        let buys = i128::from(line.buys_lots);
        let sells = i128::from(line.sells_lots);
        let q = i128::from(line.q_lots);
        let lot_budget = q
            .unsigned_abs()
            .checked_add(buys.unsigned_abs())
            .and_then(|v| v.checked_add(sells.unsigned_abs()))
            .ok_or(RiskError::ArithmeticOverflow)?;
        if lot_budget > (i64::MAX as u128) {
            return Err(RiskError::ArithmeticOverflow);
        }

        let value_old = Self::signed_value_cq(
            tier_table.cash_quantum,
            q,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;
        let new_lots = q
            .checked_add(buys)
            .and_then(|v| v.checked_sub(sells))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let value_new = Self::signed_value_cq(
            tier_table.cash_quantum,
            new_lots,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;

        let (im0, mm0, im_b, im_s, im_req, mm_req, dv) = if line.kind == InstrumentKind::Spot {
            (0, 0, 0, 0, 0, 0, 0)
        } else {
            match semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let q_plus_b = q.checked_add(buys).ok_or(RiskError::ArithmeticOverflow)?;
                    let q_minus_s = q.checked_sub(sells).ok_or(RiskError::ArithmeticOverflow)?;
                    let (im0, mm0) = tier_table.margin_for_lots(
                        q,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let im_b = if buys == 0 {
                        im0
                    } else {
                        tier_table.im_for_lots(
                            q_plus_b,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let im_s = if sells == 0 {
                        im0
                    } else {
                        tier_table.im_for_lots(
                            q_minus_s,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let im = im0.max(im_b).max(im_s);
                    let dv = match fee_treatment {
                        FeeTreatment::RestingFeesIncluded => line.frag_loss_sum,
                        FeeTreatment::Adr0014 => line.raw_loss_pos_sum,
                    };
                    (im0, mm0, im_b, im_s, im, mm0, dv)
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let (im0, mm0) = tier_table.margin_for_lots(
                        q,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let (im, mm) = if buys == 0 && sells == 0 {
                        (im0, mm0)
                    } else {
                        tier_table.margin_for_lots(
                            new_lots,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let dv = line
                        .cash_buy_net
                        .checked_add(line.cash_sell_net)
                        .and_then(|v| v.checked_add(value_new))
                        .and_then(|v| v.checked_sub(value_old))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    (im0, mm0, im, im, im, mm, dv)
                }
            }
        };

        let req = match semantics {
            FillSubsetSemantics::WorstCaseFillSubset => im_req
                .checked_add(dv)
                .ok_or(RiskError::ArithmeticOverflow)?,
            FillSubsetSemantics::AllOrdersFilled => im_req
                .checked_sub(dv)
                .ok_or(RiskError::ArithmeticOverflow)?,
        };

        line.value_old = value_old;
        line.value_new = value_new;
        line.dv_quanta = dv;
        line.im0 = im0;
        line.mm0 = mm0;
        line.im_b = im_b;
        line.im_s = im_s;
        line.im_req = im_req;
        line.mm_req = mm_req;
        line.req_line = req;
        line.line_abs = Self::line_abs_from(line);

        Ok((line.res_quanta, req, line.line_abs))
    }

    fn recompute_totals(&mut self) {
        let mut total_res = 0_i128;
        let mut total_req = 0_i128;
        let mut abs_sum = 0_u128;
        let mut bad_count = 0_usize;

        let tier_table = &self.tier_table;
        let semantics = self.semantics;
        let fee_treatment = self.fee_treatment;

        for line in self.lines.values_mut() {
            match Self::recompute_line_with(tier_table, semantics, fee_treatment, line) {
                Ok((res, req, l_abs)) => {
                    if let (Some(next_res), Some(next_req)) =
                        (total_res.checked_add(res), total_req.checked_add(req))
                    {
                        line.bad_line = false;
                        total_res = next_res;
                        total_req = next_req;
                        abs_sum = abs_sum.saturating_add(l_abs);
                    } else {
                        line.bad_line = true;
                        bad_count += 1;
                    }
                }
                Err(_) => {
                    line.bad_line = true;
                    bad_count += 1;
                }
            }
        }
        self.total_res = total_res;
        self.total_req_lines = total_req;
        self.abs_sum = abs_sum;
        self.bad_count = bad_count;
    }

    fn recompute_abs_sum(&self) -> u128 {
        self.lines
            .values()
            .filter(|l| !l.bad_line)
            .fold(0_u128, |acc, l| acc.saturating_add(l.line_abs))
    }

    fn commit_line_delta(
        &mut self,
        inst: InstrumentId,
        old: Option<&LineAggregate>,
        mut new_line: LineAggregate,
    ) -> Result<(), RiskError> {
        let (had_old, old_bad, old_res, old_req, old_abs) = match old {
            Some(l) => (true, l.bad_line, l.res_quanta, l.req_line, l.line_abs),
            None => (false, false, 0, 0, 0),
        };
        let (new_bad, new_res, new_req, new_abs) = match Self::recompute_line_with(
            &self.tier_table,
            self.semantics,
            self.fee_treatment,
            &mut new_line,
        ) {
            Ok((res, req, l_abs)) => {
                new_line.bad_line = false;
                (false, res, req, l_abs)
            }
            Err(_) => {
                new_line.bad_line = true;
                (true, 0, 0, 0)
            }
        };

        let next_total_res = self
            .total_res
            .checked_sub(if old_bad { 0 } else { old_res })
            .and_then(|v| v.checked_add(if new_bad { 0 } else { new_res }))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let next_total_req = self
            .total_req_lines
            .checked_sub(if old_bad { 0 } else { old_req })
            .and_then(|v| v.checked_add(if new_bad { 0 } else { new_req }))
            .ok_or(RiskError::ArithmeticOverflow)?;

        let old_bad_n = usize::from(had_old && old_bad);
        let new_bad_n = usize::from(new_bad);
        self.bad_count = self.bad_count - old_bad_n + new_bad_n;
        self.total_res = next_total_res;
        self.total_req_lines = next_total_req;

        let remove_line = !new_bad && new_line.is_empty_line();
        if remove_line {
            self.lines.remove(&inst);
        } else if let Some(slot) = self.lines.get_mut(&inst) {
            *slot = new_line;
        } else {
            self.lines.insert(inst, new_line);
        }

        if self.abs_sum == u128::MAX && old_abs > 0 {
            self.abs_sum = self.recompute_abs_sum();
        } else {
            self.abs_sum = self
                .abs_sum
                .saturating_sub(if old_bad { 0 } else { old_abs })
                .saturating_add(if new_bad { 0 } else { new_abs });
        }
        Ok(())
    }

    /// Incrementally applies a newly committed resting order to its single instrument line,
    /// adjusting `total_res`, `total_req_lines`, `abs_sum`, and `bad_count` by delta.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark or
    /// [`RiskError::ArithmeticOverflow`] if `i128` accumulation overflows.
    pub fn apply_order(&mut self, ord: &RestingOrderExposure) -> Result<(), RiskError> {
        if ord.qty_lots == 0
            || ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "apply_order requires positive qty_lots, multipliers, tick_size, and non-option mark",
            ));
        }

        let existing = self.lines.get(&ord.instrument_id).copied();
        let mut line = existing.unwrap_or_else(|| LineAggregate::from_resting(ord));
        line.apply_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        self.commit_line_delta(ord.instrument_id, existing.as_ref(), line)?;
        self.built = true;
        self.incremental_dirty = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_add(1);
        Ok(())
    }

    /// Incrementally removes a resting order (cancel or release) from its single instrument line,
    /// adjusting cache totals by delta.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument line or quantities are absent/invalid,
    /// or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn remove_order(&mut self, ord: &RestingOrderExposure) -> Result<(), RiskError> {
        if ord.qty_lots == 0
            || ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "remove_order requires positive qty_lots, multipliers, tick_size, and non-option mark",
            ));
        }
        let Some(old_line) = self.lines.get(&ord.instrument_id).copied() else {
            return Err(RiskError::InvalidInput(
                "remove_order target instrument not present in cache",
            ));
        };
        let mut line = old_line;
        line.remove_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        self.commit_line_delta(ord.instrument_id, Some(&old_line), line)?;
        self.built = true;
        self.incremental_dirty = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        Ok(())
    }

    /// Incrementally applies an execution fill of `filled_lots` against `old_ord`, replacing any
    /// remaining resting order with `new_ord` (`None` on full fill) and updating position `q_lots`.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid fill sizes or arithmetic overflow.
    pub fn on_fill(
        &mut self,
        old_ord: &RestingOrderExposure,
        new_ord: Option<&RestingOrderExposure>,
        filled_lots: u64,
    ) -> Result<(), RiskError> {
        if filled_lots == 0 {
            return Ok(());
        }
        if filled_lots > old_ord.qty_lots {
            return Err(RiskError::InvalidInput(
                "filled_lots exceeds order qty_lots",
            ));
        }
        if old_ord.lot_size == 0
            || old_ord.contract_num == 0
            || old_ord.contract_den == 0
            || old_ord.tick_size == 0
            || (old_ord.kind != InstrumentKind::Option && old_ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput("invalid order multipliers or mark"));
        }
        if let Some(next_ord) = new_ord {
            if next_ord.instrument_id != old_ord.instrument_id || next_ord.side != old_ord.side {
                return Err(RiskError::InvalidInput(
                    "replacement order must match instrument_id and side",
                ));
            }
            if next_ord.lot_size == 0
                || next_ord.contract_num == 0
                || next_ord.contract_den == 0
                || next_ord.tick_size == 0
                || (next_ord.kind != InstrumentKind::Option && next_ord.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "invalid replacement order multipliers or mark",
                ));
            }
        }

        let Some(old_line) = self.lines.get(&old_ord.instrument_id).copied() else {
            return Err(RiskError::InvalidInput(
                "on_fill target instrument not present in cache",
            ));
        };
        let mut line = old_line;

        line.remove_resting_order_checked(self.tier_table.cash_quantum, old_ord)?;
        if let Some(next_ord) = new_ord {
            line.apply_resting_order_checked(self.tier_table.cash_quantum, next_ord)?;
        }

        let fill_signed = match old_ord.side {
            Side::Buy => i64::try_from(filled_lots).map_err(|_| RiskError::ArithmeticOverflow)?,
            Side::Sell => {
                let pos = i64::try_from(filled_lots).map_err(|_| RiskError::ArithmeticOverflow)?;
                pos.checked_neg().ok_or(RiskError::ArithmeticOverflow)?
            }
        };
        if line.kind != InstrumentKind::Spot {
            line.q_lots = line
                .q_lots
                .checked_add(fill_signed)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        line.reducing_buys = if line.q_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if line.q_lots > 0 { line.sells_lots } else { 0 };

        self.commit_line_delta(old_ord.instrument_id, Some(&old_line), line)?;
        self.built = true;
        self.incremental_dirty = true;
        if new_ord.is_none() {
            self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        }
        Ok(())
    }

    /// Incrementally updates signed `position_lots` for an instrument already present in the cache.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `instrument` is absent and `position_lots != 0`, or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_position(
        &mut self,
        instrument: InstrumentId,
        position_lots: i64,
    ) -> Result<(), RiskError> {
        let Some(old_line) = self.lines.get(&instrument).copied() else {
            if position_lots == 0 {
                return Ok(());
            }
            return Err(RiskError::InvalidInput(
                "unknown instrument in on_position; use on_position_entry or rebuild",
            ));
        };
        let mut line = old_line;
        line.q_lots = position_lots;
        line.reducing_buys = if position_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if position_lots > 0 {
            line.sells_lots
        } else {
            0
        };

        self.commit_line_delta(instrument, Some(&old_line), line)?;
        self.built = true;
        self.incremental_dirty = true;
        Ok(())
    }

    /// Incrementally upserts a [`PositionEntry`] into the cache, adjusting totals by delta.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_position_entry(&mut self, pos: &PositionEntry) -> Result<(), RiskError> {
        if pos.lot_size == 0
            || pos.contract_num == 0
            || pos.contract_den == 0
            || pos.tick_size == 0
            || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "on_position_entry requires positive multipliers, tick_size, and non-option mark",
            ));
        }
        let existing = self.lines.get(&pos.instrument_id).copied();
        let had_old = existing.is_some();
        let mut line = existing.unwrap_or_else(|| LineAggregate::from_position(pos));
        line.kind = pos.kind;
        line.q_lots = pos.position_lots;
        line.mark_price_ticks = pos.mark_price_ticks;
        line.index_price_ticks = pos.index_price_ticks;
        line.lot_size = pos.lot_size;
        line.contract_num = pos.contract_num;
        line.contract_den = pos.contract_den;
        line.tick_size = pos.tick_size;
        line.reducing_buys = if pos.position_lots < 0 {
            line.buys_lots
        } else {
            0
        };
        line.reducing_sells = if pos.position_lots > 0 {
            line.sells_lots
        } else {
            0
        };

        self.commit_line_delta(pos.instrument_id, existing.as_ref(), line)?;
        self.built = true;
        self.incremental_dirty = true;
        if !had_old && pos.position_lots != 0 {
            self.tracked_positions_len = self.tracked_positions_len.saturating_add(1);
        }
        Ok(())
    }

    /// Incrementally refreshes `(mark_ticks, index_ticks)` for `instrument` and adjusts totals
    /// by delta.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-option `mark_ticks == 0` or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_mark(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<(), RiskError> {
        let Some(old_line) = self.lines.get(&instrument).copied() else {
            return Ok(());
        };
        if old_line.kind != InstrumentKind::Option && mark_ticks == 0 {
            return Err(RiskError::InvalidInput(
                "mark_ticks must be positive for non-option instruments",
            ));
        }
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        self.incremental_dirty = true;
        Ok(())
    }

    #[inline]
    fn fast_eval_candidate_on_cache(
        &self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
    ) -> Option<(bool, i128, i128)> {
        if self.bad_count != 0 {
            return None;
        }
        let existing_line = self
            .lines
            .get(&cand.instrument_id)
            .copied()
            .unwrap_or_else(|| LineAggregate::from_candidate(cand));

        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };

        let (new_line_res, new_line_req, new_line_abs) =
            if cand.kind == InstrumentKind::Spot && cand.side == Side::Buy {
                let res = existing_line.res_quanta.checked_add(cand_res)?;
                (res, existing_line.req_line, existing_line.line_abs)
            } else {
                let mut proj = existing_line;
                let cq = i128::from(cand.qty_lots);
                match cand.side {
                    Side::Buy => proj.buys_lots = proj.buys_lots.checked_add(cand.qty_lots)?,
                    Side::Sell => proj.sells_lots = proj.sells_lots.checked_add(cand.qty_lots)?,
                }
                proj.frag_loss_sum = proj.frag_loss_sum.checked_add(cand_frag_loss)?;
                if cand_raw_loss > 0 {
                    proj.raw_loss_pos_sum = proj.raw_loss_pos_sum.checked_add(cand_raw_loss)?;
                }
                let cm = Self::order_cash_signed_cq(
                    self.tier_table.cash_quantum,
                    cand.side,
                    cand.qty_lots,
                    cand.limit_price_ticks,
                    cand.lot_size,
                    cand.contract_num,
                    cand.contract_den,
                )
                .ok()?;
                match cand.side {
                    Side::Buy => proj.cash_buy_net = proj.cash_buy_net.checked_add(cm)?,
                    Side::Sell => proj.cash_sell_net = proj.cash_sell_net.checked_add(cm)?,
                }

                let q = i128::from(proj.q_lots);
                let buys = i128::from(proj.buys_lots);
                let sells = i128::from(proj.sells_lots);
                let lot_budget = q
                    .unsigned_abs()
                    .checked_add(buys.unsigned_abs())?
                    .checked_add(sells.unsigned_abs())?;
                if lot_budget > (i64::MAX as u128) {
                    return None;
                }

                let new_lots = q.checked_add(buys)?.checked_sub(sells)?;
                let value_new = Self::signed_value_cq(
                    self.tier_table.cash_quantum,
                    new_lots,
                    proj.mark_price_ticks,
                    proj.lot_size,
                    proj.contract_num,
                    proj.contract_den,
                )
                .ok()?;

                let (im_req, mm_req, dv) = if proj.kind == InstrumentKind::Spot {
                    (0, 0, 0)
                } else {
                    match self.semantics {
                        FillSubsetSemantics::WorstCaseFillSubset => {
                            let (im_b, im_s) = match cand.side {
                                Side::Buy => {
                                    let q_plus_b = q.checked_add(buys)?;
                                    let im_b = self
                                        .tier_table
                                        .im_for_lots(
                                            q_plus_b,
                                            proj.mark_price_ticks,
                                            proj.lot_size,
                                            proj.contract_num,
                                            proj.contract_den,
                                        )
                                        .ok()?;
                                    (im_b, existing_line.im_s)
                                }
                                Side::Sell => {
                                    let q_minus_s = q.checked_sub(sells)?;
                                    let im_s = self
                                        .tier_table
                                        .im_for_lots(
                                            q_minus_s,
                                            proj.mark_price_ticks,
                                            proj.lot_size,
                                            proj.contract_num,
                                            proj.contract_den,
                                        )
                                        .ok()?;
                                    (existing_line.im_b, im_s)
                                }
                            };
                            let im = existing_line.im0.max(im_b).max(im_s);
                            let dv = match self.fee_treatment {
                                FeeTreatment::RestingFeesIncluded => proj.frag_loss_sum,
                                FeeTreatment::Adr0014 => proj.raw_loss_pos_sum,
                            };
                            (im, existing_line.mm0, dv)
                        }
                        FillSubsetSemantics::AllOrdersFilled => {
                            let _ = cq;
                            let (im, mm) = self
                                .tier_table
                                .margin_for_lots(
                                    new_lots,
                                    proj.mark_price_ticks,
                                    proj.lot_size,
                                    proj.contract_num,
                                    proj.contract_den,
                                )
                                .ok()?;
                            let dv = proj
                                .cash_buy_net
                                .checked_add(proj.cash_sell_net)?
                                .checked_add(value_new)?
                                .checked_sub(existing_line.value_old)?;
                            (im, mm, dv)
                        }
                    }
                };

                let req = match self.semantics {
                    FillSubsetSemantics::WorstCaseFillSubset => im_req.checked_add(dv)?,
                    FillSubsetSemantics::AllOrdersFilled => im_req.checked_sub(dv)?,
                };
                proj.value_new = value_new;
                proj.dv_quanta = dv;
                proj.im_req = im_req;
                proj.mm_req = mm_req;
                (proj.res_quanta, req, Self::line_abs_from(&proj))
            };

        let proj_res = self
            .total_res
            .checked_sub(existing_line.res_quanta)?
            .checked_add(new_line_res)?;
        let proj_req = self
            .total_req_lines
            .checked_sub(existing_line.req_line)?
            .checked_add(new_line_req)?;

        let total_abs = collateral_quanta
            .unsigned_abs()
            .saturating_add(proj_res.unsigned_abs())
            .saturating_add(extra_lhs_fee.unsigned_abs())
            .saturating_add(self.abs_sum.saturating_sub(existing_line.line_abs))
            .saturating_add(new_line_abs)
            .saturating_add(cand_frag_loss.unsigned_abs());

        if total_abs >= ABS_GUARD_LIMIT {
            return None;
        }
        let avail = collateral_quanta
            .checked_sub(proj_res)?
            .checked_sub(extra_lhs_fee)?;
        Some((avail >= proj_req, avail, proj_req))
    }

    /// Evaluates candidate admission using only the incrementally maintained cache state
    /// (without re-passing `positions`/`resting` slices).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on invalid order terms, or
    /// [`RejectReason::ArithmeticOverflow`] if `bad_count > 0` or `ABS >= 2^126`.
    pub fn evaluate_cached(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
    ) -> Result<(bool, i128, i128), RejectReason> {
        if cand.lot_size == 0
            || cand.contract_num == 0
            || cand.contract_den == 0
            || cand.tick_size == 0
            || (cand.kind != InstrumentKind::Option && cand.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_lhs, _) = compute_order_risk_terms(
            cand.instrument_id,
            cand.kind,
            cand.side,
            cand.qty_lots,
            cand.limit_price_ticks,
            cand.mark_price_ticks,
            cand.index_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
            self.tier_table.cash_quantum,
            self.fee_treatment,
            fee_model,
        )?;
        if let Some(res) = self.fast_eval_candidate_on_cache(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
        ) {
            self.stats.answered = self.stats.answered.saturating_add(1);
            Ok(res)
        } else {
            self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
            Err(RejectReason::ArithmeticOverflow)
        }
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, falling back to `oracle` otherwise (**I5**, ADR 0003 §4.A).
    ///
    /// Automatically detects stale cache snapshots against `(positions, resting)` or candidate
    /// line terms and performs a deferred rebuild before answering.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_candidate(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        if cand.lot_size == 0
            || cand.contract_num == 0
            || cand.contract_den == 0
            || cand.tick_size == 0
            || (cand.kind != InstrumentKind::Option && cand.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }

        // O(1) staleness check against passed (positions, resting) and candidate line terms.
        let mut stale = !self.built
            || positions.len() != self.tracked_positions_len
            || resting.len() != self.tracked_resting_len;
        if !stale && !self.incremental_dirty {
            let p_ptr = positions.as_ptr() as usize;
            let r_ptr = resting.as_ptr() as usize;
            if p_ptr != self.tracked_positions_ptr || r_ptr != self.tracked_resting_ptr {
                let p_dig = Self::positions_digest(positions);
                let r_dig = Self::resting_digest(resting);
                if p_dig != self.tracked_positions_digest || r_dig != self.tracked_resting_digest {
                    stale = true;
                } else {
                    self.tracked_positions_ptr = p_ptr;
                    self.tracked_resting_ptr = r_ptr;
                }
            }
        }
        if !stale {
            if let Some(existing) = self.lines.get(&cand.instrument_id) {
                if existing.kind != cand.kind
                    || existing.mark_price_ticks != cand.mark_price_ticks
                    || existing.index_price_ticks != cand.index_price_ticks
                    || existing.lot_size != cand.lot_size
                    || existing.contract_num != cand.contract_num
                    || existing.contract_den != cand.contract_den
                    || existing.tick_size != cand.tick_size
                {
                    stale = true;
                }
            }
        }
        if stale {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            self.rebuild(positions, resting, self.marks_epoch.wrapping_add(1));
        }

        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_lhs, _) = compute_order_risk_terms(
            cand.instrument_id,
            cand.kind,
            cand.side,
            cand.qty_lots,
            cand.limit_price_ticks,
            cand.mark_price_ticks,
            cand.index_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
            self.tier_table.cash_quantum,
            self.fee_treatment,
            fee_model,
        )?;

        if let Some(res) = self.fast_eval_candidate_on_cache(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
        ) {
            self.stats.answered = self.stats.answered.saturating_add(1);
            return Ok(res);
        }

        // Transparent fallback to full-precision oracle when ABS >= 2^126 or out-of-domain.
        // Zero-alloc: pass `resting` and `candidate` directly on `MarginQuery` without copying.
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        let Some(oracle_impl) = oracle else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };
        let query = MarginQuery {
            account: self.account,
            collateral_quanta,
            fee_treatment: self.fee_treatment,
            positions,
            resting_orders: resting,
            candidate: Some(cand),
        };
        let res = oracle_impl
            .evaluate_margin(&query)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let base_res = if self.bad_count == 0 {
            self.total_res
        } else {
            let mut sum_res = 0_i128;
            for ord in resting {
                if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                    sum_res = sum_res
                        .checked_add(ord.res_quanta)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
            }
            sum_res
        };
        let avail = collateral_quanta
            .checked_sub(base_res)
            .and_then(|v| v.checked_sub(cand_res))
            .and_then(|v| v.checked_sub(extra_lhs_fee))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok((
            avail >= res.required_with_orders,
            avail,
            res.required_with_orders,
        ))
    }
}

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
    d_adm: i128,
    short_option_floor: i128,
    linear_floor: i128,
}

impl DenseScenarioCache {
    /// Pre-allocates the flat stride-`S` scenario slab.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when domain validation fails.
    pub fn new(config: DenseScenarioConfig) -> Result<Self, RiskError> {
        config.validate()?;
        let s = config.num_scenarios;
        Ok(Self {
            config,
            portfolio_r_s: vec![0; s],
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
        if let Some(old) = old_leg {
            if old.len() != s {
                return Err(RiskError::InvalidInput(
                    "leg scenario slice length must equal num_scenarios S",
                ));
            }
        }
        if let Some(new) = new_leg {
            if new.len() != s {
                return Err(RiskError::InvalidInput(
                    "leg scenario slice length must equal num_scenarios S",
                ));
            }
        }
        match (old_leg, new_leg) {
            (Some(old), Some(new)) => {
                for (dst, (&o, &n)) in self
                    .portfolio_r_s
                    .iter_mut()
                    .zip(old.iter().zip(new.iter()))
                {
                    if o.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT
                        || n.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT
                    {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = dst
                        .checked_sub(o)
                        .and_then(|v| v.checked_add(n))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    *dst = next;
                }
            }
            (Some(old), None) => {
                for (dst, &o) in self.portfolio_r_s.iter_mut().zip(old.iter()) {
                    if o.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = dst.checked_sub(o).ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    *dst = next;
                }
            }
            (None, Some(new)) => {
                for (dst, &n) in self.portfolio_r_s.iter_mut().zip(new.iter()) {
                    if n.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    let next = dst.checked_add(n).ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    *dst = next;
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
        if let Some(old) = old_order_losses {
            if old.len() != s {
                return Err(RiskError::InvalidInput(
                    "order scenario slice length must equal num_scenarios S",
                ));
            }
        }
        if let Some(new) = new_order_losses {
            if new.len() != s {
                return Err(RiskError::InvalidInput(
                    "order scenario slice length must equal num_scenarios S",
                ));
            }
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
                for (dst, (&o, &n)) in self
                    .portfolio_r_s
                    .iter_mut()
                    .zip(old.iter().zip(new.iter()))
                {
                    let o_pos = if o > 0 { o } else { 0 };
                    let n_pos = if n > 0 { n } else { 0 };
                    let next = dst
                        .checked_sub(o_pos)
                        .and_then(|v| v.checked_add(n_pos))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    *dst = next;
                }
            }
            (Some(old), None) => {
                for (dst, &o) in self.portfolio_r_s.iter_mut().zip(old.iter()) {
                    if o > 0 {
                        let next = dst.checked_sub(o).ok_or(RiskError::ArithmeticOverflow)?;
                        if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                            return Err(RiskError::ArithmeticOverflow);
                        }
                        *dst = next;
                    }
                }
            }
            (None, Some(new)) => {
                for (dst, &n) in self.portfolio_r_s.iter_mut().zip(new.iter()) {
                    if n > 0 {
                        let next = dst.checked_add(n).ok_or(RiskError::ArithmeticOverflow)?;
                        if next.unsigned_abs() >= DENSE_SCENARIO_SUM_LIMIT {
                            return Err(RiskError::ArithmeticOverflow);
                        }
                        *dst = next;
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
    /// Each slice in `leg_losses_by_scenario` and `order_losses_by_scenario` has stride `S`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on stride mismatch or [`RiskError::ArithmeticOverflow`]
    /// if scenario values violate `< 2^96` bound.
    pub fn evaluate_portfolio_b(
        &mut self,
        leg_losses_by_scenario: &[i128],
        order_losses_by_scenario: &[i128],
        order_d_adm_terms: &[i128],
        short_option_floor: i128,
        linear_floor: i128,
    ) -> Result<i128, RiskError> {
        let s = self.config.num_scenarios;
        if leg_losses_by_scenario.len() % s != 0 || order_losses_by_scenario.len() % s != 0 {
            return Err(RiskError::InvalidInput(
                "scenario vector length must be a multiple of num_scenarios stride S",
            ));
        }
        self.portfolio_r_s.fill(0);

        for leg_chunk in leg_losses_by_scenario.chunks_exact(s) {
            for (dst, &val) in self.portfolio_r_s.iter_mut().zip(leg_chunk.iter()) {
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
            for (dst, &val) in self.portfolio_r_s.iter_mut().zip(ord_chunk.iter()) {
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

        self.d_adm = d_adm;
        self.short_option_floor = short_option_floor;
        self.linear_floor = linear_floor;
        self.current_b()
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
