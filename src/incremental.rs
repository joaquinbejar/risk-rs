//! Exact $O(1)$ / $O(S)$ incremental admission aggregates ("Fast Exact Path",
//! ADR 0002 §2 & ADR 0003 §4) with `2^126` overflow immunity and transparent
//! fallback to [`MarginOracle`].

use crate::traits::{
    FeeModel, FeeScheduleIdentity, MarginOracle, MarginQuery, RestingOrderExposure,
    quantize_fee_quanta,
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

    fn div_ceil_to_u128(self, den: Self) -> Result<u128, RiskError> {
        if den.is_zero() {
            return Err(RiskError::InvalidInput("denominator must be positive"));
        }
        if self.is_zero() {
            return Ok(0);
        }
        let mut n = 4_usize;
        while n > 0 && den.0[n - 1] == 0 {
            n -= 1;
        }
        let mut m = 4_usize;
        while m > 0 && self.0[m - 1] == 0 {
            m -= 1;
        }
        if m < n {
            return Ok(1);
        }
        if n == 1 {
            let d = u128::from(den.0[0]);
            let mut rem = 0_u128;
            let mut q = [0_u64; 4];
            for i in (0..m).rev() {
                let cur = (rem << 64) | u128::from(self.0[i]);
                q[i] = (cur / d) as u64;
                rem = cur % d;
            }
            if rem != 0 {
                let mut c = 1_u64;
                for limb in &mut q {
                    let (next, ov) = limb.overflowing_add(c);
                    *limb = next;
                    c = u64::from(ov);
                    if c == 0 {
                        break;
                    }
                }
                if c != 0 {
                    return Err(RiskError::ArithmeticOverflow);
                }
            }
            if q[2] != 0 || q[3] != 0 {
                return Err(RiskError::ArithmeticOverflow);
            }
            return Ok(u128::from(q[0]) | (u128::from(q[1]) << 64));
        }

        // Normalized 64-bit limb Knuth Algorithm D (n >= 2, m >= n).
        let shift = den.0[n - 1].leading_zeros();
        let mut v_norm = [0_u64; 4];
        let mut u_norm = [0_u64; 5];
        if shift == 0 {
            v_norm[..n].copy_from_slice(&den.0[..n]);
            u_norm[..m].copy_from_slice(&self.0[..m]);
        } else {
            let rshift = 64 - shift;
            for i in (1..n).rev() {
                v_norm[i] = (den.0[i] << shift) | (den.0[i - 1] >> rshift);
            }
            v_norm[0] = den.0[0] << shift;

            u_norm[m] = self.0[m - 1] >> rshift;
            for i in (1..m).rev() {
                u_norm[i] = (self.0[i] << shift) | (self.0[i - 1] >> rshift);
            }
            u_norm[0] = self.0[0] << shift;
        }

        let vn1 = u128::from(v_norm[n - 1]);
        let vn2 = u128::from(v_norm[n - 2]);
        let mut q = [0_u64; 4];

        for j in (0..=(m - n)).rev() {
            let u2 = u128::from(u_norm[j + n]);
            let u1 = u128::from(u_norm[j + n - 1]);
            let u0 = u128::from(u_norm[j + n - 2]);
            let top2 = (u2 << 64) | u1;

            let (mut q_hat, mut r_hat) = if u2 >= vn1 {
                (u128::from(u64::MAX), top2 - u128::from(u64::MAX) * vn1)
            } else {
                (top2 / vn1, top2 % vn1)
            };

            while r_hat < (1_u128 << 64) && q_hat * vn2 > ((r_hat << 64) | u0) {
                q_hat -= 1;
                r_hat += vn1;
            }

            let mut borrow = 0_u128;
            for i in 0..n {
                let prod = q_hat * u128::from(v_norm[i]) + borrow;
                let sub_lo = prod as u64;
                borrow = prod >> 64;
                let cur = u_norm[j + i];
                if cur >= sub_lo {
                    u_norm[j + i] = cur - sub_lo;
                } else {
                    u_norm[j + i] = cur.wrapping_sub(sub_lo);
                    borrow += 1;
                }
            }
            let cur_top = u_norm[j + n];
            let neg = u128::from(cur_top) < borrow;
            u_norm[j + n] = cur_top.wrapping_sub(borrow as u64);

            if neg {
                q_hat -= 1;
                let mut carry = 0_u128;
                for i in 0..n {
                    let sum = u128::from(u_norm[j + i]) + u128::from(v_norm[i]) + carry;
                    u_norm[j + i] = sum as u64;
                    carry = sum >> 64;
                }
                u_norm[j + n] = u_norm[j + n].wrapping_add(carry as u64);
            }
            q[j] = q_hat as u64;
        }

        if u_norm[..n].iter().any(|&x| x != 0) {
            let mut c = 1_u64;
            for limb in &mut q {
                let (next, ov) = limb.overflowing_add(c);
                *limb = next;
                c = u64::from(ov);
                if c == 0 {
                    break;
                }
            }
            if c != 0 {
                return Err(RiskError::ArithmeticOverflow);
            }
        }
        if q[2] != 0 || q[3] != 0 {
            return Err(RiskError::ArithmeticOverflow);
        }
        Ok(u128::from(q[0]) | (u128::from(q[1]) << 64))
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
    #[inline(never)]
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

    /// Returns the validated tier slice configured for this table.
    #[must_use]
    pub fn tiers(&self) -> &[LinearMarginTier] {
        &self.tiers
    }

    #[inline]
    fn quantize_split_quanta(
        a_sum: u128,
        b_rem: u128,
        contract_den: u128,
        d_scale: u128,
        cash_quantum: u128,
    ) -> Result<i128, RiskError> {
        let q_a = a_sum / d_scale;
        let r_a = a_sum % d_scale;
        let extra = if r_a == 0 && b_rem == 0 {
            0_u128
        } else if contract_den == 1 {
            1_u128
        } else if let (Some(d_den), Some(rem_num)) = (
            d_scale.checked_mul(contract_den),
            r_a.checked_mul(contract_den)
                .and_then(|v| v.checked_add(b_rem)),
        ) {
            if rem_num > d_den { 2 } else { 1 }
        } else {
            let d_den = U256::mul_u128(d_scale, contract_den);
            let rem_num = U256::mul_u128(r_a, contract_den)
                .checked_add(U256::from_u128(b_rem))
                .ok_or(RiskError::ArithmeticOverflow)?;
            let mut rem_gt_den = false;
            for i in (0..4).rev() {
                if rem_num.0[i] != d_den.0[i] {
                    rem_gt_den = rem_num.0[i] > d_den.0[i];
                    break;
                }
            }
            if rem_gt_den { 2 } else { 1 }
        };
        let units = q_a
            .checked_add(extra)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let quanta = units
            .checked_mul(cash_quantum)
            .ok_or(RiskError::ArithmeticOverflow)?;
        i128::try_from(quanta).map_err(|_| RiskError::ArithmeticOverflow)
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
    fn compute_margins_fast_u128(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Option<(u128, u128, u128)> {
        let den = contract_den.checked_mul(BPS_SCALE)?;
        den.checked_mul(self.cash_quantum)?;

        let mut im_num = 0_u128;
        let mut mm_num = 0_u128;
        if contract_den == 1 {
            for (idx, tier) in self.tiers.iter().enumerate() {
                if raw_num <= tier.floor_notional {
                    break;
                }
                let slice = match self.tiers.get(idx + 1) {
                    Some(next) if raw_num >= next.floor_notional => {
                        next.floor_notional - tier.floor_notional
                    }
                    _ => raw_num - tier.floor_notional,
                };
                im_num = im_num.checked_add(slice.checked_mul(u128::from(tier.im_bps))?)?;
                if compute_mm {
                    mm_num = mm_num.checked_add(slice.checked_mul(u128::from(tier.mm_bps))?)?;
                }
            }
        } else if self.tiers.len() == 1 {
            im_num = raw_num.checked_mul(u128::from(self.tiers[0].im_bps))?;
            if compute_mm {
                mm_num = raw_num.checked_mul(u128::from(self.tiers[0].mm_bps))?;
            }
        } else {
            let mut floor_num = 0_u128;
            for (idx, tier) in self.tiers.iter().enumerate() {
                if raw_num <= floor_num {
                    break;
                }
                let slice_num = if let Some(next) = self.tiers.get(idx + 1) {
                    let upper_num = next.floor_notional.checked_mul(contract_den)?;
                    let slice = if raw_num >= upper_num {
                        upper_num - floor_num
                    } else {
                        raw_num - floor_num
                    };
                    floor_num = upper_num;
                    slice
                } else {
                    raw_num - floor_num
                };
                im_num = im_num.checked_add(slice_num.checked_mul(u128::from(tier.im_bps))?)?;
                if compute_mm {
                    mm_num = mm_num.checked_add(slice_num.checked_mul(u128::from(tier.mm_bps))?)?;
                }
            }
        }
        Some((im_num, mm_num, den))
    }

    fn compute_margins_split(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        let q_n = raw_num / contract_den;
        let r_n = raw_num % contract_den;

        let Some(d_scale) = BPS_SCALE.checked_mul(self.cash_quantum) else {
            return self.compute_margins_u256(raw_num, contract_den, compute_mm);
        };

        let mut a_im = 0_u128;
        let mut b_im = 0_u128;
        let mut a_mm = 0_u128;
        let mut b_mm = 0_u128;
        for (idx, tier) in self.tiers.iter().enumerate() {
            if q_n < tier.floor_notional || (q_n == tier.floor_notional && r_n == 0) {
                break;
            }
            let upper = self
                .tiers
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let (slice_q, slice_r) = if q_n >= upper {
                (upper - tier.floor_notional, 0)
            } else {
                (q_n - tier.floor_notional, r_n)
            };
            let Some(im_q_term) = slice_q.checked_mul(u128::from(tier.im_bps)) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            let Some(next_a_im) = a_im.checked_add(im_q_term) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            a_im = next_a_im;
            if slice_r > 0 {
                let Some(im_r_term) = slice_r.checked_mul(u128::from(tier.im_bps)) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                b_im = im_r_term;
            }
            if compute_mm {
                let Some(mm_q_term) = slice_q.checked_mul(u128::from(tier.mm_bps)) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                let Some(next_a_mm) = a_mm.checked_add(mm_q_term) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                a_mm = next_a_mm;
                if slice_r > 0 {
                    let Some(mm_r_term) = slice_r.checked_mul(u128::from(tier.mm_bps)) else {
                        return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                    };
                    b_mm = mm_r_term;
                }
            }
        }

        if contract_den == 1 && self.cash_quantum == 1 {
            let im = quantize_fee_quanta(a_im, BPS_SCALE, 1, true)?;
            let mm = if compute_mm {
                quantize_fee_quanta(a_mm, BPS_SCALE, 1, true)?
            } else {
                0
            };
            return Ok((im, mm));
        }

        let im = Self::quantize_split_quanta(a_im, b_im, contract_den, d_scale, self.cash_quantum)?;
        let mm = if compute_mm {
            Self::quantize_split_quanta(a_mm, b_mm, contract_den, d_scale, self.cash_quantum)?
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

        if let Some((im_num, mm_num, den)) =
            self.compute_margins_fast_u128(raw_num, contract_den, compute_mm)
        {
            let im = quantize_fee_quanta(im_num, den, self.cash_quantum, true)?;
            let mm = if compute_mm {
                quantize_fee_quanta(mm_num, den, self.cash_quantum, true)?
            } else {
                0
            };
            return Ok((im, mm));
        }

        self.compute_margins_split(raw_num, contract_den, compute_mm)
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

impl AsRef<[LinearMarginTier]> for LinearTierTable {
    #[inline]
    fn as_ref(&self) -> &[LinearMarginTier] {
        &self.tiers
    }
}

/// Telemetry counters matching Xynthex `M2Stats` (`answered`, `fallbacks`, `builds`, `deferred`,
/// plus `overlay_unmemoizable_misses`).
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
    /// Number of differing-mark overlay evaluations that required fee-model repricing under
    /// [`FeeTreatment::RestingFeesIncluded`] with a [`FeeModel`] whose
    /// [`FeeModel::schedule_identity`] returned `None`, preventing cross-call memoization.
    pub overlay_unmemoizable_misses: u64,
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
    basis_quanta: i128,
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
    pos_entry_hash: u64,
    rest_entry_hash: u64,
    rev: u64,
    pos_count: u32,
    orders_stale: bool,
    pos_mark_unknown: bool,
    accum_bad: bool,
    bad_line: bool,
}

impl LineAggregate {
    #[inline]
    fn from_position(pos: &PositionEntry, pos_hash: u64) -> Self {
        Self {
            instrument_id: pos.instrument_id,
            kind: pos.kind,
            q_lots: pos.position_lots,
            basis_quanta: pos.basis_quanta,
            mark_price_ticks: pos.mark_price_ticks,
            index_price_ticks: pos.index_price_ticks,
            lot_size: pos.lot_size,
            contract_num: pos.contract_num,
            contract_den: pos.contract_den,
            tick_size: pos.tick_size,
            pos_entry_hash: pos_hash,
            pos_count: 1,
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
        self.pos_count == 0
            && self.q_lots == 0
            && self.buys_lots == 0
            && self.sells_lots == 0
            && self.res_quanta == 0
            && self.frag_loss_sum == 0
            && self.raw_loss_pos_sum == 0
    }

    #[inline]
    const fn is_positionless(&self) -> bool {
        self.pos_count == 0 && self.q_lots == 0
    }

    #[inline]
    const fn is_stale(&self) -> bool {
        self.orders_stale || self.pos_mark_unknown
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
        if self.buys_lots == 0 && self.sells_lots == 0 {
            if self.frag_loss_sum != 0 || self.raw_loss_pos_sum != 0 {
                return Err(RiskError::InvalidInput(
                    "remaining non-zero resting loss sums on empty line",
                ));
            }
            self.orders_stale = false;
        }
        Ok(())
    }
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[derive(Debug, Clone)]
struct InstSlotMap {
    entries: Vec<Option<(u64, usize)>>,
    len: usize,
}

impl InstSlotMap {
    fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    fn get(&self, key: u64) -> Option<usize> {
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, val)) if k == key => return Some(val),
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
    }

    #[cold]
    fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut new_entries = vec![None; new_cap];
        for item in self.entries.iter().flatten() {
            let (k, v) = *item;
            let mut idx = (splitmix64(k) as usize) & mask;
            while new_entries[idx].is_some() {
                idx = (idx + 1) & mask;
            }
            new_entries[idx] = Some((k, v));
        }
        self.entries = new_entries;
    }

    #[inline]
    fn insert(&mut self, key: u64, slot: usize) -> Option<usize> {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match &mut self.entries[idx] {
                Some((k, val)) if *k == key => {
                    let prev = *val;
                    *val = slot;
                    return Some(prev);
                }
                Some(_) => idx = (idx + 1) & mask,
                slot_ref @ None => {
                    *slot_ref = Some((key, slot));
                    self.len += 1;
                    return None;
                }
            }
        }
    }

    #[inline]
    fn remove(&mut self, key: u64) -> Option<usize> {
        let cap = self.entries.len();
        let mask = cap - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, _)) if k == key => break,
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
        let removed = self.entries[idx].take().map(|(_, v)| v);
        self.len -= 1;

        let mut hole = idx;
        let mut cur = (hole + 1) & mask;
        while let Some((k, v)) = self.entries[cur] {
            let natural = (splitmix64(k) as usize) & mask;
            let dist_hole = hole.wrapping_sub(natural) & mask;
            let dist_cur = cur.wrapping_sub(natural) & mask;
            if dist_hole < dist_cur {
                self.entries[hole] = Some((k, v));
                self.entries[cur] = None;
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }
        removed
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.entries.fill(None);
            self.len = 0;
        }
    }
}

const EMPTY_NODE: u32 = u32::MAX;
const BUCKET_HEAD_TAG: u32 = 1_u32 << 31;
const INITIAL_RESTING_BUCKETS: usize = 128;
const MAX_RESERVABLE_NODES: usize = 1_usize << 29;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReserveStep {
    RestingArena,
    ShapeArena,
    MarkPairArena,
    MarkPairMaterializeBuf,
    MarkPairMaterializeScratch,
    RestingBucketsReserve,
    ShapeBucketsReserve,
    MarkPairBucketsReserve,
    BucketsFillAndRehash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineSyncedMark {
    Clean,
    Known { mark: u128, index: u128 },
}

#[derive(Debug, Clone, Copy)]
struct RestingNode {
    ord: RestingOrderExposure,
    entry_hash: u64,
    sync_epoch: u32,
    cur_mult: u32,
    stale_mult: u32,
    shape_node: u32,
    line_prev: u32,
    line_next: u32,
    bucket_prev: u32,
    bucket_next: u32,
    shape_member_prev: u32,
    shape_member_next: u32,
}

impl RestingNode {
    #[inline]
    const fn total_mult(&self) -> u32 {
        self.cur_mult.saturating_add(self.stale_mult)
    }

    #[inline]
    fn normalize(&mut self, line_epoch: u32) {
        if self.sync_epoch != line_epoch {
            self.stale_mult = self.stale_mult.saturating_add(self.cur_mult);
            self.cur_mult = 0;
            self.sync_epoch = line_epoch;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ShapeNode {
    shape_hash: u64,
    total_mult: u32,
    tail_exact: u32,
    line_idx: u32,
    head_exact: u32,
    bucket_prev: u32,
    bucket_next: u32,
}

const LINE_IDX_MASK: u32 = 0x3FFF_FFFF;
const AVL_BF_SHIFT: u32 = 30;
const AVL_BF_BALANCED: u32 = 0;
const AVL_BF_LEFT_HEAVY: u32 = 1;
const AVL_BF_RIGHT_HEAVY: u32 = 2;

const SAMPLE_SORT_SAMPLES: usize = 2_048;
const SAMPLE_SORT_BUCKETS: usize = 256;
const SAMPLE_SORT_LANES: usize = 16;
const SAMPLE_SORT_HEADS_LEN: usize = SAMPLE_SORT_BUCKETS * SAMPLE_SORT_LANES;
const SAMPLE_SORT_LEAF_U64_CAP: usize = 8_192;
const SAMPLE_SORT_RADIX_HIST_LEN: usize = 8 * 256;
const SAMPLE_SORT_PENDING_CAP: usize = 64;
const SAMPLE_SORT_KWAY_HEAP_CAP: usize = 65;

static CACHE_SALT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone)]
struct MaterializeSortScratch {
    samples: Vec<(u128, u128)>,
    sorted_splitters: Vec<(u128, u128)>,
    eytzinger_u64: Vec<u64>,
    eytzinger_u128: Vec<u128>,
    eytzinger_pair: Vec<(u128, u128)>,
    heads_16: Vec<u32>,
    counts: Vec<u32>,
    leaf_u64: Vec<(u64, u32)>,
    leaf_u64_tmp: Vec<(u64, u32)>,
    radix_hist: Vec<u16>,
    pending: Vec<SampleSortPendingRange>,
    kway_heap: Vec<KWayHeapEntry>,
    kway_avl: StreamAvlBuilder,
    descent_pos: [u32; 64],
    ascent_pos: [u32; 64],
    seed_counter: u64,
    seed_salt: u64,
    #[cfg(test)]
    rotate_fast_path_hits: u64,
    #[cfg(test)]
    disjoint_runs_fast_path_hits: u64,
    #[cfg(test)]
    kway_merge_hits: u64,
    #[cfg(test)]
    kway_merge_aborts: u64,
}

impl Default for MaterializeSortScratch {
    fn default() -> Self {
        use std::hash::{BuildHasher, RandomState};
        let seq = CACHE_SALT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let raw_salt = RandomState::new().hash_one(seq);
        let seed_salt = if raw_salt == 0 { 1 } else { raw_salt };
        Self {
            samples: Vec::new(),
            sorted_splitters: Vec::new(),
            eytzinger_u64: Vec::new(),
            eytzinger_u128: Vec::new(),
            eytzinger_pair: Vec::new(),
            heads_16: Vec::new(),
            counts: Vec::new(),
            leaf_u64: Vec::new(),
            leaf_u64_tmp: Vec::new(),
            radix_hist: Vec::new(),
            pending: Vec::new(),
            kway_heap: Vec::new(),
            kway_avl: StreamAvlBuilder::empty(),
            descent_pos: [0_u32; 64],
            ascent_pos: [0_u32; 64],
            seed_counter: 0,
            seed_salt,
            #[cfg(test)]
            rotate_fast_path_hits: 0,
            #[cfg(test)]
            disjoint_runs_fast_path_hits: 0,
            #[cfg(test)]
            kway_merge_hits: 0,
            #[cfg(test)]
            kway_merge_aborts: 0,
        }
    }
}

impl MaterializeSortScratch {
    #[inline(never)]
    fn new_boxed() -> Box<Self> {
        Box::new(Self::default())
    }

    fn is_reserved(&self) -> bool {
        self.samples.capacity() >= SAMPLE_SORT_SAMPLES
            && self.sorted_splitters.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_u64.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_u128.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_pair.capacity() >= SAMPLE_SORT_BUCKETS
            && self.heads_16.capacity() >= SAMPLE_SORT_HEADS_LEN
            && self.counts.capacity() >= SAMPLE_SORT_BUCKETS
            && self.leaf_u64.capacity() >= SAMPLE_SORT_LEAF_U64_CAP
            && self.leaf_u64_tmp.capacity() >= SAMPLE_SORT_LEAF_U64_CAP
            && self.radix_hist.capacity() >= SAMPLE_SORT_RADIX_HIST_LEN
            && self.pending.capacity() >= SAMPLE_SORT_PENDING_CAP
            && self.kway_heap.capacity() >= SAMPLE_SORT_KWAY_HEAP_CAP
    }

    fn is_reserved_for(&self, target_mp_arena: usize) -> bool {
        if target_mp_arena <= 64 {
            true
        } else if target_mp_arena <= SAMPLE_SORT_LEAF_U64_CAP {
            self.leaf_u64.capacity() >= target_mp_arena
                && self.kway_heap.capacity() >= SAMPLE_SORT_KWAY_HEAP_CAP
        } else {
            self.is_reserved()
        }
    }

    fn try_reserve_exact_vec<T>(v: &mut Vec<T>, target: usize) -> Result<(), RiskError> {
        if v.capacity() < target {
            v.try_reserve_exact(target.saturating_sub(v.len()))
                .map_err(|_| {
                    RiskError::InvalidInput("materialize sort scratch reservation failed")
                })?;
        }
        Ok(())
    }

    fn try_reserve_for_mark_pairs(&mut self, target_mp_arena: usize) -> Result<(), RiskError> {
        if target_mp_arena <= 64 {
            Ok(())
        } else if target_mp_arena <= SAMPLE_SORT_LEAF_U64_CAP {
            Self::try_reserve_exact_vec(&mut self.leaf_u64, target_mp_arena)?;
            Self::try_reserve_exact_vec(&mut self.kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP)?;
            Ok(())
        } else {
            self.try_reserve_all()
        }
    }

    fn try_reserve_all(&mut self) -> Result<(), RiskError> {
        Self::try_reserve_exact_vec(&mut self.samples, SAMPLE_SORT_SAMPLES)?;
        Self::try_reserve_exact_vec(&mut self.sorted_splitters, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_u64, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_u128, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_pair, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.heads_16, SAMPLE_SORT_HEADS_LEN)?;
        Self::try_reserve_exact_vec(&mut self.counts, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.leaf_u64, SAMPLE_SORT_LEAF_U64_CAP)?;
        Self::try_reserve_exact_vec(&mut self.leaf_u64_tmp, SAMPLE_SORT_LEAF_U64_CAP)?;
        Self::try_reserve_exact_vec(&mut self.radix_hist, SAMPLE_SORT_RADIX_HIST_LEN)?;
        Self::try_reserve_exact_vec(&mut self.pending, SAMPLE_SORT_PENDING_CAP)?;
        Self::try_reserve_exact_vec(&mut self.kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP)?;
        Ok(())
    }

    #[inline]
    fn ensure_leaf_u64(&mut self, len: usize) {
        let target = len.min(SAMPLE_SORT_LEAF_U64_CAP);
        if self.leaf_u64.capacity() < target {
            let cap = target.next_power_of_two().min(SAMPLE_SORT_LEAF_U64_CAP);
            let _ = Self::try_reserve_exact_vec(&mut self.leaf_u64, cap);
        }
    }

    #[inline]
    fn ensure_full_reserved(&mut self) {
        if !self.is_reserved() {
            let _ = self.try_reserve_all();
        }
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> usize {
        self.samples.capacity() * core::mem::size_of::<(u128, u128)>()
            + self.sorted_splitters.capacity() * core::mem::size_of::<(u128, u128)>()
            + self.eytzinger_u64.capacity() * core::mem::size_of::<u64>()
            + self.eytzinger_u128.capacity() * core::mem::size_of::<u128>()
            + self.eytzinger_pair.capacity() * core::mem::size_of::<(u128, u128)>()
            + (self.heads_16.capacity() + self.counts.capacity()) * core::mem::size_of::<u32>()
            + (self.leaf_u64.capacity() + self.leaf_u64_tmp.capacity())
                * core::mem::size_of::<(u64, u32)>()
            + self.radix_hist.capacity() * core::mem::size_of::<u16>()
            + self.pending.capacity() * core::mem::size_of::<SampleSortPendingRange>()
            + self.kway_heap.capacity() * core::mem::size_of::<KWayHeapEntry>()
    }
}

struct MaterializeOrderState {
    prev_pair: Option<(u128, u128)>,
    min_mark: u128,
    max_mark: u128,
    min_index: u128,
    max_index: u128,
    descents: usize,
    ascents: usize,
    all_index_eq_mark: bool,
}

#[derive(Debug, Clone, Copy)]
struct SampleSortPendingRange {
    lo: usize,
    hi: usize,
    min_mark: u128,
    max_mark: u128,
    min_idx: u128,
    max_idx: u128,
    depth: u8,
    retried: bool,
    force_msd: bool,
}

#[derive(Debug, Clone, Copy)]
struct StreamAvlFrame {
    node_idx: u32,
    right_n: u32,
    bf: i8,
}

#[derive(Debug, Clone)]
struct StreamAvlBuilder {
    stack: [StreamAvlFrame; 36],
    sp: usize,
    cur_child: u32,
    last_idx: u32,
}

impl StreamAvlBuilder {
    #[inline]
    const fn empty() -> Self {
        Self {
            stack: [StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: 0,
                bf: 0,
            }; 36],
            sp: 0,
            cur_child: EMPTY_NODE,
            last_idx: EMPTY_NODE,
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn init_raw(total: usize, stack: &mut [StreamAvlFrame; 36]) -> (usize, u32, u32) {
        let mut sp = 0_usize;
        let mut cur_n = total as u32;
        while cur_n > 0 {
            let nl = cur_n >> 1;
            let nr = cur_n - 1 - nl;
            let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                - IncrementalAccountCache::complete_avl_height(nl as usize);
            debug_assert!(sp < stack.len());
            stack[sp] = StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: nr,
                bf,
            };
            sp += 1;
            cur_n = nl;
        }
        (sp, EMPTY_NODE, EMPTY_NODE)
    }

    #[inline(always)]
    fn reset(&mut self, total: usize) {
        self.sp = 0;
        self.cur_child = EMPTY_NODE;
        self.last_idx = EMPTY_NODE;
        self.descend_left(total as u32);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn push_raw(
        stack: &mut [StreamAvlFrame; 36],
        sp: &mut usize,
        cur_child: &mut u32,
        last_idx: &mut u32,
        arena: &mut [MarkPairNode],
        node_idx: u32,
    ) {
        *last_idx = node_idx;
        let top = &mut stack[*sp - 1];
        debug_assert_eq!(top.node_idx, EMPTY_NODE);
        top.node_idx = node_idx;
        let left = *cur_child;
        {
            let slot = &mut arena[node_idx as usize];
            slot.avl_left = left;
            slot.set_bf(top.bf);
        }
        if left != EMPTY_NODE {
            arena[left as usize].avl_parent = node_idx;
        }
        let right_n = top.right_n;
        if right_n > 0 {
            *cur_child = EMPTY_NODE;
            let mut cur_n = right_n;
            while cur_n > 0 {
                let nl = cur_n >> 1;
                let nr = cur_n - 1 - nl;
                let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                    - IncrementalAccountCache::complete_avl_height(nl as usize);
                debug_assert!(*sp < stack.len());
                stack[*sp] = StreamAvlFrame {
                    node_idx: EMPTY_NODE,
                    right_n: nr,
                    bf,
                };
                *sp += 1;
                cur_n = nl;
            }
        } else {
            arena[node_idx as usize].avl_right = EMPTY_NODE;
            *sp -= 1;
            let mut child_cur = node_idx;
            while *sp > 0 && stack[*sp - 1].node_idx != EMPTY_NODE {
                *sp -= 1;
                let parent = stack[*sp].node_idx;
                arena[parent as usize].avl_right = child_cur;
                if child_cur != EMPTY_NODE {
                    arena[child_cur as usize].avl_parent = parent;
                }
                child_cur = parent;
            }
            *cur_child = child_cur;
        }
    }

    #[inline(always)]
    fn descend_left(&mut self, mut cur_n: u32) {
        while cur_n > 0 {
            let nl = cur_n >> 1;
            let nr = cur_n - 1 - nl;
            let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                - IncrementalAccountCache::complete_avl_height(nl as usize);
            debug_assert!(self.sp < self.stack.len());
            self.stack[self.sp] = StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: nr,
                bf,
            };
            self.sp += 1;
            cur_n = nl;
        }
    }

    #[inline]
    fn finish(&mut self, arena: &mut [MarkPairNode]) -> (u32, u32) {
        debug_assert_eq!(self.sp, 0);
        let root = self.cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, self.last_idx)
    }

    #[inline(never)]
    fn finish_slice_raw(&mut self, arena: &mut [MarkPairNode], slice: &[u32]) -> (u32, u32) {
        let mut local_stack = self.stack;
        let mut sp = self.sp;
        let mut cur_child = self.cur_child;
        let mut last_idx = self.last_idx;
        for &idx in slice {
            Self::push_raw(
                &mut local_stack,
                &mut sp,
                &mut cur_child,
                &mut last_idx,
                arena,
                idx,
            );
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, last_idx)
    }
}

enum KWayMergeOutcome {
    Completed { root: u32, top: u32 },
    EarlyAbort,
    SuffixAbort { rem: usize, sub_min_mark: u128 },
}

#[derive(Clone, Copy)]
struct DisjointRunDesc {
    start: u32,
    end: u32,
}

#[derive(Debug, Clone, Copy)]
struct KWayHeapEntry {
    mark: u128,
    index: u128,
    node_idx: u32,
    run_pos: u32,
    run_end: u32,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SampleSortTestStats {
    guard_triggers: usize,
    max_depth_seen: u8,
    first_pass_buckets: usize,
    tie_break_index_u64_hits: usize,
    tie_break_full_u64_hits: usize,
    eytzinger_u64_hits: usize,
    eytzinger_u128_hits: usize,
    eytzinger_u128_pair_hits: usize,
    medium_3way_leaf_hits: usize,
    low_bits_zero_hits: usize,
    sparse_first_hits: usize,
    mark_tie_nudge_hits: usize,
}

#[derive(Debug, Clone, Copy)]
struct MarkPairNode {
    mark: u128,
    index: u128,
    count: u64,
    line_idx_and_bf: u32,
    avl_left: u32,
    avl_right: u32,
    avl_parent: u32,
    bucket_prev: u32,
    bucket_next: u32,
}

impl MarkPairNode {
    #[inline]
    const fn line_idx(self) -> u32 {
        self.line_idx_and_bf & LINE_IDX_MASK
    }

    #[inline]
    const fn bf(self) -> i8 {
        match self.line_idx_and_bf >> AVL_BF_SHIFT {
            AVL_BF_LEFT_HEAVY => -1,
            AVL_BF_RIGHT_HEAVY => 1,
            _ => 0,
        }
    }

    #[inline]
    fn set_bf(&mut self, bf: i8) {
        let bits = match bf {
            -1 => AVL_BF_LEFT_HEAVY,
            1 => AVL_BF_RIGHT_HEAVY,
            _ => AVL_BF_BALANCED,
        };
        self.line_idx_and_bf = (self.line_idx_and_bf & LINE_IDX_MASK) | (bits << AVL_BF_SHIFT);
    }
}

const _: () = assert!(core::mem::size_of::<RestingNode>() == 240);
const _: () = assert!(core::mem::size_of::<ShapeNode>() == 32);
const _: () = assert!(core::mem::size_of::<MarkPairNode>() == 64);

#[derive(Debug, Clone, Copy)]
struct LineSlot {
    active: bool,
    active_pos: u32,
    line: LineAggregate,
}

#[derive(Debug, Clone)]
struct LineTable {
    slab: Vec<LineSlot>,
    active_lines: Vec<u32>,
    overlay_memos: Vec<Option<LineOverlayMemo>>,
    resting_heads: Vec<u32>,
    resting_marks_dirty: Vec<bool>,
    resting_synced_mark: Vec<LineSyncedMark>,
    resting_sync_epoch: Vec<u32>,
    shape_indexed: Vec<bool>,
    posless_top_pair: Vec<(u128, u128)>,
    posless_top_count: Vec<u64>,
    posless_total_orders: Vec<u64>,
    posless_heap_root: Vec<u32>,
    posless_heap_nodes: Vec<u32>,
    free_slots: Vec<usize>,
    map: InstSlotMap,
}

impl LineTable {
    fn with_capacity(cap: usize) -> Self {
        Self {
            slab: Vec::with_capacity(cap),
            active_lines: Vec::with_capacity(cap),
            overlay_memos: Vec::with_capacity(cap),
            resting_heads: Vec::with_capacity(cap),
            resting_marks_dirty: Vec::with_capacity(cap),
            resting_synced_mark: Vec::with_capacity(cap),
            resting_sync_epoch: Vec::with_capacity(cap),
            shape_indexed: Vec::with_capacity(cap),
            posless_top_pair: Vec::with_capacity(cap),
            posless_top_count: Vec::with_capacity(cap),
            posless_total_orders: Vec::with_capacity(cap),
            posless_heap_root: Vec::with_capacity(cap),
            posless_heap_nodes: Vec::with_capacity(cap),
            free_slots: Vec::with_capacity(cap.min(64)),
            map: InstSlotMap::with_capacity(cap),
        }
    }

    #[inline]
    fn clear(&mut self) {
        if self.map.len != 0 {
            if self.map.len.saturating_mul(4) >= self.map.entries.len()
                || self.map.entries.len() <= 1024
            {
                self.map.clear();
            } else {
                for &idx in &self.active_lines {
                    let slot = &self.slab[idx as usize];
                    if slot.active {
                        self.map.remove(slot.line.instrument_id.0);
                    }
                }
            }
        }
        self.slab.clear();
        self.active_lines.clear();
        self.overlay_memos.clear();
        self.resting_heads.clear();
        self.resting_marks_dirty.clear();
        self.resting_synced_mark.clear();
        self.resting_sync_epoch.clear();
        self.shape_indexed.clear();
        self.posless_top_pair.clear();
        self.posless_top_count.clear();
        self.posless_total_orders.clear();
        self.posless_heap_root.clear();
        self.posless_heap_nodes.clear();
        self.free_slots.clear();
    }

    #[inline]
    fn get(&self, inst: InstrumentId) -> Option<&LineAggregate> {
        let idx = self.map.get(inst.0)?;
        Some(&self.slab[idx].line)
    }

    #[inline]
    fn get_idx(&self, inst: InstrumentId) -> Option<usize> {
        self.map.get(inst.0)
    }

    #[inline]
    fn get_by_idx(&self, idx: usize) -> &LineAggregate {
        &self.slab[idx].line
    }

    #[inline]
    fn get_mut(&mut self, inst: InstrumentId) -> Option<&mut LineAggregate> {
        let idx = self.map.get(inst.0)?;
        Some(&mut self.slab[idx].line)
    }

    #[inline]
    fn get_idx_and_mut(&mut self, inst: InstrumentId) -> Option<(usize, &mut LineAggregate)> {
        let idx = self.map.get(inst.0)?;
        Some((idx, &mut self.slab[idx].line))
    }

    #[inline]
    fn upsert_with_idx(
        &mut self,
        inst: InstrumentId,
        line: LineAggregate,
    ) -> (usize, &mut LineAggregate) {
        if let Some(idx) = self.map.get(inst.0) {
            self.slab[idx].line = line;
            return (idx, &mut self.slab[idx].line);
        }
        let active_pos = self.active_lines.len() as u32;
        let idx = if let Some(free) = self.free_slots.pop() {
            self.slab[free] = LineSlot {
                active: true,
                active_pos,
                line,
            };
            self.overlay_memos[free] = None;
            self.resting_heads[free] = EMPTY_NODE;
            self.resting_marks_dirty[free] = false;
            self.resting_synced_mark[free] = LineSyncedMark::Clean;
            self.resting_sync_epoch[free] = 0;
            self.shape_indexed[free] = false;
            self.posless_top_pair[free] = (0, 0);
            self.posless_top_count[free] = 0;
            self.posless_total_orders[free] = 0;
            self.posless_heap_root[free] = EMPTY_NODE;
            self.posless_heap_nodes[free] = 0;
            free
        } else {
            let idx = self.slab.len();
            self.slab.push(LineSlot {
                active: true,
                active_pos,
                line,
            });
            self.overlay_memos.push(None);
            self.resting_heads.push(EMPTY_NODE);
            self.resting_marks_dirty.push(false);
            self.resting_synced_mark.push(LineSyncedMark::Clean);
            self.resting_sync_epoch.push(0);
            self.shape_indexed.push(false);
            self.posless_top_pair.push((0, 0));
            self.posless_top_count.push(0);
            self.posless_total_orders.push(0);
            self.posless_heap_root.push(EMPTY_NODE);
            self.posless_heap_nodes.push(0);
            idx
        };
        self.active_lines.push(idx as u32);
        self.map.insert(inst.0, idx);
        (idx, &mut self.slab[idx].line)
    }

    #[inline]
    fn upsert(&mut self, inst: InstrumentId, line: LineAggregate) -> &mut LineAggregate {
        self.upsert_with_idx(inst, line).1
    }

    #[inline]
    fn remove(&mut self, inst: InstrumentId) {
        if let Some(idx) = self.map.remove(inst.0) {
            let pos = self.slab[idx].active_pos as usize;
            self.slab[idx].active = false;
            self.slab[idx].active_pos = EMPTY_NODE;
            self.active_lines.swap_remove(pos);
            if pos < self.active_lines.len() {
                let moved_idx = self.active_lines[pos] as usize;
                self.slab[moved_idx].active_pos = pos as u32;
            }
            self.overlay_memos[idx] = None;
            self.resting_heads[idx] = EMPTY_NODE;
            self.resting_marks_dirty[idx] = false;
            self.resting_synced_mark[idx] = LineSyncedMark::Clean;
            self.resting_sync_epoch[idx] = 0;
            self.shape_indexed[idx] = false;
            self.posless_top_pair[idx] = (0, 0);
            self.posless_top_count[idx] = 0;
            self.posless_total_orders[idx] = 0;
            self.posless_heap_root[idx] = EMPTY_NODE;
            self.posless_heap_nodes[idx] = 0;
            self.free_slots.push(idx);
        }
    }

    #[inline]
    fn values(&self) -> impl Iterator<Item = &LineAggregate> {
        self.active_lines
            .iter()
            .map(|&idx| &self.slab[idx as usize].line)
    }
}

#[derive(Clone, Copy)]
struct CachedPerLotTerms {
    side: Side,
    limit_price_ticks: u128,
    d_lot: i128,
    fee_ind: i128,
    pos_per_lot: i128,
    spot_buy_per_lot_res: i128,
}

struct LineRestingScanCtx<'a> {
    existing: &'a LineAggregate,
    mark_ticks: u128,
    index_ticks: u128,
    cash_quantum: u128,
    fee_treatment: FeeTreatment,
    require_matching_order_marks: bool,
    allow_stored_order_losses: bool,
    compute_hash: bool,
}

#[derive(Default)]
struct LineRestingAcc {
    buys_lots: u64,
    sells_lots: u64,
    res_quanta: i128,
    cash_buy_net: i128,
    cash_sell_net: i128,
    frag_loss_sum: i128,
    raw_loss_pos_sum: i128,
    rest_entry_hash: u64,
    used_fee_model: bool,
    cached_sell_bound: Option<SellFeeBound>,
    last_terms: Option<CachedPerLotTerms>,
}

struct LineRestingPatch {
    frag_loss_sum: i128,
    raw_loss_pos_sum: i128,
    rest_entry_hash: u64,
    used_fee_model: bool,
}

enum LineRestingScan {
    Matched(LineRestingPatch),
    Mismatch,
    Overflow,
}

#[derive(Debug, Clone, Copy)]
struct LineOverlayMemo {
    line_rev: u64,
    mark_price_ticks: u128,
    index_price_ticks: u128,
    has_resting_orders: bool,
    used_fee_model: bool,
    fee_identity: Option<FeeScheduleIdentity>,
    overlaid_line: LineAggregate,
}

/// Per-account exact fixed-point incremental evaluator (ADR 0003 §4.A).
///
/// On a clean position-less instrument line (`pos_count == 0 && q_lots == 0`, `!orders_stale`,
/// `!resting_marks_dirty`), `(mark_price_ticks, index_price_ticks)` is deterministically defined
/// as the lexicographic maximum across all live resting orders on that instrument.
///
/// On a dirty position-less line (`pos_count == 0`, `resting_marks_dirty == true`), resting marks
/// must remain uniform at the synced mark: [`Self::on_mark_with_losses`] rejects position-less
/// lines with mixed resting marks, and [`Self::apply_order`] / [`Self::on_fill`] reject off-mark
/// orders on synced position-less lines.
///
/// Per-line shape fallback chains are built lazily on the first dirty-line shape-fallback lookup
/// per line per rebuild in `ensure_line_shape_indexed`: that first lookup on a dirty line pays a
/// one-off `O(R_line)` scan (`0` heap allocations when [`Self::reserve_resting_capacity`] is sized;
/// allocates on unreserved caches), while all subsequent removals/fills on that line are `O(1)`.
///
/// Order-mark tracking maintains `(posless_top_pair, posless_top_count, posless_total_orders)`
/// lazily across [`Self::rebuild`] (`O(1)` per order, `0 B` `mark_pair_arena` allocated). On any
/// uniform/clean line (both position-less and positioned, `top_count == total`), adding a distinct
/// `(mark, index)` pair via [`Self::apply_order`] or [`Self::on_fill`] promotes in `O(1)` to a
/// 2-node intrusive `64 B` balanced AVL tree over `mark_pair_arena` (consuming **2 `MarkPairNode`s**
/// for that line, and collapsing back in `O(1)`), with **worst-case `O(log D)`** insert,
/// arbitrary delete, and top-mark removal regardless of trending/anchor patterns or position
/// closes. Note that this `O(log D)` intrusive `64 B` AVL constant factor (`Z5P` / `M3`) applies
/// to positioned lines carrying multiple distinct `(mark, index)` pairs just as it does to
/// position-less lines, trading a modest mean constant factor for worst-case `O(log D)` bounds
/// and `O(1)` position closes. On a mixed-mark line from [`Self::rebuild`] (`0 < top_count < total`), removing the
/// unique top-mark order on a positioned (`pos_count > 0 || q_lots != 0`) line defers
/// materialization in `O(1)` (`top_count = 0`, `0` `MarkPairNode`s allocated) until transitioning
/// to position-less; removing/replacing the unique top-mark order on a position-less mixed-mark
/// line (or transitioning a deferred positioned line to position-less) triggers at most once per
/// line per rebuild a one-off iterative bottom-up balanced AVL build in `materialize_line_mark_heap`
/// (`O(R_line + D)` when monotonic, pairwise-disjoint run concatenation, or via zero-waste budgeted
/// `2..=65`-way streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for
/// `5..=65` runs applies a small-`d` (`<= 8,192`) `O(k log d)` overlapped-mass pre-merge early-abort
/// check and monitors sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with
/// continuous `k`/run-interleave-aware thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on
/// abort performs an early abort (`<= 12.5%` emitted -> full sample sort + AVL link) or
/// suffix-preserving late abort (`> 12.5%` emitted -> preserves the emitted AVL prefix while
/// compacting/sample-sorting and streaming only the unconsumed suffix) — or worst-case `O(R_line + D log D)`
/// via a dense-mark shift-bucket fast path when `max_mark - min_mark <= 4 * n` and per-cache
/// salted SplitMix64 smooth padded Eytzinger (`2..=256`) sample sort with
/// top-8-bit MSD shift-bucket skew fallback + introsort depth guard, 16-lane intrusive gather, and
/// L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)` using
/// exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit spans (and `<= 512` L1
/// cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with
/// recursive radix tie-breaking for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`,
/// reserved when capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key`
/// over `leaf_u64` when only `leaf_u64` is reserved for `<= 8,192` pairs,
/// using `MarkPairNode::avl_left` as a temporary lane link, keeping caller thread stack usage
/// `<= 16 KiB` in release builds and `<= 32 KiB` in debug builds, with `0`
/// rotations and `0` heap allocations when
/// [`Self::reserve_resting_capacity`], [`Self::try_reserve_resting_capacity`],
/// [`Self::reserve_resting_capacity_with_mark_pairs`], or
/// [`Self::try_reserve_resting_capacity_with_mark_pairs`] is sized; allocates lazily on
/// unreserved caches — `0 B` `materialize_scratch` for `D <= 64`, `O(D)` leaf-only (`16 B/pair` +
/// `3,120 B` `kway_heap`) up to `8,192`, and `380,976 B` only when multi-bucket materialize runs — or if live pairs across all
/// lines exceed `reserved_mark_pair_capacity`), with subsequent top removals running in worst-case
/// `O(log D)`. On a `1M`-record distinct-mark line, first-top-cancel
/// materialization measures `~37.7 ms` reserved monotonic, `~51.8 ms` dense scrambled, `~54.9 ms`
/// sparse 40-bit `random_wide`, and `~51.3 ms` `2^43 + i` + outlier vs `~72.8 ms` cold unreserved
/// (`100k`: `~1.51 ms` reserved monotonic, `~2.36 ms` scrambled, `~4.44 ms` unreserved); preallocate
/// via [`Self::reserve_resting_capacity`] or [`Self::reserve_resting_capacity_with_mark_pairs`]
/// whenever first-top-cancel tail latency matters. Calling [`Self::on_mark_with_losses`] on a line
/// frees its mark-pair AVL tree in `free_line_mark_heap` with `0` heap allocations and zero
/// `mark_pair_hash` recomputation via `BUCKET_HEAD_TAG` in `MarkPairNode::bucket_prev` (Tier 1
/// whole-arena bulk `memset` or Tier 2 dense sequential zero-hash arena reset when that line owns
/// all active mark-pair nodes; Tier 2.5a dense sequential arena scan `O(D_arena)` when
/// `arena.len() <= 4 * D_line`, or Tier 3 single-pass `O(D_line)` zero-hash preorder unlink in
/// sparse multi-line books — amortized `O(1)` per distinct pair placed since the
/// previous sync, measuring `~40.8 µs p50` / `~45.2 µs` Criterion at `10k` and `~397.1 µs p50` /
/// `~463.1 µs` Criterion at `100k` cold multi-line).
///
/// Note on multi-line mark-pair sizing: `max_distinct_mark_pairs` bounds total live distinct
/// `(mark, index)` pairs **summed across all instrument lines**, including the 2 `MarkPairNode`s
/// per line allocated by 2-node promotion whenever a uniform line receives a second distinct pair;
/// size `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes` (for example, `1_024` covers
/// up to `512` uniform lines each carrying one off-mark quote; `600` such lines require
/// `>= 1_200`).
#[derive(Debug, Clone)]
pub struct IncrementalAccountCache {
    account: AccountId,
    semantics: FillSubsetSemantics,
    fee_treatment: FeeTreatment,
    tier_table: LinearTierTable,
    lines: LineTable,
    resting_arena: Vec<RestingNode>,
    resting_free_head: u32,
    resting_buckets: Vec<u32>,
    resting_distinct_len: usize,
    shape_arena: Vec<ShapeNode>,
    shape_free_head: u32,
    shape_buckets: Vec<u32>,
    shape_distinct_len: usize,
    mark_pair_arena: Vec<MarkPairNode>,
    mark_pair_free_head: u32,
    mark_pair_buckets: Vec<u32>,
    mark_pair_distinct_len: usize,
    mark_pair_materialize_buf: Vec<u32>,
    materialize_scratch: Box<MaterializeSortScratch>,
    reserved_resting_capacity: usize,
    reserved_mark_pair_capacity: usize,
    total_res: i128,
    total_req_lines: i128,
    abs_sum: u128,
    bad_count: usize,
    stale_lines_count: usize,
    marks_epoch: u64,
    built: bool,
    positions_snapshot_dirty: bool,
    resting_snapshot_dirty: bool,
    tracked_state_version: Option<u64>,
    tracked_positions_len: usize,
    tracked_resting_len: usize,
    tracked_positions_hash: u64,
    tracked_resting_hash: u64,
    fallback_resting_scratch: Vec<RestingOrderExposure>,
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

#[inline]
const fn kind_tag(kind: InstrumentKind) -> u64 {
    match kind {
        InstrumentKind::Spot => 1,
        InstrumentKind::LinearFutureOrPerp => 2,
        InstrumentKind::Option => 3,
    }
}

#[inline]
const fn side_tag(side: Side) -> u64 {
    match side {
        Side::Buy => 1,
        Side::Sell => 2,
    }
}

impl IncrementalAccountCache {
    /// Creates an incremental cache for `account`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] for the invalid combination
    /// `(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::RestingFeesIncluded)`.
    #[inline(never)]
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
            lines: LineTable::with_capacity(64),
            resting_arena: Vec::with_capacity(64),
            resting_free_head: EMPTY_NODE,
            resting_buckets: vec![EMPTY_NODE; INITIAL_RESTING_BUCKETS],
            resting_distinct_len: 0,
            shape_arena: Vec::new(),
            shape_free_head: EMPTY_NODE,
            shape_buckets: Vec::new(),
            shape_distinct_len: 0,
            mark_pair_arena: Vec::new(),
            mark_pair_free_head: EMPTY_NODE,
            mark_pair_buckets: Vec::new(),
            mark_pair_distinct_len: 0,
            mark_pair_materialize_buf: Vec::new(),
            materialize_scratch: MaterializeSortScratch::new_boxed(),
            reserved_resting_capacity: 0,
            reserved_mark_pair_capacity: 0,
            total_res: 0,
            total_req_lines: 0,
            abs_sum: 0,
            bad_count: 0,
            stale_lines_count: 0,
            marks_epoch: 0,
            built: false,
            positions_snapshot_dirty: false,
            resting_snapshot_dirty: false,
            tracked_state_version: None,
            tracked_positions_len: 0,
            tracked_resting_len: 0,
            tracked_positions_hash: 0,
            tracked_resting_hash: 0,
            fallback_resting_scratch: Vec::with_capacity(64),
            stats: CacheStats::default(),
        })
    }

    /// Fallibly preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and
    /// `max_distinct_mark_pairs` distinct `(mark_price_ticks, index_price_ticks)` pairs
    /// (`max_load = 0.75`) without heap reallocation on subsequent [`Self::apply_order`],
    /// [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`] calls while live distinct
    /// counts remain within those bounds.
    ///
    /// **Multi-line mark-pair sizing:** `max_distinct_mark_pairs` bounds total live distinct
    /// `(mark, index)` pairs **summed across all instrument lines**, including the **2
    /// `MarkPairNode`s per line** allocated during [`Self::apply_order`] / [`Self::on_fill`]
    /// 2-node AVL promotion whenever a second distinct pair appears on a uniform line (both
    /// position-less and positioned). Size `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes`
    /// (for example, `1_024` covers up to `512` uniform lines each carrying one off-mark quote; `600`
    /// such lines require `>= 1_200` pairs). Both [`Self::apply_order`] / [`Self::on_fill`] 2-node
    /// promotion and `materialize_line_mark_heap` will allocate if total live pairs across all
    /// lines exceed `reserved_mark_pair_capacity` (on a `1M`-record distinct-mark line, first
    /// materialization measures `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` scrambled, sparse
    /// `random_wide`, and outlier vs `~72.8 ms` cold unreserved).
    ///
    /// **Memory footprint:** preallocates one `240 B` `RestingNode`, one `32 B` `ShapeNode`, and
    /// `4 B` each in `resting_buckets` and `shape_buckets` per `max_resting_orders` (`~288.8 B/order`
    /// at `1_000_000` orders), plus one `64 B` `MarkPairNode`, `4 B` in `mark_pair_buckets`, and
    /// `4 B` in `mark_pair_materialize_buf` per `max_distinct_mark_pairs` (plus tiered
    /// `materialize_scratch`: `0 B` when `max_distinct_mark_pairs <= 64`, `16 * max_distinct_mark_pairs`
    /// leaf-only bytes up to `8,192` pairs, and `377,856 B` full sample-sort scratch above `8,192`).
    /// Callers with uniform or bounded-mark books can pass a small `max_distinct_mark_pairs` (for
    /// example `1_024`, covering up to `512` uniform lines each with one off-mark quote and yielding
    /// `275.48 MiB` total at `1_000_000` orders, well under `285 MiB`).
    ///
    /// Clamps retained reservations to the peak of prior reservations so subsequent
    /// [`Self::rebuild`] calls never shrink below the reserved capacity.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if either requested capacity exceeds
    /// `1 << 29` (`MAX_RESERVABLE_NODES`, `536_870_912`), if checked bucket sizing overflows
    /// `usize`, or if `Vec::try_reserve` / `Vec::try_reserve_exact` fails, leaving prior
    /// reservations and live cache state intact.
    ///
    /// Reservations proceed virtual-first in strict order: arenas and scratch buffers
    /// (`resting_arena`, `shape_arena`, `mark_pair_arena`, `mark_pair_materialize_buf`,
    /// `materialize_scratch`) are reserved before any bucket tables, then `resting_buckets`,
    /// `shape_buckets`, and
    /// `mark_pair_buckets` are reserved unfilled via `Vec::try_reserve_exact`, and only after
    /// all reservations succeed are the bucket tables resized/filled with `EMPTY_NODE` and
    /// rehashed. Thus an arena reservation failure allocates and faults zero bucket tables
    /// (earlier arenas that succeeded before a later failure may retain grown virtual capacity
    /// without page writes, while live lengths, contents, and `reserved_*` bounds stay
    /// intact). Note that `try_reserve` / `try_reserve_exact` validate allocator / OS virtual
    /// reservation only and cannot detect deferred overcommit exhaustion (for example under
    /// Linux `vm.overcommit_memory = 1`).
    pub fn try_reserve_resting_capacity_with_mark_pairs(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
    ) -> Result<(), RiskError> {
        #[cfg(test)]
        {
            self.try_reserve_resting_capacity_with_mark_pairs_inner(
                max_resting_orders,
                max_distinct_mark_pairs,
                None,
                None,
            )
        }
        #[cfg(not(test))]
        {
            self.try_reserve_resting_capacity_with_mark_pairs_inner(
                max_resting_orders,
                max_distinct_mark_pairs,
            )
        }
    }

    fn try_reserve_resting_capacity_with_mark_pairs_inner(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
        #[cfg(test)] fail_on_step: Option<ReserveStep>,
        #[cfg(test)] mut trace: Option<&mut Vec<ReserveStep>>,
    ) -> Result<(), RiskError> {
        let target_arena = self.reserved_resting_capacity.max(max_resting_orders);
        let target_mp_arena = self
            .reserved_mark_pair_capacity
            .max(max_distinct_mark_pairs);
        if target_arena > MAX_RESERVABLE_NODES {
            return Err(RiskError::InvalidInput(
                "max_resting_orders exceeds u32 node arena limit",
            ));
        }
        if target_mp_arena > MAX_RESERVABLE_NODES {
            return Err(RiskError::InvalidInput(
                "max_distinct_mark_pairs exceeds u32 node arena limit",
            ));
        }
        let target_buckets =
            if target_arena > 0 {
                Some(Self::checked_bucket_capacity_for(target_arena).ok_or(
                    RiskError::InvalidInput("max_resting_orders bucket capacity overflow"),
                )?)
            } else {
                None
            };
        let target_mp_buckets = if target_mp_arena > 0 {
            Some(Self::checked_bucket_capacity_for(target_mp_arena).ok_or(
                RiskError::InvalidInput("max_distinct_mark_pairs bucket capacity overflow"),
            )?)
        } else {
            None
        };

        // 1. Reserve arenas and scratch buffers first (virtual reservation only, no page writes).
        if target_arena > 0 {
            if self.resting_arena.capacity() < target_arena {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::RestingArena);
                    }
                    if fail_on_step == Some(ReserveStep::RestingArena) {
                        return Err(RiskError::InvalidInput("resting arena reservation failed"));
                    }
                }
                let additional = target_arena.saturating_sub(self.resting_arena.len());
                self.resting_arena
                    .try_reserve(additional)
                    .map_err(|_| RiskError::InvalidInput("resting arena reservation failed"))?;
            }
            if self.shape_arena.capacity() < target_arena {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::ShapeArena);
                    }
                    if fail_on_step == Some(ReserveStep::ShapeArena) {
                        return Err(RiskError::InvalidInput("shape arena reservation failed"));
                    }
                }
                let shape_additional = target_arena.saturating_sub(self.shape_arena.len());
                self.shape_arena
                    .try_reserve(shape_additional)
                    .map_err(|_| RiskError::InvalidInput("shape arena reservation failed"))?;
            }
        }
        if target_mp_arena > 0 && self.mark_pair_arena.capacity() < target_mp_arena {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairArena);
                }
                if fail_on_step == Some(ReserveStep::MarkPairArena) {
                    return Err(RiskError::InvalidInput(
                        "mark-pair arena reservation failed",
                    ));
                }
            }
            let mp_additional = target_mp_arena.saturating_sub(self.mark_pair_arena.len());
            self.mark_pair_arena
                .try_reserve(mp_additional)
                .map_err(|_| RiskError::InvalidInput("mark-pair arena reservation failed"))?;
        }
        if target_mp_arena > 0 && self.mark_pair_materialize_buf.capacity() < target_mp_arena {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairMaterializeBuf);
                }
                if fail_on_step == Some(ReserveStep::MarkPairMaterializeBuf) {
                    return Err(RiskError::InvalidInput(
                        "mark-pair materialize buffer reservation failed",
                    ));
                }
            }
            let buf_additional =
                target_mp_arena.saturating_sub(self.mark_pair_materialize_buf.len());
            self.mark_pair_materialize_buf
                .try_reserve(buf_additional)
                .map_err(|_| {
                    RiskError::InvalidInput("mark-pair materialize buffer reservation failed")
                })?;
        }
        if target_mp_arena > 64 && !self.materialize_scratch.is_reserved_for(target_mp_arena) {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairMaterializeScratch);
                }
                if fail_on_step == Some(ReserveStep::MarkPairMaterializeScratch) {
                    return Err(RiskError::InvalidInput(
                        "materialize sort scratch reservation failed",
                    ));
                }
            }
            self.materialize_scratch
                .try_reserve_for_mark_pairs(target_mp_arena)?;
        }

        // 2. Reserve bucket tables unfilled (`len == 0`, zero page writes).
        let new_resting_buckets = match target_buckets {
            Some(cap) if cap > self.resting_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::RestingBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::RestingBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };
        let new_shape_buckets = match target_buckets {
            Some(cap) if cap > self.shape_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::ShapeBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::ShapeBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };
        let new_mp_buckets = match target_mp_buckets {
            Some(cap) if cap > self.mark_pair_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::MarkPairBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::MarkPairBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };

        // 3. Only after every arena, buffer, and bucket reservation succeeded, fill & rehash.
        #[cfg(test)]
        if let Some(ref mut log) = trace {
            log.push(ReserveStep::BucketsFillAndRehash);
        }
        self.reserved_resting_capacity = target_arena;
        self.reserved_mark_pair_capacity = target_mp_arena;
        if let Some((cap, mut buckets)) = new_resting_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_resting_buckets_into(buckets);
        }
        if let Some((cap, mut buckets)) = new_shape_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_shape_buckets_into(buckets);
        }
        if let Some((cap, mut buckets)) = new_mp_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_mark_pair_buckets_into(buckets);
        }
        Ok(())
    }

    /// Fallibly preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and distinct
    /// `(mark, index)` pairs (`max_load = 0.75`) without heap reallocation on subsequent
    /// [`Self::apply_order`], [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`]
    /// calls.
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] with
    /// `(max_resting_orders, max_resting_orders)`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `max_resting_orders` exceeds
    /// `1 << 29` (`MAX_RESERVABLE_NODES`, `536_870_912`), overflows bucket sizing, or fails allocation, leaving prior
    /// reservations and live cache state intact (see
    /// [`Self::try_reserve_resting_capacity_with_mark_pairs`] for allocation ordering and OS
    /// overcommit caveats).
    pub fn try_reserve_resting_capacity(
        &mut self,
        max_resting_orders: usize,
    ) -> Result<(), RiskError> {
        self.try_reserve_resting_capacity_with_mark_pairs(max_resting_orders, max_resting_orders)
    }

    /// Preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and
    /// `max_distinct_mark_pairs` distinct `(mark_price_ticks, index_price_ticks)` pairs
    /// (`max_load = 0.75`) without heap reallocation on subsequent [`Self::apply_order`],
    /// [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`] calls while live distinct
    /// counts remain within those bounds.
    ///
    /// **Multi-line mark-pair sizing:** `max_distinct_mark_pairs` bounds total live distinct
    /// `(mark, index)` pairs **summed across all instrument lines**, including the **2
    /// `MarkPairNode`s per line** allocated during [`Self::apply_order`] / [`Self::on_fill`]
    /// 2-node AVL promotion whenever a second distinct pair appears on a uniform line (both
    /// position-less and positioned). Callers should size
    /// `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes` (for example, `1_024` covers
    /// up to `512` uniform lines each carrying one off-mark quote; `600` such lines require
    /// `>= 1_200` pairs). Both [`Self::apply_order`] / [`Self::on_fill`] 2-node promotion and
    /// `materialize_line_mark_heap` will allocate if live pairs across all lines exceed
    /// `reserved_mark_pair_capacity` (on a `1M`-record distinct-mark line, first materialization
    /// measures `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` scrambled, sparse `random_wide`,
    /// and outlier vs `~72.8 ms` cold unreserved).
    ///
    /// **Memory footprint:** preallocates one `240 B` `RestingNode`, one `32 B` `ShapeNode`, and
    /// `4 B` each in `resting_buckets` and `shape_buckets` per `max_resting_orders` (`~288.8 B/order`
    /// at `1_000_000` orders), plus one `64 B` `MarkPairNode`, `4 B` in `mark_pair_buckets`, and
    /// `4 B` in `mark_pair_materialize_buf` per `max_distinct_mark_pairs` (plus tiered
    /// `materialize_scratch`: `0 B` when `max_distinct_mark_pairs <= 64`, `16 * max_distinct_mark_pairs`
    /// leaf-only bytes up to `8,192` pairs, and `377,856 B` full sample-sort scratch above `8,192`).
    /// Callers with uniform or bounded-mark books can pass a small `max_distinct_mark_pairs` (for
    /// example `1_024`, yielding `275.48 MiB` total at `1_000_000` orders, well under `285 MiB`).
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] and ignores errors so
    /// out-of-range inputs (such as `(0, usize::MAX / 2)` or `(usize::MAX / 2, 0)`) or
    /// unallocatable sizes return cleanly without panicking or aborting and leave prior state
    /// intact. Callers who want explicit failure notification should use
    /// [`Self::try_reserve_resting_capacity_with_mark_pairs`].
    ///
    /// Clamps retained reservations to the peak of prior reservations so subsequent
    /// [`Self::rebuild`] calls never shrink below the reserved capacity.
    pub fn reserve_resting_capacity_with_mark_pairs(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
    ) {
        let _ = self.try_reserve_resting_capacity_with_mark_pairs(
            max_resting_orders,
            max_distinct_mark_pairs,
        );
    }

    /// Preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and distinct
    /// `(mark, index)` pairs (`max_load = 0.75`) without heap reallocation on subsequent
    /// [`Self::apply_order`], [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`]
    /// calls (including mixed-mark balanced AVL tree materialization, `apply_order` / `on_fill`
    /// 2-node promotion, and dirty-line shape-chain indexing).
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] with
    /// `(max_resting_orders, max_resting_orders)` (`~365.5 B/order`, `348.61 MiB` at `1_000_000`
    /// orders) and ignores errors so out-of-range or unallocatable inputs return cleanly without
    /// panicking or aborting while leaving prior state intact. Call
    /// [`Self::reserve_resting_capacity_with_mark_pairs`] directly when a smaller distinct
    /// mark-pair bound suffices (`275.48 MiB`, `< 285 MiB` at `1_000_000` orders and `1_024` pairs), or
    /// [`Self::try_reserve_resting_capacity`] when explicit failure notification is needed.
    ///
    /// Unreserved [`Self::rebuild`] calls instead leave `shape_arena` / `shape_buckets` and
    /// `mark_pair_arena` / `mark_pair_buckets` / `mark_pair_materialize_buf` /
    /// `materialize_scratch` unallocated (`236.88 MiB` at `1_000_000` orders): shape chains are
    /// built lazily on the first dirty-line shape-fallback lookup per line per rebuild (a one-off
    /// `O(R_line)` scan), and balanced AVL trees are materialized lazily bottom-up at most once per
    /// line per rebuild when removing the unique top-mark order on a rebuilt mixed-mark position-less
    /// line (or deferred on positioned lines until transitioning to position-less), sizing
    /// `materialize_scratch` lazily (`0 B` for `D <= 64`, `O(D)` leaf-only (`16 B/pair`) up to
    /// `8,192`, `377,856 B` only when multi-bucket materialize runs; `1M` distinct-mark first materialization
    /// measures `~72.8 ms` cold unreserved vs `~37.7 ms` reserved monotonic / `~51.3–54.9 ms`
    /// reserved scrambled, sparse `random_wide`, and outlier; `100k`: `~4.44 ms` unreserved vs
    /// `~1.51 ms` reserved monotonic / `~2.36 ms` reserved scrambled; preallocate when
    /// first-top-cancel tail latency matters).
    pub fn reserve_resting_capacity(&mut self, max_resting_orders: usize) {
        let _ = self
            .try_reserve_resting_capacity_with_mark_pairs(max_resting_orders, max_resting_orders);
    }

    #[inline]
    fn checked_bucket_capacity_for(distinct_orders: usize) -> Option<usize> {
        if distinct_orders > MAX_RESERVABLE_NODES {
            return None;
        }
        distinct_orders
            .checked_mul(4)?
            .checked_div(3)?
            .checked_add(1)?
            .max(INITIAL_RESTING_BUCKETS)
            .checked_next_power_of_two()
    }

    #[cold]
    fn try_reserve_unfilled_buckets(target_buckets: usize) -> Result<Vec<u32>, RiskError> {
        let mut v = Vec::new();
        v.try_reserve_exact(target_buckets)
            .map_err(|_| RiskError::InvalidInput("bucket table reservation failed"))?;
        Ok(v)
    }

    #[inline]
    fn bucket_capacity_for(distinct_orders: usize) -> usize {
        (distinct_orders.saturating_mul(4) / 3)
            .saturating_add(1)
            .max(INITIAL_RESTING_BUCKETS)
            .next_power_of_two()
    }

    /// Returns telemetry counters (`answered`, `fallbacks`, `builds`, `deferred`,
    /// `overlay_unmemoizable_misses`).
    #[must_use]
    pub const fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Returns the current marks epoch stored in the cache.
    #[must_use]
    pub const fn marks_epoch(&self) -> u64 {
        self.marks_epoch
    }

    /// Records that the cache's incremental state now matches host snapshot `state_version`
    /// so subsequent [`Self::evaluate_candidate_versioned`] calls with `state_version` avoid
    /// a full rebuild.
    #[inline]
    pub fn ack_state_version(&mut self, state_version: u64) {
        self.built = true;
        self.tracked_state_version = Some(state_version);
    }

    #[inline]
    fn line_position_entry(line: &LineAggregate) -> PositionEntry {
        PositionEntry {
            instrument_id: line.instrument_id,
            kind: line.kind,
            position_lots: line.q_lots,
            basis_quanta: line.basis_quanta,
            mark_price_ticks: line.mark_price_ticks,
            index_price_ticks: line.index_price_ticks,
            lot_size: line.lot_size,
            contract_num: line.contract_num,
            contract_den: line.contract_den,
            tick_size: line.tick_size,
        }
    }

    #[inline]
    fn position_entry_hash(p: &PositionEntry) -> u64 {
        let mut h = 0x517C_C1B7_2722_0A95_u64;
        h = mix_u64(h, p.instrument_id.0);
        h = mix_u64(h, kind_tag(p.kind));
        h = mix_u64(h, p.position_lots as u64);
        h = mix_u128(h, p.basis_quanta as u128);
        h = mix_u128(h, p.mark_price_ticks);
        h = mix_u128(h, p.index_price_ticks);
        h = mix_u128(h, p.lot_size);
        h = mix_u128(h, p.contract_num);
        h = mix_u128(h, p.contract_den);
        h = mix_u128(h, p.tick_size);
        splitmix64(h)
    }

    #[inline]
    fn shape_hash(r: &RestingOrderExposure) -> u64 {
        let mut h = 0x9E37_79B9_7F4A_7C15_u64;
        h = mix_u64(h, r.instrument_id.0);
        h = mix_u64(h, kind_tag(r.kind));
        h = mix_u64(h, side_tag(r.side));
        h = mix_u64(h, r.qty_lots);
        h = mix_u128(h, r.limit_price_ticks);
        h = mix_u128(h, r.lot_size);
        h = mix_u128(h, r.contract_num);
        h = mix_u128(h, r.contract_den);
        h = mix_u128(h, r.tick_size);
        h = mix_u64(h, u64::from(r.res_excluded));
        if r.res_excluded && r.kind == InstrumentKind::Spot && r.side == Side::Buy {
            h = mix_u128(h, r.res_quanta as u128);
        }
        splitmix64(h)
    }

    #[inline]
    fn same_order_shape(a: &RestingOrderExposure, b: &RestingOrderExposure) -> bool {
        let spot_res_ok = if a.res_excluded && a.kind == InstrumentKind::Spot && a.side == Side::Buy
        {
            a.res_quanta == b.res_quanta
        } else {
            true
        };
        a.instrument_id == b.instrument_id
            && a.kind == b.kind
            && a.side == b.side
            && a.qty_lots == b.qty_lots
            && a.limit_price_ticks == b.limit_price_ticks
            && a.lot_size == b.lot_size
            && a.contract_num == b.contract_num
            && a.contract_den == b.contract_den
            && a.tick_size == b.tick_size
            && a.res_excluded == b.res_excluded
            && spot_res_ok
    }

    #[inline]
    fn resting_entry_hash(r: &RestingOrderExposure) -> u64 {
        let mut h = 0x9E37_79B9_7F4A_7C15_u64;
        h = mix_u64(h, r.instrument_id.0);
        h = mix_u64(h, kind_tag(r.kind));
        h = mix_u64(h, side_tag(r.side));
        h = mix_u64(h, r.qty_lots);
        h = mix_u128(h, r.limit_price_ticks);
        h = mix_u128(h, r.mark_price_ticks);
        h = mix_u128(h, r.index_price_ticks);
        h = mix_u128(h, r.lot_size);
        h = mix_u128(h, r.contract_num);
        h = mix_u128(h, r.contract_den);
        h = mix_u128(h, r.tick_size);
        h = mix_u128(h, r.frag_loss_quanta as u128);
        h = mix_u128(h, r.raw_loss_quanta as u128);
        h = mix_u64(h, u64::from(r.res_excluded));
        h = mix_u128(h, r.res_quanta as u128);
        splitmix64(h)
    }

    fn positions_sum_hash(positions: &[PositionEntry]) -> u64 {
        let mut sum = 0_u64;
        for p in positions {
            sum = sum.wrapping_add(Self::position_entry_hash(p));
        }
        sum
    }

    fn resting_sum_hash(resting: &[RestingOrderExposure]) -> u64 {
        let mut sum = 0_u64;
        for r in resting {
            sum = sum.wrapping_add(Self::resting_entry_hash(r));
        }
        sum
    }

    #[inline]
    fn alloc_resting_node(&mut self, node: RestingNode) -> Option<u32> {
        if self.resting_free_head != EMPTY_NODE {
            let idx = self.resting_free_head;
            self.resting_free_head = self.resting_arena[idx as usize].line_next;
            self.resting_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.resting_arena.len()).ok()?;
            if idx == EMPTY_NODE {
                return None;
            }
            self.resting_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    fn free_resting_node(&mut self, idx: u32) {
        let next_free = self.resting_free_head;
        let slot = &mut self.resting_arena[idx as usize];
        slot.cur_mult = 0;
        slot.stale_mult = 0;
        slot.sync_epoch = 0;
        slot.shape_node = EMPTY_NODE;
        slot.line_prev = EMPTY_NODE;
        slot.line_next = next_free;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = EMPTY_NODE;
        slot.shape_member_prev = EMPTY_NODE;
        slot.shape_member_next = EMPTY_NODE;
        self.resting_free_head = idx;
    }

    #[inline]
    fn alloc_shape_node(&mut self, node: ShapeNode) -> Option<u32> {
        if self.shape_free_head != EMPTY_NODE {
            let idx = self.shape_free_head;
            self.shape_free_head = self.shape_arena[idx as usize].bucket_next;
            self.shape_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.shape_arena.len()).ok()?;
            if idx == EMPTY_NODE {
                return None;
            }
            self.shape_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    fn free_shape_node(&mut self, idx: u32) {
        let next_free = self.shape_free_head;
        let slot = &mut self.shape_arena[idx as usize];
        slot.total_mult = 0;
        slot.head_exact = EMPTY_NODE;
        slot.tail_exact = EMPTY_NODE;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = next_free;
        self.shape_free_head = idx;
    }

    #[inline]
    fn mark_pair_hash(line_idx: u32, mark: u128, index: u128) -> u64 {
        let mut h = 0x517C_C1B7_2722_0A95_u64;
        h = mix_u64(h, u64::from(line_idx));
        h = mix_u128(h, mark);
        h = mix_u128(h, index);
        splitmix64(h)
    }

    #[inline]
    fn alloc_mark_pair_node(&mut self, node: MarkPairNode) -> Option<u32> {
        if self.mark_pair_free_head != EMPTY_NODE {
            let idx = self.mark_pair_free_head;
            self.mark_pair_free_head = self.mark_pair_arena[idx as usize].bucket_next;
            self.mark_pair_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.mark_pair_arena.len()).ok()?;
            if (idx as usize) >= MAX_RESERVABLE_NODES {
                return None;
            }
            self.mark_pair_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    fn free_mark_pair_node(&mut self, idx: u32) {
        let next_free = self.mark_pair_free_head;
        let slot = &mut self.mark_pair_arena[idx as usize];
        slot.count = 0;
        slot.line_idx_and_bf &= LINE_IDX_MASK;
        slot.avl_left = EMPTY_NODE;
        slot.avl_right = EMPTY_NODE;
        slot.avl_parent = EMPTY_NODE;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = next_free;
        self.mark_pair_free_head = idx;
    }

    #[cold]
    fn rehash_resting_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        if new_buckets.len() <= self.resting_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.resting_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let next = self.resting_arena[cur as usize].bucket_next;
                let b = (self.resting_arena[cur as usize].entry_hash as usize) & mask;
                let old_head = new_buckets[b];
                self.resting_arena[cur as usize].bucket_prev = EMPTY_NODE;
                self.resting_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.resting_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.resting_buckets = new_buckets;
    }

    #[cold]
    fn rehash_resting_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap.max(INITIAL_RESTING_BUCKETS).next_power_of_two();
        if new_cap <= self.resting_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_resting_buckets_into(new_buckets);
    }

    #[cold]
    fn rehash_shape_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        if new_buckets.len() <= self.shape_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.shape_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let next = self.shape_arena[cur as usize].bucket_next;
                let b = (self.shape_arena[cur as usize].shape_hash as usize) & mask;
                let old_head = new_buckets[b];
                self.shape_arena[cur as usize].bucket_prev = EMPTY_NODE;
                self.shape_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.shape_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.shape_buckets = new_buckets;
    }

    #[cold]
    fn rehash_shape_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap.max(INITIAL_RESTING_BUCKETS).next_power_of_two();
        if new_cap <= self.shape_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_shape_buckets_into(new_buckets);
    }

    #[cold]
    fn rehash_mark_pair_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        debug_assert!(new_buckets.len() <= (1_usize << 30));
        if new_buckets.len() <= self.mark_pair_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.mark_pair_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let node = self.mark_pair_arena[cur as usize];
                let next = node.bucket_next;
                let h = Self::mark_pair_hash(node.line_idx(), node.mark, node.index);
                let b = (h as usize) & mask;
                let old_head = new_buckets[b];
                self.mark_pair_arena[cur as usize].bucket_prev = BUCKET_HEAD_TAG | (b as u32);
                self.mark_pair_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.mark_pair_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.mark_pair_buckets = new_buckets;
    }

    #[cold]
    fn rehash_mark_pair_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap
            .max(INITIAL_RESTING_BUCKETS)
            .next_power_of_two()
            .min(1_usize << 30);
        if new_cap <= self.mark_pair_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_mark_pair_buckets_into(new_buckets);
    }

    #[inline]
    fn find_mark_pair_node(&self, line_idx: u32, mark: u128, index: u128, h: u64) -> Option<u32> {
        if self.mark_pair_buckets.is_empty() {
            return None;
        }
        let mask = self.mark_pair_buckets.len() - 1;
        let bucket_idx = (h as usize) & mask;
        let mut cur = self.mark_pair_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &self.mark_pair_arena[cur as usize];
            if node.line_idx() == line_idx && node.mark == mark && node.index == index {
                return Some(cur);
            }
            cur = node.bucket_next;
        }
        None
    }

    #[inline]
    fn insert_mark_pair_node_with_hash(
        &mut self,
        line_idx: u32,
        mark: u128,
        index: u128,
        count: u64,
        h: u64,
    ) -> Option<u32> {
        if line_idx > LINE_IDX_MASK {
            return None;
        }
        if self.mark_pair_buckets.is_empty() {
            self.mark_pair_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        } else if self.mark_pair_distinct_len.saturating_mul(4)
            >= self.mark_pair_buckets.len().saturating_mul(3)
            && self.mark_pair_buckets.len() < (1_usize << 30)
        {
            let next_cap = self
                .mark_pair_buckets
                .len()
                .saturating_mul(2)
                .min(1_usize << 30);
            self.rehash_mark_pair_buckets(next_cap);
        }
        let mask = self.mark_pair_buckets.len() - 1;
        let bucket_idx = (h as usize) & mask;
        let old_head = self.mark_pair_buckets[bucket_idx];
        let node = MarkPairNode {
            mark,
            index,
            count,
            line_idx_and_bf: line_idx,
            avl_left: EMPTY_NODE,
            avl_right: EMPTY_NODE,
            avl_parent: EMPTY_NODE,
            bucket_prev: BUCKET_HEAD_TAG | (bucket_idx as u32),
            bucket_next: old_head,
        };
        let node_idx = self.alloc_mark_pair_node(node)?;
        if old_head != EMPTY_NODE {
            self.mark_pair_arena[old_head as usize].bucket_prev = node_idx;
        }
        self.mark_pair_buckets[bucket_idx] = node_idx;
        self.mark_pair_distinct_len = self.mark_pair_distinct_len.saturating_add(1);
        self.lines.posless_heap_nodes[line_idx as usize] =
            self.lines.posless_heap_nodes[line_idx as usize].saturating_add(1);
        Some(node_idx)
    }

    #[inline]
    fn unlink_mark_pair_node_loaded(&mut self, node_idx: u32, node: MarkPairNode) {
        let b_prev = node.bucket_prev;
        let b_next = node.bucket_next;
        if (b_prev & BUCKET_HEAD_TAG) != 0 {
            debug_assert_ne!(b_prev, EMPTY_NODE);
            let bucket_idx = (b_prev & !BUCKET_HEAD_TAG) as usize;
            self.mark_pair_buckets[bucket_idx] = b_next;
        } else {
            self.mark_pair_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.mark_pair_arena[b_next as usize].bucket_prev = b_prev;
        }
        let line_idx = node.line_idx() as usize;
        self.lines.posless_heap_nodes[line_idx] =
            self.lines.posless_heap_nodes[line_idx].saturating_sub(1);
        self.mark_pair_distinct_len = self.mark_pair_distinct_len.saturating_sub(1);
        self.free_mark_pair_node(node_idx);
    }

    #[inline]
    fn unlink_mark_pair_node(&mut self, node_idx: u32) {
        let node = self.mark_pair_arena[node_idx as usize];
        self.unlink_mark_pair_node_loaded(node_idx, node);
    }

    #[inline]
    fn avl_rotate_left(&mut self, root: &mut u32, x: u32) -> u32 {
        let y = self.mark_pair_arena[x as usize].avl_right;
        debug_assert_ne!(y, EMPTY_NODE);
        let p = self.mark_pair_arena[x as usize].avl_parent;
        let b = self.mark_pair_arena[y as usize].avl_left;

        self.mark_pair_arena[x as usize].avl_right = b;
        if b != EMPTY_NODE {
            self.mark_pair_arena[b as usize].avl_parent = x;
        }
        self.mark_pair_arena[y as usize].avl_left = x;
        self.mark_pair_arena[x as usize].avl_parent = y;
        self.mark_pair_arena[y as usize].avl_parent = p;
        if p == EMPTY_NODE {
            *root = y;
        } else if self.mark_pair_arena[p as usize].avl_left == x {
            self.mark_pair_arena[p as usize].avl_left = y;
        } else {
            self.mark_pair_arena[p as usize].avl_right = y;
        }
        y
    }

    #[inline]
    fn avl_rotate_right(&mut self, root: &mut u32, y: u32) -> u32 {
        let x = self.mark_pair_arena[y as usize].avl_left;
        debug_assert_ne!(x, EMPTY_NODE);
        let p = self.mark_pair_arena[y as usize].avl_parent;
        let b = self.mark_pair_arena[x as usize].avl_right;

        self.mark_pair_arena[y as usize].avl_left = b;
        if b != EMPTY_NODE {
            self.mark_pair_arena[b as usize].avl_parent = y;
        }
        self.mark_pair_arena[x as usize].avl_right = y;
        self.mark_pair_arena[y as usize].avl_parent = x;
        self.mark_pair_arena[x as usize].avl_parent = p;
        if p == EMPTY_NODE {
            *root = x;
        } else if self.mark_pair_arena[p as usize].avl_left == y {
            self.mark_pair_arena[p as usize].avl_left = x;
        } else {
            self.mark_pair_arena[p as usize].avl_right = x;
        }
        x
    }

    #[inline]
    fn avl_max(&self, mut cur: u32) -> u32 {
        if cur == EMPTY_NODE {
            return EMPTY_NODE;
        }
        while self.mark_pair_arena[cur as usize].avl_right != EMPTY_NODE {
            cur = self.mark_pair_arena[cur as usize].avl_right;
        }
        cur
    }

    #[inline]
    fn avl_insert(&mut self, root: &mut u32, node: u32) {
        let key = {
            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);
            (slot.mark, slot.index)
        };
        if *root == EMPTY_NODE {
            *root = node;
            return;
        }

        let mut cur = *root;
        let mut parent = EMPTY_NODE;
        let mut went_left = false;
        while cur != EMPTY_NODE {
            parent = cur;
            let c = &self.mark_pair_arena[cur as usize];
            if key < (c.mark, c.index) {
                cur = c.avl_left;
                went_left = true;
            } else {
                cur = c.avl_right;
                went_left = false;
            }
        }
        self.mark_pair_arena[node as usize].avl_parent = parent;
        if went_left {
            self.mark_pair_arena[parent as usize].avl_left = node;
        } else {
            self.mark_pair_arena[parent as usize].avl_right = node;
        }

        let mut child = node;
        let mut p = parent;
        while p != EMPTY_NODE {
            let came_from_left = self.mark_pair_arena[p as usize].avl_left == child;
            let old_bf = self.mark_pair_arena[p as usize].bf();
            let new_bf = if came_from_left {
                old_bf - 1
            } else {
                old_bf + 1
            };
            if new_bf == 0 {
                self.mark_pair_arena[p as usize].set_bf(0);
                break;
            }
            if new_bf == -1 || new_bf == 1 {
                self.mark_pair_arena[p as usize].set_bf(new_bf);
                child = p;
                p = self.mark_pair_arena[p as usize].avl_parent;
                continue;
            }
            if new_bf == -2 {
                let child_bf = self.mark_pair_arena[child as usize].bf();
                if child_bf <= 0 {
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[child as usize].set_bf(0);
                } else {
                    let g = self.mark_pair_arena[child as usize].avl_right;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_left(root, child);
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[child as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                }
                break;
            }
            // new_bf == 2
            let child_bf = self.mark_pair_arena[child as usize].bf();
            if child_bf >= 0 {
                self.avl_rotate_left(root, p);
                self.mark_pair_arena[p as usize].set_bf(0);
                self.mark_pair_arena[child as usize].set_bf(0);
            } else {
                let g = self.mark_pair_arena[child as usize].avl_left;
                let g_bf = self.mark_pair_arena[g as usize].bf();
                self.avl_rotate_right(root, child);
                self.avl_rotate_left(root, p);
                self.mark_pair_arena[p as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                self.mark_pair_arena[child as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                self.mark_pair_arena[g as usize].set_bf(0);
            }
            break;
        }
    }

    #[inline]
    fn avl_delete(&mut self, root: &mut u32, node: u32) {
        let (node_left, node_right, node_parent, node_bf) = {
            let n = self.mark_pair_arena[node as usize];
            (n.avl_left, n.avl_right, n.avl_parent, n.bf())
        };

        let (mut p, mut came_from_left) = if node_left != EMPTY_NODE && node_right != EMPTY_NODE {
            let mut succ = node_right;
            while self.mark_pair_arena[succ as usize].avl_left != EMPTY_NODE {
                succ = self.mark_pair_arena[succ as usize].avl_left;
            }
            let succ_parent = self.mark_pair_arena[succ as usize].avl_parent;
            let succ_right = self.mark_pair_arena[succ as usize].avl_right;

            let (rebal_parent, rebal_from_left) = if succ == node_right {
                (succ, false)
            } else {
                self.mark_pair_arena[succ_parent as usize].avl_left = succ_right;
                if succ_right != EMPTY_NODE {
                    self.mark_pair_arena[succ_right as usize].avl_parent = succ_parent;
                }
                self.mark_pair_arena[succ as usize].avl_right = node_right;
                self.mark_pair_arena[node_right as usize].avl_parent = succ;
                (succ_parent, true)
            };

            self.mark_pair_arena[succ as usize].avl_left = node_left;
            self.mark_pair_arena[node_left as usize].avl_parent = succ;
            self.mark_pair_arena[succ as usize].avl_parent = node_parent;
            self.mark_pair_arena[succ as usize].set_bf(node_bf);
            if node_parent == EMPTY_NODE {
                *root = succ;
            } else if self.mark_pair_arena[node_parent as usize].avl_left == node {
                self.mark_pair_arena[node_parent as usize].avl_left = succ;
            } else {
                self.mark_pair_arena[node_parent as usize].avl_right = succ;
            }

            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);

            (rebal_parent, rebal_from_left)
        } else {
            let child = if node_left != EMPTY_NODE {
                node_left
            } else {
                node_right
            };
            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);

            if node_parent == EMPTY_NODE {
                *root = child;
                if child != EMPTY_NODE {
                    self.mark_pair_arena[child as usize].avl_parent = EMPTY_NODE;
                }
                return;
            }
            let from_left = self.mark_pair_arena[node_parent as usize].avl_left == node;
            if from_left {
                self.mark_pair_arena[node_parent as usize].avl_left = child;
            } else {
                self.mark_pair_arena[node_parent as usize].avl_right = child;
            }
            if child != EMPTY_NODE {
                self.mark_pair_arena[child as usize].avl_parent = node_parent;
            }
            (node_parent, from_left)
        };

        while p != EMPTY_NODE {
            let old_bf = self.mark_pair_arena[p as usize].bf();
            if came_from_left {
                let new_bf = old_bf + 1;
                if new_bf == 1 {
                    self.mark_pair_arena[p as usize].set_bf(1);
                    break;
                }
                if new_bf == 0 {
                    self.mark_pair_arena[p as usize].set_bf(0);
                    let grand = self.mark_pair_arena[p as usize].avl_parent;
                    if grand != EMPTY_NODE {
                        came_from_left = self.mark_pair_arena[grand as usize].avl_left == p;
                    }
                    p = grand;
                    continue;
                }
                // new_bf == 2
                let r = self.mark_pair_arena[p as usize].avl_right;
                let r_bf = self.mark_pair_arena[r as usize].bf();
                if r_bf == 0 {
                    self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(1);
                    self.mark_pair_arena[r as usize].set_bf(-1);
                    break;
                }
                let new_sub = if r_bf == 1 {
                    let sub = self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[r as usize].set_bf(0);
                    sub
                } else {
                    let g = self.mark_pair_arena[r as usize].avl_left;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_right(root, r);
                    let sub = self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[r as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                    sub
                };
                let grand = self.mark_pair_arena[new_sub as usize].avl_parent;
                if grand != EMPTY_NODE {
                    came_from_left = self.mark_pair_arena[grand as usize].avl_left == new_sub;
                }
                p = grand;
            } else {
                let new_bf = old_bf - 1;
                if new_bf == -1 {
                    self.mark_pair_arena[p as usize].set_bf(-1);
                    break;
                }
                if new_bf == 0 {
                    self.mark_pair_arena[p as usize].set_bf(0);
                    let grand = self.mark_pair_arena[p as usize].avl_parent;
                    if grand != EMPTY_NODE {
                        came_from_left = self.mark_pair_arena[grand as usize].avl_left == p;
                    }
                    p = grand;
                    continue;
                }
                // new_bf == -2
                let l = self.mark_pair_arena[p as usize].avl_left;
                let l_bf = self.mark_pair_arena[l as usize].bf();
                if l_bf == 0 {
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(-1);
                    self.mark_pair_arena[l as usize].set_bf(1);
                    break;
                }
                let new_sub = if l_bf == -1 {
                    let sub = self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[l as usize].set_bf(0);
                    sub
                } else {
                    let g = self.mark_pair_arena[l as usize].avl_right;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_left(root, l);
                    let sub = self.avl_rotate_right(root, p);
                    self.mark_pair_arena[l as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                    sub
                };
                let grand = self.mark_pair_arena[new_sub as usize].avl_parent;
                if grand != EMPTY_NODE {
                    came_from_left = self.mark_pair_arena[grand as usize].avl_left == new_sub;
                }
                p = grand;
            }
        }
    }

    #[inline]
    fn free_line_mark_heap(&mut self, line_idx: usize) {
        let root = self.lines.posless_heap_root[line_idx];
        let line_nodes = self.lines.posless_heap_nodes[line_idx] as usize;
        if root == EMPTY_NODE {
            debug_assert_eq!(line_nodes, 0);
            return;
        }
        self.lines.posless_heap_root[line_idx] = EMPTY_NODE;

        // Tier 1: whole-arena bulk memset reset when this line owns all live mark-pair nodes
        // and the bucket table is sufficiently populated (`line_nodes * 16 >= buckets.len()`).
        if line_nodes == self.mark_pair_distinct_len
            && line_nodes.saturating_mul(16) >= self.mark_pair_buckets.len()
        {
            self.mark_pair_buckets.fill(EMPTY_NODE);
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
            self.lines.posless_heap_nodes[line_idx] = 0;
            return;
        }

        // Tier 2: dense sequential arena clear when this line owns all live mark-pair nodes
        // in a large pre-reserved bucket table and the arena has <= 2x live nodes (zero-hash
        // via `BUCKET_HEAD_TAG`).
        if line_nodes == self.mark_pair_distinct_len
            && self.mark_pair_arena.len() <= line_nodes.saturating_mul(2)
        {
            if !self.mark_pair_buckets.is_empty() {
                for node in &self.mark_pair_arena {
                    if node.count != 0 && (node.bucket_prev & BUCKET_HEAD_TAG) != 0 {
                        debug_assert_ne!(node.bucket_prev, EMPTY_NODE);
                        self.mark_pair_buckets[(node.bucket_prev & !BUCKET_HEAD_TAG) as usize] =
                            EMPTY_NODE;
                    }
                }
            }
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
            self.lines.posless_heap_nodes[line_idx] = 0;
            return;
        }

        // Tier 2.5a: multi-line dense sequential arena scan when `arena.len() <= 4 * line_nodes`,
        // unlinking matching live nodes in linear arena order (zero hashing via `BUCKET_HEAD_TAG`).
        if line_nodes < self.mark_pair_distinct_len
            && self.mark_pair_arena.len() <= line_nodes.saturating_mul(4)
        {
            let line_u32 = line_idx as u32;
            let mut freed = 0_usize;
            for idx in 0..self.mark_pair_arena.len() {
                let node = self.mark_pair_arena[idx];
                if node.count != 0 && node.line_idx() == line_u32 {
                    self.unlink_mark_pair_node_loaded(idx as u32, node);
                    freed += 1;
                    if freed == line_nodes {
                        break;
                    }
                }
            }
            debug_assert_eq!(self.lines.posless_heap_nodes[line_idx], 0);
            return;
        }

        // Tier 3: general multi-line / sparse single-visit preorder unlink using `avl_parent`
        // as an intrusive stack pointer for deferred right subtrees.
        let mut stack_top = EMPTY_NODE;
        let mut cur = root;
        while cur != EMPTY_NODE {
            let node = self.mark_pair_arena[cur as usize];
            self.unlink_mark_pair_node_loaded(cur, node);
            let left = node.avl_left;
            let right = node.avl_right;
            if left != EMPTY_NODE {
                if right != EMPTY_NODE {
                    self.mark_pair_arena[right as usize].avl_parent = stack_top;
                    stack_top = right;
                }
                cur = left;
            } else if right != EMPTY_NODE {
                cur = right;
            } else if stack_top != EMPTY_NODE {
                cur = stack_top;
                stack_top = self.mark_pair_arena[cur as usize].avl_parent;
            } else {
                cur = EMPTY_NODE;
            }
        }
        debug_assert_eq!(self.lines.posless_heap_nodes[line_idx], 0);
    }

    #[inline]
    fn avl_insert_or_inc(
        &mut self,
        line_u32: u32,
        root: &mut u32,
        pair: (u128, u128),
        count: u64,
    ) -> Option<u32> {
        let h = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        if let Some(existing) = self.find_mark_pair_node(line_u32, pair.0, pair.1, h) {
            self.mark_pair_arena[existing as usize].count = self.mark_pair_arena[existing as usize]
                .count
                .saturating_add(count);
            Some(existing)
        } else if let Some(new_node) =
            self.insert_mark_pair_node_with_hash(line_u32, pair.0, pair.1, count, h)
        {
            self.avl_insert(root, new_node);
            Some(new_node)
        } else {
            None
        }
    }

    #[inline]
    const fn complete_avl_height(n: usize) -> i8 {
        (usize::BITS - n.leading_zeros()) as i8
    }

    fn link_sorted_mark_pair_avl(
        arena: &mut [MarkPairNode],
        sorted: &[u32],
        lo: usize,
        hi: usize,
        parent: u32,
    ) -> u32 {
        let total = hi - lo;
        debug_assert!(total > 0);
        let root_idx = sorted[lo + (total >> 1)];
        let mut stack = [(0_usize, 0_usize, EMPTY_NODE); 36];
        let mut sp = 0_usize;
        let mut cur = (lo, hi, parent);
        loop {
            let (c_lo, c_hi, c_parent) = cur;
            let n = c_hi - c_lo;
            debug_assert!(n > 0);
            if n == 1 {
                let node_idx = sorted[c_lo];
                let slot = &mut arena[node_idx as usize];
                slot.avl_left = EMPTY_NODE;
                slot.avl_right = EMPTY_NODE;
                slot.avl_parent = c_parent;
                slot.set_bf(0);
            } else if n == 2 {
                let left_idx = sorted[c_lo];
                let r_idx = sorted[c_lo + 1];
                {
                    let left_slot = &mut arena[left_idx as usize];
                    left_slot.avl_left = EMPTY_NODE;
                    left_slot.avl_right = EMPTY_NODE;
                    left_slot.avl_parent = r_idx;
                    left_slot.set_bf(0);
                }
                {
                    let root_slot = &mut arena[r_idx as usize];
                    root_slot.avl_left = left_idx;
                    root_slot.avl_right = EMPTY_NODE;
                    root_slot.avl_parent = c_parent;
                    root_slot.set_bf(-1);
                }
            } else if n == 3 {
                let left_idx = sorted[c_lo];
                let r_idx = sorted[c_lo + 1];
                let right_idx = sorted[c_lo + 2];
                {
                    let left_slot = &mut arena[left_idx as usize];
                    left_slot.avl_left = EMPTY_NODE;
                    left_slot.avl_right = EMPTY_NODE;
                    left_slot.avl_parent = r_idx;
                    left_slot.set_bf(0);
                }
                {
                    let right_slot = &mut arena[right_idx as usize];
                    right_slot.avl_left = EMPTY_NODE;
                    right_slot.avl_right = EMPTY_NODE;
                    right_slot.avl_parent = r_idx;
                    right_slot.set_bf(0);
                }
                {
                    let root_slot = &mut arena[r_idx as usize];
                    root_slot.avl_left = left_idx;
                    root_slot.avl_right = right_idx;
                    root_slot.avl_parent = c_parent;
                    root_slot.set_bf(0);
                }
            } else {
                let mid = c_lo + (n >> 1);
                let nl = mid - c_lo;
                let nr = c_hi - (mid + 1);
                let node_idx = sorted[mid];
                let left = sorted[c_lo + (nl >> 1)];
                let right = sorted[mid + 1 + (nr >> 1)];
                let bf = Self::complete_avl_height(nr) - Self::complete_avl_height(nl);
                let slot = &mut arena[node_idx as usize];
                slot.avl_left = left;
                slot.avl_right = right;
                slot.avl_parent = c_parent;
                slot.set_bf(bf);

                if nl >= nr {
                    stack[sp] = (c_lo, mid, node_idx);
                    sp += 1;
                    cur = (mid + 1, c_hi, node_idx);
                } else {
                    stack[sp] = (mid + 1, c_hi, node_idx);
                    sp += 1;
                    cur = (c_lo, mid, node_idx);
                }
                continue;
            }
            if sp == 0 {
                break;
            }
            sp -= 1;
            cur = stack[sp];
        }
        root_idx
    }

    #[inline]
    fn sort_2_mark_pairs_slice(arena: &[MarkPairNode], slice: &mut [u32]) {
        let i0 = slice[0];
        let i1 = slice[1];
        let a = &arena[i0 as usize];
        let b = &arena[i1 as usize];
        if (a.mark, a.index) > (b.mark, b.index) {
            slice[0] = i1;
            slice[1] = i0;
        }
    }

    #[inline(never)]
    fn sort_small_mark_pairs_slice(arena: &[MarkPairNode], slice: &mut [u32]) {
        slice.sort_unstable_by(|&a, &b| {
            let na = &arena[a as usize];
            let nb = &arena[b as usize];
            (na.mark, na.index).cmp(&(nb.mark, nb.index))
        });
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_index_radix_group(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        let max_node = arena.len().saturating_sub(1);
        if parent_idx_span <= u64::MAX as u128 {
            if len <= 512 || tmp_slice.len() < len || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
            {
                for item in slice.iter_mut() {
                    item.0 = (arena[(item.1 as usize).min(max_node)].index - parent_min_idx) as u64;
                }
                slice.sort_unstable_by_key(|&(k, _)| k);
                return;
            }
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.tie_break_index_u64_hits += 1;
            }
            let mut min_lo = u64::MAX;
            let mut max_lo = 0_u64;
            for item in slice.iter_mut() {
                let lo = (arena[(item.1 as usize).min(max_node)].index - parent_min_idx) as u64;
                item.0 = lo;
                min_lo = min_lo.min(lo);
                max_lo = max_lo.max(lo);
            }
            let grp_span = max_lo - min_lo;
            if grp_span == 0 {
                return;
            }
            let idx_shift = (64 - grp_span.leading_zeros()).saturating_sub(40);
            let mut or_keys = 0_u64;
            for item in slice.iter_mut() {
                let k = item.0 - min_lo;
                item.0 = k;
                or_keys |= k;
            }
            let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
                slice,
                &mut tmp_slice[..len],
                radix_hist,
                or_keys,
                idx_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            if !in_src {
                slice.copy_from_slice(&tmp_slice[..len]);
            }
            if idx_shift > 0 && !fully_sorted {
                Self::tie_break_leaf_u64_in_register(
                    slice,
                    &mut tmp_slice[..len],
                    radix_hist,
                    idx_shift,
                    #[cfg(test)]
                    stats,
                );
            }
            return;
        }
        if len <= 512
            || depth >= 4
            || tmp_slice.len() < len
            || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
        {
            slice.sort_unstable_by(|a, b| {
                arena[(a.1 as usize).min(max_node)]
                    .index
                    .cmp(&arena[(b.1 as usize).min(max_node)].index)
            });
            return;
        }
        let first_idx = arena[(slice[0].1 as usize).min(max_node)].index;
        let mut grp_min_idx = first_idx;
        let mut grp_max_idx = first_idx;
        for item in &slice[1..] {
            let idx_val = arena[(item.1 as usize).min(max_node)].index;
            grp_min_idx = grp_min_idx.min(idx_val);
            grp_max_idx = grp_max_idx.max(idx_val);
        }
        let grp_span = grp_max_idx - grp_min_idx;
        if grp_span == 0 {
            return;
        }
        let idx_shift = (128 - grp_span.leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for item in slice.iter_mut() {
            let k =
                ((arena[(item.1 as usize).min(max_node)].index - grp_min_idx) >> idx_shift) as u64;
            item.0 = k;
            or_keys |= k;
        }
        let in_src =
            Self::radix_sort_u64_pair_slice_flag(slice, &mut tmp_slice[..len], radix_hist, or_keys);
        if !in_src {
            slice.copy_from_slice(&tmp_slice[..len]);
        }
        if idx_shift > 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                slice,
                tmp_slice,
                radix_hist,
                grp_min_idx,
                grp_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_index(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let k = slice[s].0;
            let mut e = s + 1;
            while e < len && slice[e].0 == k {
                e += 1;
            }
            if e - s == 2 {
                let i0 = slice[s].1;
                let i1 = slice[s + 1].1;
                if arena[(i0 as usize).min(max_node)].index
                    > arena[(i1 as usize).min(max_node)].index
                {
                    slice.swap(s, s + 1);
                }
            } else if e - s > 2 {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    &mut slice[s..e],
                    tmp_slice,
                    radix_hist,
                    parent_min_idx,
                    parent_idx_span,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
            s = e;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_low_bits_small(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        low_mask_u64: u64,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        if !mark_only && parent_idx_span <= u64::MAX as u128 {
            let first_mark = arena[(grp[0].1 as usize).min(max_node)].mark;
            let mut all_same = true;
            for item in grp.iter_mut() {
                let node = &arena[(item.1 as usize).min(max_node)];
                if node.mark != first_mark {
                    all_same = false;
                    break;
                }
                item.0 = (node.index - parent_min_idx) as u64;
            }
            if all_same {
                grp.sort_unstable_by_key(|&(k, _)| k);
                return;
            }
        }
        let mut first_lo = 0_u64;
        let mut all_same = true;
        for (pos, item) in grp.iter_mut().enumerate() {
            let lo = ((arena[(item.1 as usize).min(max_node)].mark - prev_min_mark) as u64)
                & low_mask_u64;
            item.0 = lo;
            if pos == 0 {
                first_lo = lo;
            } else if lo != first_lo {
                all_same = false;
            }
        }
        if !all_same {
            grp.sort_unstable_by_key(|&(k, _)| k);
        }
        if !mark_only {
            Self::tie_break_leaf_u64_index(
                arena,
                grp,
                tmp_slice,
                radix_hist,
                parent_min_idx,
                parent_idx_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_low_bits_radix(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        low_mask_u64: u64,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        #[cfg(test)]
        if let Some(st) = stats.as_deref_mut() {
            st.tie_break_full_u64_hits += 1;
        }
        let max_node = arena.len().saturating_sub(1);
        let grp_len = grp.len();
        let mut min_lo = u64::MAX;
        let mut max_lo = 0_u64;
        for item in grp.iter_mut() {
            let lo = ((arena[(item.1 as usize).min(max_node)].mark - prev_min_mark) as u64)
                & low_mask_u64;
            item.0 = lo;
            min_lo = min_lo.min(lo);
            max_lo = max_lo.max(lo);
        }
        let sub_span = max_lo - min_lo;
        if sub_span == 0 {
            if !mark_only {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    parent_min_idx,
                    parent_idx_span,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
            return;
        }
        let sub_shift = (64 - sub_span.leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for item in grp.iter_mut() {
            let k_sub = item.0 - min_lo;
            item.0 = k_sub;
            or_keys |= k_sub;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            grp,
            &mut tmp_slice[..grp_len],
            radix_hist,
            or_keys,
            sub_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            grp.copy_from_slice(&tmp_slice[..grp_len]);
        }
        if sub_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                grp,
                &mut tmp_slice[..grp_len],
                radix_hist,
                sub_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if !mark_only {
            Self::tie_break_leaf_u64_index(
                arena,
                grp,
                tmp_slice,
                radix_hist,
                parent_min_idx,
                parent_idx_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    fn tie_break_leaf_u64_cmp_fallback(arena: &[MarkPairNode], grp: &mut [(u64, u32)]) {
        let max_node = arena.len().saturating_sub(1);
        grp.sort_unstable_by(|a, b| {
            let na = &arena[(a.1 as usize).min(max_node)];
            let nb = &arena[(b.1 as usize).min(max_node)];
            (na.mark, na.index).cmp(&(nb.mark, nb.index))
        });
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_wide_group(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_mark_span: u128,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let grp_len = grp.len();
        let first = &arena[(grp[0].1 as usize).min(max_node)];
        let mut sub_min_m = first.mark;
        let mut sub_max_m = first.mark;
        let mut sub_min_i = first.index;
        let mut sub_max_i = first.index;
        if mark_only {
            for item in &grp[1..] {
                let m = arena[(item.1 as usize).min(max_node)].mark;
                sub_min_m = sub_min_m.min(m);
                sub_max_m = sub_max_m.max(m);
            }
        } else {
            for item in &grp[1..] {
                let node = &arena[(item.1 as usize).min(max_node)];
                sub_min_m = sub_min_m.min(node.mark);
                sub_max_m = sub_max_m.max(node.mark);
                sub_min_i = sub_min_i.min(node.index);
                sub_max_i = sub_max_i.max(node.index);
            }
        }
        let sub_mark_span = sub_max_m - sub_min_m;
        if sub_mark_span == 0 {
            if !mark_only && sub_min_i != sub_max_i {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    sub_min_i,
                    sub_max_i - sub_min_i,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
        } else if sub_mark_span < prev_mark_span {
            let sub_shift = (128 - sub_mark_span.leading_zeros()).saturating_sub(40);
            let mut or_keys = 0_u64;
            for item in grp.iter_mut() {
                let k_sub =
                    ((arena[(item.1 as usize).min(max_node)].mark - sub_min_m) >> sub_shift) as u64;
                item.0 = k_sub;
                or_keys |= k_sub;
            }
            let in_src = Self::radix_sort_u64_pair_slice_flag(
                grp,
                &mut tmp_slice[..grp_len],
                radix_hist,
                or_keys,
            );
            if !in_src {
                grp.copy_from_slice(&tmp_slice[..grp_len]);
            }
            if sub_shift == 0 {
                if !mark_only && sub_min_i != sub_max_i {
                    Self::tie_break_leaf_u64_index(
                        arena,
                        grp,
                        tmp_slice,
                        radix_hist,
                        sub_min_i,
                        sub_max_i - sub_min_i,
                        depth + 1,
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                }
            } else {
                Self::tie_break_leaf_u64_full(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    sub_min_m,
                    sub_mark_span,
                    sub_shift,
                    mark_only,
                    parent_min_idx,
                    parent_idx_span,
                    depth + 1,
                    #[cfg(test)]
                    stats,
                );
            }
        } else {
            Self::tie_break_leaf_u64_cmp_fallback(arena, grp);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_leaf_u64_full(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        prev_mark_span: u128,
        prev_shift: u32,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let k = slice[s].0;
            let mut e = s + 1;
            while e < len && slice[e].0 == k {
                e += 1;
            }
            if e - s == 2 {
                let na = &arena[(slice[s].1 as usize).min(max_node)];
                let nb = &arena[(slice[s + 1].1 as usize).min(max_node)];
                if (na.mark, na.index) > (nb.mark, nb.index) {
                    slice.swap(s, s + 1);
                }
            } else if e - s > 2 {
                let grp_len = e - s;
                if prev_shift > 0 && prev_shift <= 64 {
                    let low_mask_u64: u64 = if prev_shift == 64 {
                        u64::MAX
                    } else {
                        (1_u64 << prev_shift) - 1
                    };
                    if grp_len <= 512
                        || tmp_slice.len() < grp_len
                        || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
                    {
                        Self::tie_break_leaf_u64_low_bits_small(
                            arena,
                            &mut slice[s..e],
                            tmp_slice,
                            radix_hist,
                            prev_min_mark,
                            low_mask_u64,
                            mark_only,
                            parent_min_idx,
                            parent_idx_span,
                            depth,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                    } else {
                        Self::tie_break_leaf_u64_low_bits_radix(
                            arena,
                            &mut slice[s..e],
                            tmp_slice,
                            radix_hist,
                            prev_min_mark,
                            low_mask_u64,
                            mark_only,
                            parent_min_idx,
                            parent_idx_span,
                            depth,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                    }
                } else if grp_len > 512
                    && tmp_slice.len() >= grp_len
                    && radix_hist.len() >= SAMPLE_SORT_RADIX_HIST_LEN
                    && depth < 4
                {
                    Self::tie_break_leaf_u64_wide_group(
                        arena,
                        &mut slice[s..e],
                        tmp_slice,
                        radix_hist,
                        prev_mark_span,
                        mark_only,
                        parent_min_idx,
                        parent_idx_span,
                        depth,
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                } else {
                    Self::tie_break_leaf_u64_cmp_fallback(arena, &mut slice[s..e]);
                }
            }
            s = e;
        }
    }

    #[cfg(test)]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_u64(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
    ) {
        let mut empty_tmp = Vec::new();
        let mut empty_hist = Vec::new();
        Self::sort_leaf_u64_with_tmp(
            arena,
            slice,
            leaf,
            &mut empty_tmp,
            &mut empty_hist,
            min_mark,
            max_mark,
            min_idx,
            max_idx,
            all_index_eq_mark,
            None,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_radix_single_u64<const BY_MARK: bool>(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        base: u128,
        span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let shift = (64 - (span as u64).leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let node = &arena[(idx as usize).min(max_node)];
            let raw = if BY_MARK { node.mark } else { node.index };
            let k = (raw - base) as u64;
            *dst = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst_leaf,
            tmp_slice,
            hist_slice,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (dst_leaf, tmp_slice)
        } else {
            (tmp_slice, dst_leaf)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                hist_slice,
                shift,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_radix_wide_idx(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let shift64 = (128 - idx_span.leading_zeros()).saturating_sub(64);
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift64) as u64;
            *dst = (k, idx);
        }
        dst_leaf.sort_unstable_by_key(|&(k, _)| k);
        if shift64 > 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_radix_wide_mark(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let shift64 = (128 - mark_span.leading_zeros()).saturating_sub(64);
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift64) as u64;
            *dst = (k, idx);
        }
        dst_leaf.sort_unstable_by_key(|&(k, _)| k);
        if !mark_only && shift64 == 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        } else if shift64 > 0 {
            Self::tie_break_leaf_u64_full(
                arena,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_mark,
                mark_span,
                shift64,
                mark_only,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_radix_packed_u8_u32(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        min_idx: u128,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let node = &arena[(idx as usize).min(max_node)];
            let k = (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64);
            *dst = (k, idx);
            or_keys |= k;
        }
        Self::radix_sort_u64_pair_slice_flag(dst_leaf, tmp_slice, hist_slice, or_keys)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_radix_mark_u64_tie_idx(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let shift = (64 - (mark_span as u64).leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = (arena[(idx as usize).min(max_node)].mark - min_mark) as u64;
            *dst = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst_leaf,
            tmp_slice,
            hist_slice,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (dst_leaf, tmp_slice)
        } else {
            (tmp_slice, dst_leaf)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                hist_slice,
                shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        Self::tie_break_leaf_u64_index(
            arena,
            sorted,
            scratch_tmp,
            hist_slice,
            min_idx,
            idx_span,
            0,
            #[cfg(test)]
            stats,
        );
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_u64_radix(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut [(u64, u32)],
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut Vec<u16>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        debug_assert!(len <= SAMPLE_SORT_LEAF_U64_CAP);
        if leaf_tmp.len() < len {
            leaf_tmp.resize(len, (0, 0));
        }
        if radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
            radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
        }
        let dst_leaf = &mut leaf[..len];
        let tmp_slice = &mut leaf_tmp[..len];
        let hist_slice = &mut radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;

        let in_src = if mark_span == 0 {
            if idx_span <= u64::MAX as u128 {
                Self::sort_leaf_radix_single_u64::<false>(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::sort_leaf_radix_wide_idx(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
                true
            }
        } else if idx_span == 0 || all_index_eq_mark {
            if mark_span <= u64::MAX as u128 {
                Self::sort_leaf_radix_single_u64::<true>(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_mark,
                    mark_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::sort_leaf_radix_wide_mark(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_mark,
                    mark_span,
                    true,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
                true
            }
        } else if mark_span <= 255 && idx_span <= u32::MAX as u128 {
            Self::sort_leaf_radix_packed_u8_u32(
                arena, slice, dst_leaf, tmp_slice, hist_slice, min_mark, min_idx,
            )
        } else if mark_span <= u64::MAX as u128 {
            Self::sort_leaf_radix_mark_u64_tie_idx(
                arena,
                slice,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_mark,
                mark_span,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else {
            Self::sort_leaf_radix_wide_mark(
                arena,
                slice,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_mark,
                mark_span,
                false,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
            true
        };

        let final_slice: &[(u64, u32)] = if in_src { dst_leaf } else { tmp_slice };
        for (dst, &(_, idx)) in slice.iter_mut().zip(final_slice.iter()) {
            *dst = idx;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_u64_fallback(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        dst_leaf: &mut [(u64, u32)],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        if mark_span == 0 {
            let shift = (128 - idx_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift > 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        } else if idx_span == 0 || all_index_eq_mark {
            let shift = (128 - mark_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift > 0 {
                Self::tie_break_leaf_u64_full(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_mark,
                    mark_span,
                    shift,
                    true,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        } else if mark_span <= u32::MAX as u128 && idx_span <= u32::MAX as u128 {
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                let node = &arena[(idx as usize).min(max_node)];
                let k = (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64);
                *dst = (k, idx);
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
        } else {
            let shift = (128 - mark_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift == 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            } else {
                Self::tie_break_leaf_u64_full(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_mark,
                    mark_span,
                    shift,
                    false,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        for (dst, &(_, idx)) in slice.iter_mut().zip(dst_leaf.iter()) {
            *dst = idx;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_leaf_u64_with_tmp(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut Vec<u16>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        if leaf.len() < len {
            leaf.resize(len, (0, 0));
        }
        let use_radix = len > 64
            && len <= SAMPLE_SORT_LEAF_U64_CAP
            && leaf_tmp.capacity() >= len
            && radix_hist.capacity() >= SAMPLE_SORT_RADIX_HIST_LEN;

        if use_radix {
            Self::sort_leaf_u64_radix(
                arena,
                slice,
                &mut leaf[..len],
                leaf_tmp,
                radix_hist,
                min_mark,
                max_mark,
                min_idx,
                max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
        } else {
            Self::sort_leaf_u64_fallback(
                arena,
                slice,
                &mut leaf[..len],
                min_mark,
                max_mark,
                min_idx,
                max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    fn merge_2way_u64_exact(x: &[(u64, u32)], y: &[(u64, u32)], out: &mut [u32]) {
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        while ix < nx && iy < ny {
            let (kx, vx) = x[ix];
            let (ky, vy) = y[iy];
            let take_x = kx <= ky;
            out[w] = if take_x { vx } else { vy };
            w += 1;
            ix += usize::from(take_x);
            iy += usize::from(!take_x);
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline]
    fn merge_2way_same_mark_index(
        arena: &[MarkPairNode],
        x: &[(u64, u32)],
        y: &[(u64, u32)],
        out: &mut [u32],
    ) {
        let max_node = arena.len().saturating_sub(1);
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        if ix < nx && iy < ny {
            let mut xx = arena[(x[0].1 as usize).min(max_node)].index;
            let mut xy = arena[(y[0].1 as usize).min(max_node)].index;
            loop {
                if xx <= xy {
                    out[w] = x[ix].1;
                    w += 1;
                    ix += 1;
                    if ix == nx {
                        break;
                    }
                    xx = arena[(x[ix].1 as usize).min(max_node)].index;
                } else {
                    out[w] = y[iy].1;
                    w += 1;
                    iy += 1;
                    if iy == ny {
                        break;
                    }
                    xy = arena[(y[iy].1 as usize).min(max_node)].index;
                }
            }
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline(never)]
    fn merge_2way_u64_tiebreak(
        arena: &[MarkPairNode],
        x: &[(u64, u32)],
        y: &[(u64, u32)],
        out: &mut [u32],
    ) {
        let max_node = arena.len().saturating_sub(1);
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        while ix < nx && iy < ny {
            let (kx, vx) = x[ix];
            let (ky, vy) = y[iy];
            if kx < ky {
                out[w] = vx;
                ix += 1;
                w += 1;
            } else if kx > ky {
                out[w] = vy;
                iy += 1;
                w += 1;
            } else {
                let mut ex = ix + 1;
                while ex < nx && x[ex].0 == kx {
                    ex += 1;
                }
                let mut ey = iy + 1;
                while ey < ny && y[ey].0 == kx {
                    ey += 1;
                }
                let m0 = arena[(vx as usize).min(max_node)].mark;
                if arena[(x[ex - 1].1 as usize).min(max_node)].mark == m0
                    && arena[(vy as usize).min(max_node)].mark == m0
                    && arena[(y[ey - 1].1 as usize).min(max_node)].mark == m0
                {
                    let count = (ex - ix) + (ey - iy);
                    Self::merge_2way_same_mark_index(
                        arena,
                        &x[ix..ex],
                        &y[iy..ey],
                        &mut out[w..w + count],
                    );
                    w += count;
                } else {
                    let mut jx = ix;
                    let mut jy = iy;
                    let mut nx_node = &arena[(x[jx].1 as usize).min(max_node)];
                    let mut ny_node = &arena[(y[jy].1 as usize).min(max_node)];
                    let mut fx = (nx_node.mark, nx_node.index);
                    let mut fy = (ny_node.mark, ny_node.index);
                    loop {
                        if fx <= fy {
                            out[w] = x[jx].1;
                            w += 1;
                            jx += 1;
                            if jx == ex {
                                break;
                            }
                            nx_node = &arena[(x[jx].1 as usize).min(max_node)];
                            fx = (nx_node.mark, nx_node.index);
                        } else {
                            out[w] = y[jy].1;
                            w += 1;
                            jy += 1;
                            if jy == ey {
                                break;
                            }
                            ny_node = &arena[(y[jy].1 as usize).min(max_node)];
                            fy = (ny_node.mark, ny_node.index);
                        }
                    }
                    while jx < ex {
                        out[w] = x[jx].1;
                        jx += 1;
                        w += 1;
                    }
                    while jy < ey {
                        out[w] = y[jy].1;
                        jy += 1;
                        w += 1;
                    }
                }
                ix = ex;
                iy = ey;
            }
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_medium_chunk_index(
        arena: &[MarkPairNode],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = dst.len();
        let mut s = 0_usize;
        while s < len {
            let k = dst[s].0;
            let mut e = s + 1;
            while e < len && dst[e].0 == k {
                e += 1;
            }
            let grp_len = e - s;
            if grp_len == 2 {
                let i0 = dst[s].1;
                let i1 = dst[s + 1].1;
                if arena[(i0 as usize).min(max_node)].index
                    > arena[(i1 as usize).min(max_node)].index
                {
                    dst.swap(s, s + 1);
                }
            } else if grp_len > 2 && grp_len <= 512 {
                if idx_span <= u64::MAX as u128 && tmp.len() >= grp_len {
                    for j in 0..grp_len {
                        let idx = dst[s + j].1;
                        let x = (arena[(idx as usize).min(max_node)].index - min_idx) as u64;
                        tmp[j] = (x, idx);
                    }
                    tmp[..grp_len].sort_unstable_by_key(|&(x, _)| x);
                    for j in 0..grp_len {
                        dst[s + j].1 = tmp[j].1;
                    }
                } else {
                    dst[s..e].sort_unstable_by(|a, b| {
                        arena[(a.1 as usize).min(max_node)]
                            .index
                            .cmp(&arena[(b.1 as usize).min(max_node)].index)
                    });
                }
            } else if grp_len > 512 {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    &mut dst[s..e],
                    tmp,
                    radix_hist,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                for item in &mut dst[s..e] {
                    item.0 = k;
                }
            }
            s = e;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tie_break_medium_chunk_full(
        arena: &[MarkPairNode],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        shift64: u32,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = dst.len();
        let mut s = 0_usize;
        while s < len {
            let k = dst[s].0;
            let mut e = s + 1;
            while e < len && dst[e].0 == k {
                e += 1;
            }
            let grp_len = e - s;
            if grp_len == 2 {
                let na = &arena[(dst[s].1 as usize).min(max_node)];
                let nb = &arena[(dst[s + 1].1 as usize).min(max_node)];
                if (na.mark, na.index) > (nb.mark, nb.index) {
                    dst.swap(s, s + 1);
                }
            } else if grp_len > 2 && grp_len <= 512 {
                let first_mark = arena[(dst[s].1 as usize).min(max_node)].mark;
                let all_eq_mark = dst[s + 1..e]
                    .iter()
                    .all(|&(_, idx)| arena[(idx as usize).min(max_node)].mark == first_mark);
                if all_eq_mark {
                    if !mark_only {
                        if idx_span <= u64::MAX as u128 && tmp.len() >= grp_len {
                            for j in 0..grp_len {
                                let idx = dst[s + j].1;
                                let x =
                                    (arena[(idx as usize).min(max_node)].index - min_idx) as u64;
                                tmp[j] = (x, idx);
                            }
                            tmp[..grp_len].sort_unstable_by_key(|&(x, _)| x);
                            for j in 0..grp_len {
                                dst[s + j].1 = tmp[j].1;
                            }
                        } else {
                            dst[s..e].sort_unstable_by(|a, b| {
                                arena[(a.1 as usize).min(max_node)]
                                    .index
                                    .cmp(&arena[(b.1 as usize).min(max_node)].index)
                            });
                        }
                    }
                } else if shift64 > 0 && shift64 <= 64 && tmp.len() >= grp_len {
                    let low_mask_u64: u64 = if shift64 == 64 {
                        u64::MAX
                    } else {
                        (1_u64 << shift64) - 1
                    };
                    for j in 0..grp_len {
                        let idx = dst[s + j].1;
                        let lo = ((arena[(idx as usize).min(max_node)].mark - min_mark) as u64)
                            & low_mask_u64;
                        tmp[j] = (lo, idx);
                    }
                    tmp[..grp_len].sort_unstable_by_key(|&(lo, _)| lo);
                    if !mark_only {
                        Self::tie_break_leaf_u64_index(
                            arena,
                            &mut tmp[..grp_len],
                            &mut [],
                            radix_hist,
                            min_idx,
                            idx_span,
                            0,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                    }
                    for j in 0..grp_len {
                        dst[s + j].1 = tmp[j].1;
                    }
                } else {
                    dst[s..e].sort_unstable_by(|a, b| {
                        let na = &arena[(a.1 as usize).min(max_node)];
                        let nb = &arena[(b.1 as usize).min(max_node)];
                        (na.mark, na.index).cmp(&(nb.mark, nb.index))
                    });
                }
            } else if grp_len > 512 {
                Self::tie_break_leaf_u64_full(
                    arena,
                    &mut dst[s..e],
                    tmp,
                    radix_hist,
                    min_mark,
                    mark_span,
                    shift64,
                    mark_only,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                for item in &mut dst[s..e] {
                    item.0 = k;
                }
            }
            s = e;
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sort_medium_3way_chunk_exact(
        arena: &[MarkPairNode],
        src_indices: &[u32],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        shift: u32,
        mut key_of: impl FnMut(&MarkPairNode) -> u64,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (d_slot, &idx) in dst.iter_mut().zip(src_indices.iter()) {
            let k = key_of(&arena[(idx as usize).min(max_node)]);
            *d_slot = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst,
            tmp,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            dst.copy_from_slice(tmp);
        }
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                dst,
                tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sort_medium_3way_chunk_wide_idx(
        arena: &[MarkPairNode],
        src_indices: &[u32],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        shift64: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (d_slot, &idx) in dst.iter_mut().zip(src_indices.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift64) as u64;
            *d_slot = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst,
            tmp,
            radix_hist,
            or_keys,
            32,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            dst.copy_from_slice(tmp);
        }
        if !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                dst,
                tmp,
                radix_hist,
                32,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if shift64 > 0 && dst.windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_index(
                arena,
                dst,
                tmp,
                radix_hist,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn sort_medium_3way_chunk_wide_mark(
        arena: &[MarkPairNode],
        src_indices: &[u32],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        shift64: u32,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (d_slot, &idx) in dst.iter_mut().zip(src_indices.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift64) as u64;
            *d_slot = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst,
            tmp,
            radix_hist,
            or_keys,
            32,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            dst.copy_from_slice(tmp);
        }
        if !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                dst,
                tmp,
                radix_hist,
                32,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if shift64 == 0 {
            if !mark_only && dst.windows(2).any(|w| w[0].0 == w[1].0) {
                Self::tie_break_medium_chunk_index(
                    arena,
                    dst,
                    tmp,
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
            }
        } else if dst.windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_full(
                arena,
                dst,
                tmp,
                radix_hist,
                min_mark,
                mark_span,
                shift64,
                mark_only,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    fn sort_medium_3way_single_idx(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift = (64 - (idx_span as u64).leading_zeros()).saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| (node.index - min_idx) as u64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| (node.index - min_idx) as u64,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    fn sort_medium_3way_single_mark(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        mark_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift = (64 - (mark_span as u64).leading_zeros()).saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| (node.mark - min_mark) as u64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| (node.mark - min_mark) as u64,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    fn sort_medium_3way_packed_u64(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        bounds: &(u128, u128, u128, u128, bool),
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let &(min_mark, max_mark, min_idx, max_idx, _) = bounds;
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let mark_bits = 128 - mark_span.leading_zeros();
        let idx_bits = 128 - idx_span.leading_zeros();
        let rem_bits = 64 - mark_bits;
        let (mark_shift, idx_shift) = if idx_bits <= rem_bits {
            (idx_bits, 0)
        } else {
            (rem_bits, idx_bits - rem_bits)
        };
        let packed_bits = mark_bits + idx_bits.min(rem_bits);
        let shift = packed_bits.saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| {
                (((node.mark - min_mark) as u64) << mark_shift)
                    | (((node.index - min_idx) >> idx_shift) as u64)
            },
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if idx_shift > 0 && leaf[..m0].windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_index(
                arena,
                &mut leaf[..m0],
                &mut leaf_tmp[..m0],
                radix_hist,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| {
                    (((node.mark - min_mark) as u64) << mark_shift)
                        | (((node.index - min_idx) >> idx_shift) as u64)
                },
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            if idx_shift > 0 && c1_dst.windows(2).any(|w| w[0].0 == w[1].0) {
                Self::tie_break_medium_chunk_index(
                    arena,
                    c1_dst,
                    &mut c1_rest[..m1],
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        if idx_shift == 0 {
            Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
        } else {
            Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
        }
    }

    #[inline(never)]
    fn sort_medium_3way_wide_idx(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift64 = (128 - idx_span.leading_zeros()).saturating_sub(64);
        Self::sort_medium_3way_chunk_wide_idx(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            min_idx,
            idx_span,
            shift64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_wide_idx(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                min_idx,
                idx_span,
                shift64,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    fn sort_medium_3way_partition_piece(
        arena: &[MarkPairNode],
        piece: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        known_bounds: Option<(u128, u128, u128, u128, bool)>,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = piece.len();
        if len <= 1 {
            return;
        }
        if len <= 64 {
            Self::sort_small_mark_pairs_slice(arena, piece);
            return;
        }
        let (min_m, max_m, min_i, max_i, all_eq) = if let Some(b) = known_bounds {
            b
        } else {
            let max_node = arena.len().saturating_sub(1);
            let first = &arena[(piece[0] as usize).min(max_node)];
            let (mut mm, mut xm, mut mi, mut xi) =
                (first.mark, first.mark, first.index, first.index);
            let mut eq = first.mark == first.index;
            for &idx in &piece[1..] {
                let node = &arena[(idx as usize).min(max_node)];
                mm = mm.min(node.mark);
                xm = xm.max(node.mark);
                mi = mi.min(node.index);
                xi = xi.max(node.index);
                eq &= node.mark == node.index;
            }
            (mm, xm, mi, xi, eq)
        };
        if min_m == max_m && min_i == max_i {
            return;
        }
        if len <= SAMPLE_SORT_LEAF_U64_CAP {
            Self::sort_leaf_u64_with_tmp(
                arena,
                piece,
                &mut scratch.leaf_u64,
                &mut scratch.leaf_u64_tmp,
                &mut scratch.radix_hist,
                min_m,
                max_m,
                min_i,
                max_i,
                all_eq,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        } else if ((max_m - min_m) >> 63) == 0 {
            Self::sort_medium_3way_leaf(
                arena,
                piece,
                scratch,
                &(min_m, max_m, min_i, max_i, all_eq),
                #[cfg(test)]
                stats,
            );
        } else {
            Self::sort_small_mark_pairs_slice(arena, piece);
        }
    }

    #[inline(never)]
    fn try_sort_medium_3way_outlier_split(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let n = sub.len();
        if n <= 64 {
            return false;
        }
        let max_node = arena.len().saturating_sub(1);
        let step = n / 10;
        let mut samples = [0_u128; 9];
        for (k, slot) in samples.iter_mut().enumerate() {
            let idx = sub[(k + 1) * step];
            *slot = arena[(idx as usize).min(max_node)].mark;
        }
        for i in 1..9 {
            let key = samples[i];
            let mut j = i;
            while j > 0 && samples[j - 1] > key {
                samples[j] = samples[j - 1];
                j -= 1;
            }
            samples[j] = key;
        }
        if samples[7] - samples[1] > (1_u128 << 62) {
            return false;
        }

        let pivot = samples[4];
        let lo_bound = pivot.saturating_sub(1_u128 << 62);
        let hi_bound = pivot.saturating_add((1_u128 << 62) - 1);
        if n > SAMPLE_SORT_LEAF_U64_CAP + 64 && samples[0] < samples[8] {
            // For n in 8,257..=12,288 with clustered body, split in ONE pass into:
            //   [..lt]       < lo_bound
            //   [lt..l_cnt]  in lo_bound..=pivot (span <= 2^62, fits <= 8,192)
            //   [l_cnt..gt]  in pivot+1..=hi_bound (span <= 2^62, fits <= 8,192)
            //   [gt..]       > hi_bound
            // so both body halves use fast single-u64 radix leaves with zero wide_mark tie-break.
            let mut lt = 0_usize;
            let mut l_cnt = 0_usize;
            let mut i = 0_usize;
            let mut gt = n;
            let mut l_min_m = u128::MAX;
            let mut l_max_m = 0_u128;
            let mut l_min_i = u128::MAX;
            let mut l_max_i = 0_u128;
            let mut l_eq = true;
            let mut r_min_m = u128::MAX;
            let mut r_max_m = 0_u128;
            let mut r_min_i = u128::MAX;
            let mut r_max_i = 0_u128;
            let mut r_eq = true;
            while i < gt {
                let idx = sub[i];
                let node = &arena[(idx as usize).min(max_node)];
                let m = node.mark;
                if m > hi_bound {
                    gt -= 1;
                    sub.swap(i, gt);
                } else if m <= pivot {
                    sub.swap(i, l_cnt);
                    if m < lo_bound {
                        sub.swap(l_cnt, lt);
                        lt += 1;
                    } else {
                        l_min_m = l_min_m.min(m);
                        l_max_m = l_max_m.max(m);
                        l_min_i = l_min_i.min(node.index);
                        l_max_i = l_max_i.max(node.index);
                        l_eq &= m == node.index;
                    }
                    l_cnt += 1;
                    i += 1;
                } else {
                    r_min_m = r_min_m.min(m);
                    r_max_m = r_max_m.max(m);
                    r_min_i = r_min_i.min(node.index);
                    r_max_i = r_max_i.max(node.index);
                    r_eq &= m == node.index;
                    i += 1;
                }
            }
            let left_body = l_cnt - lt;
            let right_body = gt - l_cnt;
            if left_body > 0
                && right_body > 0
                && left_body <= SAMPLE_SORT_LEAF_U64_CAP
                && right_body <= SAMPLE_SORT_LEAF_U64_CAP
            {
                if lt > 1 {
                    Self::sort_medium_3way_partition_piece(
                        arena,
                        &mut sub[..lt],
                        scratch,
                        None,
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                }
                if left_body > 1 {
                    Self::sort_medium_3way_partition_piece(
                        arena,
                        &mut sub[lt..l_cnt],
                        scratch,
                        Some((l_min_m, l_max_m, l_min_i, l_max_i, l_eq)),
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                }
                if right_body > 1 {
                    Self::sort_medium_3way_partition_piece(
                        arena,
                        &mut sub[l_cnt..gt],
                        scratch,
                        Some((r_min_m, r_max_m, r_min_i, r_max_i, r_eq)),
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                }
                if n - gt > 1 {
                    Self::sort_medium_3way_partition_piece(
                        arena,
                        &mut sub[gt..],
                        scratch,
                        None,
                        #[cfg(test)]
                        stats,
                    );
                }
                return true;
            }
            if lt == 0 && gt == n && (l_cnt == 0 || l_cnt == n) {
                return false;
            }
        }

        let mut lt = 0_usize;
        let mut i = 0_usize;
        let mut gt = n;
        let mut mid_min_m = u128::MAX;
        let mut mid_max_m = 0_u128;
        let mut mid_min_i = u128::MAX;
        let mut mid_max_i = 0_u128;
        let mut mid_all_eq = true;
        while i < gt {
            let node = &arena[(sub[i] as usize).min(max_node)];
            let m = node.mark;
            if m < lo_bound {
                sub.swap(i, lt);
                lt += 1;
                i += 1;
            } else if m > hi_bound {
                gt -= 1;
                sub.swap(i, gt);
            } else {
                mid_min_m = mid_min_m.min(m);
                mid_max_m = mid_max_m.max(m);
                mid_min_i = mid_min_i.min(node.index);
                mid_max_i = mid_max_i.max(node.index);
                mid_all_eq &= m == node.index;
                i += 1;
            }
        }

        if lt > 1 {
            Self::sort_medium_3way_partition_piece(
                arena,
                &mut sub[..lt],
                scratch,
                None,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        let mid_len = gt - lt;
        if mid_len > 1 {
            Self::sort_medium_3way_partition_piece(
                arena,
                &mut sub[lt..gt],
                scratch,
                Some((mid_min_m, mid_max_m, mid_min_i, mid_max_i, mid_all_eq)),
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if n - gt > 1 {
            Self::sort_medium_3way_partition_piece(
                arena,
                &mut sub[gt..],
                scratch,
                None,
                #[cfg(test)]
                stats,
            );
        }
        true
    }

    #[inline(never)]
    fn sort_medium_3way_wide_mark(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        bounds: &(u128, u128, u128, u128, bool),
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let &(min_mark, max_mark, min_idx, max_idx, all_index_eq_mark) = bounds;
        let mark_span = max_mark - min_mark;
        if mark_span > u64::MAX as u128
            && Self::try_sort_medium_3way_outlier_split(
                arena,
                sub,
                scratch,
                #[cfg(test)]
                stats.as_deref_mut(),
            )
        {
            return;
        }
        let idx_span = max_idx - min_idx;
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let mark_only = idx_span == 0 || all_index_eq_mark;
        let shift64 = (128 - mark_span.leading_zeros()).saturating_sub(64);
        Self::sort_medium_3way_chunk_wide_mark(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            min_mark,
            mark_span,
            shift64,
            mark_only,
            min_idx,
            idx_span,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_wide_mark(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                min_mark,
                mark_span,
                shift64,
                mark_only,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    fn sort_medium_3way_leaf(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        bounds: &(u128, u128, u128, u128, bool),
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let &(min_mark, max_mark, min_idx, max_idx, all_index_eq_mark) = bounds;
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        if mark_span == 0 && idx_span <= u64::MAX as u128 {
            Self::sort_medium_3way_single_idx(
                arena,
                sub,
                scratch,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        } else if (idx_span == 0 || all_index_eq_mark) && mark_span <= u64::MAX as u128 {
            Self::sort_medium_3way_single_mark(
                arena,
                sub,
                scratch,
                min_mark,
                mark_span,
                #[cfg(test)]
                stats,
            );
        } else if mark_span > 0 && !all_index_eq_mark && idx_span > 0 && (mark_span >> 63) == 0 {
            Self::sort_medium_3way_packed_u64(
                arena,
                sub,
                scratch,
                bounds,
                #[cfg(test)]
                stats,
            );
        } else if mark_span == 0 {
            Self::sort_medium_3way_wide_idx(
                arena,
                sub,
                scratch,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        } else {
            Self::sort_medium_3way_wide_mark(
                arena,
                sub,
                scratch,
                bounds,
                #[cfg(test)]
                stats,
            );
        }
    }

    fn build_eytzinger_pow2_with<K: Copy>(
        sorted: &[(u128, u128)],
        eytz: &mut [K],
        h: u32,
        sentinel: K,
        mut key_of: impl FnMut((u128, u128)) -> K,
    ) {
        let buckets = 1_usize << h;
        debug_assert!(sorted.len() < buckets);
        debug_assert!(eytz.len() >= buckets);
        for (p, dst) in eytz.iter_mut().enumerate().take(buckets).skip(1) {
            let lvl = p.ilog2();
            let d = (h - 1) - lvl;
            let pos = p - (1_usize << lvl);
            let idx = ((2 * pos + 1) << d) - 1;
            *dst = if idx < sorted.len() {
                key_of(sorted[idx])
            } else {
                sentinel
            };
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn eytzinger_classify_pow2<K: PartialOrd + Copy>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz: &[K],
        counts: &mut [u32],
        heads_16: &mut [u32],
        h: u32,
        key_of: impl FnMut(&MarkPairNode) -> K,
    ) {
        match h {
            1 => Self::eytzinger_classify_core::<_, 1>(arena, sub, eytz, counts, heads_16, key_of),
            2 => Self::eytzinger_classify_core::<_, 2>(arena, sub, eytz, counts, heads_16, key_of),
            3 => Self::eytzinger_classify_core::<_, 3>(arena, sub, eytz, counts, heads_16, key_of),
            4 => Self::eytzinger_classify_core::<_, 4>(arena, sub, eytz, counts, heads_16, key_of),
            5 => Self::eytzinger_classify_core::<_, 5>(arena, sub, eytz, counts, heads_16, key_of),
            6 => Self::eytzinger_classify_core::<_, 6>(arena, sub, eytz, counts, heads_16, key_of),
            7 => Self::eytzinger_classify_core::<_, 7>(arena, sub, eytz, counts, heads_16, key_of),
            _ => Self::eytzinger_classify_core::<_, 8>(arena, sub, eytz, counts, heads_16, key_of),
        }
    }

    #[inline(never)]
    fn eytzinger_classify_core<K: PartialOrd + Copy, const STEPS: u32>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz: &[K],
        counts: &mut [u32],
        heads_16: &mut [u32],
        mut key_of: impl FnMut(&MarkPairNode) -> K,
    ) {
        let buckets = 1_usize << STEPS;
        let mask = buckets - 1;
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let key = key_of(node);
            let mut i = 1_usize;
            let mut step = 0_u32;
            while step < STEPS {
                i = (i << 1) + usize::from(key >= eytz[i & mask]);
                step += 1;
            }
            let b = (i - buckets) & mask;
            let c = counts[b];
            counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = heads_16[lane];
            heads_16[lane] = idx;
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn eytzinger_classify_u128_u64_pow2(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz_pair: &[(u128, u128)],
        base_i: u128,
        counts: &mut [u32],
        heads_16: &mut [u32],
        h: u32,
    ) {
        match h {
            1 => Self::eytzinger_classify_u128_u64_core::<1>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            2 => Self::eytzinger_classify_u128_u64_core::<2>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            3 => Self::eytzinger_classify_u128_u64_core::<3>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            4 => Self::eytzinger_classify_u128_u64_core::<4>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            5 => Self::eytzinger_classify_u128_u64_core::<5>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            6 => Self::eytzinger_classify_u128_u64_core::<6>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            7 => Self::eytzinger_classify_u128_u64_core::<7>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            _ => Self::eytzinger_classify_u128_u64_core::<8>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
        }
    }

    #[inline(never)]
    fn eytzinger_classify_u128_u64_core<const STEPS: u32>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz_pair: &[(u128, u128)],
        base_i: u128,
        counts: &mut [u32],
        heads_16: &mut [u32],
    ) {
        let buckets = 1_usize << STEPS;
        let mask = buckets - 1;
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let m = node.mark;
            let x = (node.index - base_i) as u64;
            let mut i = 1_usize;
            let mut step = 0_u32;
            while step < STEPS {
                let (sm, si) = eytz_pair[i & mask];
                let ge = (m > sm) | ((m == sm) & (x >= si as u64));
                i = (i << 1) + usize::from(ge);
                step += 1;
            }
            let b = (i - buckets) & mask;
            let c = counts[b];
            counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = heads_16[lane];
            heads_16[lane] = idx;
        }
    }

    #[inline]
    fn drain_lanes_into_slice(arena: &[MarkPairNode], lanes: &[u32], cnt: usize, out: &mut [u32]) {
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut w = 0_usize;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            for k in 0..16 {
                nexts[k] = arena[c[k] as usize].avl_left;
            }
            out[w..w + 16].copy_from_slice(&c);
            w += 16;
            c = nexts;
        }
        if rem > 0 {
            out[w..w + rem].copy_from_slice(&c[..rem]);
        }
    }

    #[inline(never)]
    fn radix_top_byte_dominant_check(src: &[(u64, u32)], eff_shift: u32, passes: usize) -> bool {
        let len = src.len();
        let top_shift = eff_shift + ((passes as u32) - 1) * 8;
        let t0 = (src[0].0 >> top_shift) & 255;
        let t1 = (src[len >> 1].0 >> top_shift) & 255;
        let t2 = (src[len - 1].0 >> top_shift) & 255;
        let cand_top = if t0 == t1 || t0 == t2 {
            Some(t0)
        } else if t1 == t2 {
            Some(t1)
        } else {
            None
        };
        if let Some(cand) = cand_top {
            let step = (len >> 5).max(1);
            let mut same = 0_usize;
            let mut idx = 0_usize;
            let mut probes = 0_usize;
            while idx < len && probes < 32 {
                if ((src[idx].0 >> top_shift) & 255) == cand {
                    same += 1;
                }
                idx += step;
                probes += 1;
            }
            if same + 2 >= probes {
                let mut exact_same = 0_usize;
                for &(k, _) in src.iter() {
                    if ((k >> top_shift) & 255) == cand {
                        exact_same += 1;
                    }
                }
                if exact_same >= len - (len >> 4) {
                    return true;
                }
            }
        }
        false
    }

    #[inline(never)]
    fn radix_sort_u64_pair_slice_shifted(
        src: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        or_keys: u64,
        base_shift: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> (bool, bool) {
        let len = src.len();
        if base_shift >= 64 {
            return (true, false);
        }
        let shifted_or = or_keys >> base_shift;
        if len <= 1 || shifted_or == 0 {
            return (true, false);
        }
        if len <= 64 {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        let tz = shifted_or.trailing_zeros();
        let eff_shift = base_shift + tz;
        let eff_or = shifted_or >> tz;
        let active_bits = 64 - eff_or.leading_zeros();
        let passes = ((active_bits + 7) >> 3) as usize;
        if passes >= 6
            || (passes >= 3 && len <= 256)
            || (passes >= 4 && len <= 512)
            || (passes >= 5 && len <= 512)
        {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        if passes >= 2 && Self::radix_top_byte_dominant_check(src, eff_shift, passes) {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        hist[..(passes * 256)].fill(0);
        for &(k, _) in src.iter() {
            for p in 0..passes {
                let b = ((k >> (eff_shift + (p as u32) * 8)) & 255) as usize;
                hist[p * 256 + b] += 1;
            }
        }
        let mut active_passes = 0_usize;
        let mut first_active = None;
        for p in 0..passes {
            if ((eff_or >> (p * 8)) & 255) != 0 {
                let h = &hist[(p * 256)..((p + 1) * 256)];
                let first_b = ((src[0].0 >> (eff_shift + (p as u32) * 8)) & 255) as usize;
                if usize::from(h[first_b]) != len {
                    if first_active.is_none() {
                        first_active = Some(p);
                    }
                    active_passes += 1;
                }
            }
        }
        if active_passes >= 2 {
            let sparse_first = first_active.is_some_and(|p| {
                let h = &hist[(p * 256)..((p + 1) * 256)];
                let non_empty = h.iter().filter(|&&c| c != 0).count();
                non_empty < (len >> 5).min(192)
            });
            if sparse_first {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.sparse_first_hits += 1;
                }
                src.sort_unstable_by_key(|&(k, _)| k);
                return (true, true);
            }
        }
        let (hist_passes, offsets_scratch) = hist.split_at_mut(7 * 256);
        let offsets = &mut offsets_scratch[..256];
        let mut in_src = true;
        for p in 0..passes {
            let h = &hist_passes[(p * 256)..((p + 1) * 256)];
            let shift = eff_shift + (p as u32) * 8;
            let first_k = if in_src { src[0].0 } else { tmp[0].0 };
            let first_b = ((first_k >> shift) & 255) as usize;
            if usize::from(h[first_b]) == len {
                continue;
            }
            let mut acc = 0_u16;
            for b in 0..256 {
                offsets[b] = acc;
                acc += h[b];
            }
            if in_src {
                for &item in src.iter() {
                    let b = ((item.0 >> shift) & 255) as usize;
                    let pos = offsets[b] as usize;
                    offsets[b] += 1;
                    tmp[pos] = item;
                }
            } else {
                for &item in tmp.iter() {
                    let b = ((item.0 >> shift) & 255) as usize;
                    let pos = offsets[b] as usize;
                    offsets[b] += 1;
                    src[pos] = item;
                }
            }
            in_src = !in_src;
        }
        let low_bits_zero = base_shift == 0 || (or_keys & ((1_u64 << base_shift) - 1)) == 0;
        #[cfg(test)]
        if base_shift > 0
            && low_bits_zero
            && let Some(st) = stats
        {
            st.low_bits_zero_hits += 1;
        }
        (in_src, low_bits_zero)
    }

    fn radix_sort_u64_pair_slice_flag(
        src: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        or_keys: u64,
    ) -> bool {
        Self::radix_sort_u64_pair_slice_shifted(
            src,
            tmp,
            hist,
            or_keys,
            0,
            #[cfg(test)]
            None,
        )
        .0
    }

    fn tie_break_leaf_u64_in_register(
        slice: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        shift: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        if shift == 0 || shift >= 64 || slice.len() <= 1 {
            return;
        }
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let hi = slice[s].0 >> shift;
            let mut e = s + 1;
            while e < len && (slice[e].0 >> shift) == hi {
                e += 1;
            }
            let grp_len = e - s;
            if grp_len == 2 {
                if slice[s].0 > slice[s + 1].0 {
                    slice.swap(s, s + 1);
                }
            } else if grp_len > 2 {
                if grp_len <= 512 || tmp.len() < grp_len || hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
                {
                    slice[s..e].sort_unstable_by_key(|&(k, _)| k);
                } else {
                    let first_k = slice[s].0;
                    let mut or_diff = 0_u64;
                    for &(k, _) in &slice[s + 1..e] {
                        or_diff |= k ^ first_k;
                    }
                    if or_diff != 0 {
                        let (in_src, _fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
                            &mut slice[s..e],
                            &mut tmp[..grp_len],
                            hist,
                            or_diff,
                            0,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                        if !in_src {
                            slice[s..e].copy_from_slice(&tmp[..grp_len]);
                        }
                    }
                }
            }
            s = e;
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn gather_16lanes_into_leaf(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        mut key_of: impl FnMut(&MarkPairNode) -> u64,
    ) -> u64 {
        let max_node = arena.len().saturating_sub(1);
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut w = 0_usize;
        let mut or_keys = 0_u64;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            let mut keys = [0_u64; 16];
            for k in 0..16 {
                let node = &arena[(c[k] as usize).min(max_node)];
                nexts[k] = node.avl_left;
                let key = key_of(node);
                keys[k] = key;
                or_keys |= key;
            }
            let dst = &mut slice[w..w + 16];
            for k in 0..16 {
                dst[k] = (keys[k], c[k]);
            }
            w += 16;
            c = nexts;
        }
        for &cur in &c[..rem] {
            let key = key_of(&arena[(cur as usize).min(max_node)]);
            or_keys |= key;
            slice[w] = (key, cur);
            w += 1;
        }
        debug_assert_eq!(w, cnt);
        or_keys
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_16lanes_wide_pair_packed(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        base_hi: u64,
        hi_shift: u32,
        min_idx: u128,
        idx_bits: u32,
    ) -> (u64, bool) {
        let max_node = arena.len().saturating_sub(1);
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut seen_mask = 0_u64;
        let mut seen_mark = [0_u128; 64];
        let mut mark_collision = false;
        let mut w = 0_usize;
        let mut or_keys = 0_u64;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            let mut keys = [0_u64; 16];
            for k in 0..16 {
                let node = &arena[(c[k] as usize).min(max_node)];
                nexts[k] = node.avl_left;
                let top_k = ((((node.mark >> 64) as u64) - base_hi) >> hi_shift).min(63);
                let slot = top_k as usize;
                let bit = 1_u64 << slot;
                if (seen_mask & bit) == 0 {
                    seen_mask |= bit;
                    seen_mark[slot] = node.mark;
                } else if seen_mark[slot] != node.mark {
                    mark_collision = true;
                }
                let key = (top_k << idx_bits) | ((node.index - min_idx) as u64);
                keys[k] = key;
                or_keys |= key;
            }
            let dst = &mut slice[w..w + 16];
            for k in 0..16 {
                dst[k] = (keys[k], c[k]);
            }
            w += 16;
            c = nexts;
        }
        for &cur in &c[..rem] {
            let node = &arena[(cur as usize).min(max_node)];
            let top_k = ((((node.mark >> 64) as u64) - base_hi) >> hi_shift).min(63);
            let slot = top_k as usize;
            let bit = 1_u64 << slot;
            if (seen_mask & bit) == 0 {
                seen_mask |= bit;
                seen_mark[slot] = node.mark;
            } else if seen_mark[slot] != node.mark {
                mark_collision = true;
            }
            let key = (top_k << idx_bits) | ((node.index - min_idx) as u64);
            or_keys |= key;
            slice[w] = (key, cur);
            w += 1;
        }
        debug_assert_eq!(w, cnt);
        (or_keys, mark_collision)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_single_u64<const BY_MARK: bool>(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        base: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            let raw = if BY_MARK { node.mark } else { node.index };
            (raw - base) as u64
        });
        let shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_wide_idx(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let shift = (128 - idx_span.leading_zeros()).saturating_sub(40);
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.index - min_idx) >> shift) as u64
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if shift > 0 && sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_leaf_u64_index(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_hi64_mark_only(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let base_hi = (min_mark >> 64) as u64;
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.mark >> 64) as u64) - base_hi
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            let tie_min = (min_mark >> 64) << 64;
            let tie_span = max_mark - tie_min;
            Self::tie_break_leaf_u64_full(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                tie_min,
                tie_span,
                64,
                true,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_packed_u8_u32(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        min_idx: u128,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64)
        });
        Self::radix_sort_u64_pair_slice_flag(slice, tmp_slice, radix_hist, or_keys)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_mark_u64_tie_idx(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            (node.mark - min_mark) as u64
        });
        let shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        Self::tie_break_leaf_u64_index(
            arena,
            sorted,
            scratch_tmp,
            radix_hist,
            min_idx,
            idx_span,
            0,
            #[cfg(test)]
            stats,
        );
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_hi64_pair(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let base_hi = (min_mark >> 64) as u64;
        let hi_span = ((max_mark >> 64) as u64).saturating_sub(base_hi);
        let hi_bits = 64 - hi_span.leading_zeros();
        let hi_shift = hi_bits.saturating_sub(6);
        let (packed_ok, or_keys) = if idx_span <= ((1_u128 << 56) - 1) {
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            let (packed_or, mark_collision) = Self::gather_16lanes_wide_pair_packed(
                arena, lanes, cnt, slice, base_hi, hi_shift, min_idx, idx_bits,
            );
            if !mark_collision {
                (true, packed_or)
            } else {
                let max_node = arena.len().saturating_sub(1);
                let mut mark_or = 0_u64;
                for slot in slice.iter_mut() {
                    let k = ((arena[(slot.1 as usize).min(max_node)].mark >> 64) as u64) - base_hi;
                    slot.0 = k;
                    mark_or |= k;
                }
                (false, mark_or)
            }
        } else {
            let mark_or = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
                ((node.mark >> 64) as u64) - base_hi
            });
            (false, mark_or)
        };
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if !packed_ok && sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            let tie_min = (min_mark >> 64) << 64;
            let tie_span = max_mark - tie_min;
            Self::tie_break_leaf_u64_full(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                tie_min,
                tie_span,
                64,
                false,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_shifted_mark(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let shift = (128 - mark_span.leading_zeros()).saturating_sub(40);
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.mark - min_mark) >> shift) as u64
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            if !mark_only && shift == 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    sorted,
                    scratch_tmp,
                    radix_hist,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            } else if shift > 0 {
                Self::tie_break_leaf_u64_full(
                    arena,
                    sorted,
                    scratch_tmp,
                    radix_hist,
                    min_mark,
                    mark_span,
                    shift,
                    mark_only,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gather_lanes_leaf_u64(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        out: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = out.len();
        if leaf.len() < len {
            leaf.resize(len, (0, 0));
        }
        if leaf_tmp.len() < len {
            leaf_tmp.resize(len, (0, 0));
        }
        let slice = &mut leaf[..len];
        let tmp_slice = &mut leaf_tmp[..len];
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;

        let in_src = if mark_span == 0 {
            if idx_span <= u64::MAX as u128 {
                Self::gather_lanes_leaf_single_u64::<false>(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_idx,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::gather_lanes_leaf_wide_idx(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            }
        } else if idx_span == 0 || all_index_eq_mark {
            if mark_span <= u64::MAX as u128 {
                Self::gather_lanes_leaf_single_u64::<true>(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    #[cfg(test)]
                    stats,
                )
            } else if (mark_span >> 96) != 0 {
                Self::gather_lanes_leaf_hi64_mark_only(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    max_mark,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::gather_lanes_leaf_shifted_mark(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    mark_span,
                    true,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            }
        } else if mark_span <= 255 && idx_span <= u32::MAX as u128 {
            Self::gather_lanes_leaf_packed_u8_u32(
                arena, lanes, cnt, slice, tmp_slice, radix_hist, min_mark, min_idx,
            )
        } else if mark_span <= u64::MAX as u128 {
            Self::gather_lanes_leaf_mark_u64_tie_idx(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else if (mark_span >> 96) != 0 {
            Self::gather_lanes_leaf_hi64_pair(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                max_mark,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else {
            Self::gather_lanes_leaf_shifted_mark(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                mark_span,
                false,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        };
        let final_slice: &[(u64, u32)] = if in_src { slice } else { tmp_slice };
        for (dst, &(_, idx)) in out.iter_mut().zip(final_slice.iter()) {
            *dst = idx;
        }
    }

    #[inline]
    fn sample_sort_mix64(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_sample_sort_bucket(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        can_push_pending: bool,
        b: usize,
        b_lo: usize,
        b_hi: usize,
        n: usize,
        lo_m: u128,
        hi_m: u128,
        b_min_idx: u128,
        b_max_idx: u128,
        next_depth: u8,
        max_depth: u8,
        range_retried: bool,
        range_force_msd: bool,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) -> Option<SampleSortPendingRange> {
        let len = b_hi - b_lo;
        let out = &mut buf[b_lo..b_hi];
        let lane_base = b << 4;

        if len == 1 {
            out[0] = scratch.heads_16[lane_base];
            return None;
        }
        if len == 2 {
            let i0 = scratch.heads_16[lane_base];
            let i1 = scratch.heads_16[lane_base + 1];
            let a = &arena[i0 as usize];
            let b_node = &arena[i1 as usize];
            if (a.mark, a.index) <= (b_node.mark, b_node.index) {
                out[0] = i0;
                out[1] = i1;
            } else {
                out[0] = i1;
                out[1] = i0;
            }
            return None;
        }
        if len <= 32 {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            Self::sort_small_mark_pairs_slice(arena, out);
            return None;
        }
        if lo_m == hi_m && b_min_idx == b_max_idx {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            return None;
        }
        if len <= SAMPLE_SORT_LEAF_U64_CAP {
            Self::gather_lanes_leaf_u64(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
                &mut scratch.leaf_u64,
                &mut scratch.leaf_u64_tmp,
                &mut scratch.radix_hist,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
            None
        } else {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            let skewed = len > (n >> 1);
            if (skewed && range_retried) || next_depth >= max_depth || !can_push_pending {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.guard_triggers += 1;
                    st.max_depth_seen = st.max_depth_seen.max(next_depth);
                }
                if !range_force_msd && next_depth < max_depth && can_push_pending {
                    Some(SampleSortPendingRange {
                        lo: b_lo,
                        hi: b_hi,
                        min_mark: lo_m,
                        max_mark: hi_m,
                        min_idx: b_min_idx,
                        max_idx: b_max_idx,
                        depth: next_depth,
                        retried: false,
                        force_msd: true,
                    })
                } else {
                    Self::sort_small_mark_pairs_slice(arena, out);
                    None
                }
            } else {
                Some(SampleSortPendingRange {
                    lo: b_lo,
                    hi: b_hi,
                    min_mark: lo_m,
                    max_mark: hi_m,
                    min_idx: b_min_idx,
                    max_idx: b_max_idx,
                    depth: next_depth,
                    retried: skewed,
                    force_msd: false,
                })
            }
        }
    }

    #[inline(never)]
    fn link_2way_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        split: usize,
        kway_avl: &mut StreamAvlBuilder,
    ) -> (u32, u32) {
        let d = buf.len();
        kway_avl.reset(d);
        let stack = &mut kway_avl.stack;
        let mut sp = kway_avl.sp;
        let mut cur_child = kway_avl.cur_child;
        let mut last_idx = kway_avl.last_idx;
        let mut i = 0_usize;
        let mut j = split;
        let mut n0 = buf[0];
        let mut k0 = {
            let a = &arena[n0 as usize];
            (a.mark, a.index)
        };
        let mut n1 = buf[split];
        let mut k1 = {
            let b = &arena[n1 as usize];
            (b.mark, b.index)
        };
        loop {
            if k0 <= k1 {
                StreamAvlBuilder::push_raw(
                    stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    n0,
                );
                i += 1;
                if i == split {
                    break;
                }
                n0 = buf[i];
                let a = &arena[n0 as usize];
                k0 = (a.mark, a.index);
            } else {
                StreamAvlBuilder::push_raw(
                    stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    n1,
                );
                j += 1;
                if j == d {
                    break;
                }
                n1 = buf[j];
                let b = &arena[n1 as usize];
                k1 = (b.mark, b.index);
            }
        }
        for &idx in &buf[i..split] {
            StreamAvlBuilder::push_raw(stack, &mut sp, &mut cur_child, &mut last_idx, arena, idx);
        }
        for &idx in &buf[j..d] {
            StreamAvlBuilder::push_raw(stack, &mut sp, &mut cur_child, &mut last_idx, arena, idx);
        }
        kway_avl.sp = sp;
        kway_avl.cur_child = cur_child;
        kway_avl.last_idx = last_idx;
        kway_avl.finish(arena)
    }

    #[inline(always)]
    fn kway_sift_down(heap: &mut [KWayHeapEntry], mut idx: usize) -> usize {
        let len = heap.len();
        let item = heap[idx];
        let item_key = (item.mark, item.index);
        let mut swaps = 0_usize;
        loop {
            let left = (idx << 1) + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let mut best = left;
            if right < len
                && (heap[right].mark, heap[right].index) < (heap[left].mark, heap[left].index)
            {
                best = right;
            }
            if (heap[best].mark, heap[best].index) >= item_key {
                break;
            }
            heap[idx] = heap[best];
            idx = best;
            swaps += 1;
        }
        heap[idx] = item;
        swaps
    }

    #[cfg(test)]
    #[inline(never)]
    fn link_kway_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
    ) -> (u32, u32) {
        let mut scratch = MaterializeSortScratch::default();
        match Self::try_link_kway_merge_into_avl(
            arena,
            buf,
            split_pos,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            false,
            false,
        ) {
            KWayMergeOutcome::Completed { root, top } => (root, top),
            KWayMergeOutcome::EarlyAbort | KWayMergeOutcome::SuffixAbort { .. } => {
                (EMPTY_NODE, EMPTY_NODE)
            }
        }
    }

    #[inline(never)]
    fn kway_compact_remaining_runs(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        next_top_pos: u32,
        top_end: u32,
        rem: usize,
    ) -> u128 {
        let mut sub_min_mark = u128::MAX;
        if next_top_pos < top_end {
            sub_min_mark = sub_min_mark.min(arena[buf[next_top_pos as usize] as usize].mark);
        }
        for entry in heap {
            sub_min_mark = sub_min_mark.min(entry.mark);
        }
        let mut rem_runs = [(0_u32, 0_u32); SAMPLE_SORT_KWAY_HEAP_CAP];
        let mut run_count = 0_usize;
        if next_top_pos < top_end {
            rem_runs[run_count] = (next_top_pos, top_end);
            run_count += 1;
        }
        for entry in heap {
            if entry.run_pos < entry.run_end {
                rem_runs[run_count] = (entry.run_pos, entry.run_end);
                run_count += 1;
            }
        }
        for i in 1..run_count {
            let key = rem_runs[i];
            let mut j = i;
            while j > 0 && rem_runs[j - 1].0 > key.0 {
                rem_runs[j] = rem_runs[j - 1];
                j -= 1;
            }
            rem_runs[j] = key;
        }
        let mut write_pos = 0_usize;
        for &(start_u32, end_u32) in &rem_runs[..run_count] {
            let start = start_u32 as usize;
            let end = end_u32 as usize;
            let len = end - start;
            if write_pos != start {
                buf.copy_within(start..end, write_pos);
            }
            write_pos += len;
        }
        debug_assert_eq!(write_pos, rem);
        sub_min_mark
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn kway_check_window_abort(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        top_pos: u32,
        top_end: u32,
        d: usize,
        emitted: usize,
        short_total: usize,
        window: usize,
        min_abort_rem: usize,
        window_sift_swaps: usize,
        window_run_switches: usize,
        is_sparse: bool,
    ) -> Option<KWayMergeOutcome> {
        if short_total <= 512 && emitted < 1_024 {
            return None;
        }
        let rem = d - emitted;
        let heap_len = heap.len();
        if heap_len < 3 || rem <= min_abort_rem {
            return None;
        }
        let active = heap_len + 1;
        // Burst-shaped inputs (<= 16 active runs remaining with <= 12.5% of d left) finish
        // faster via k-way merge than compact + sample-sort + re-push.
        if active <= 16 && rem <= (d >> 3) {
            return None;
        }
        let max_swaps = if window_run_switches.saturating_mul(8) <= window.saturating_mul(5)
            || (active <= 8 && rem.saturating_mul(3) <= d)
        {
            // Low/moderate measured top-run switching (<= 62.5% of emits) or <= 1/3 suffix
            // remaining with <= 8 active runs beats compaction + sample-sort, except when
            // > 16 dense active runs already accumulate heavy sift work across a transition window.
            if active > 16 && !is_sparse {
                window
            } else {
                (window * 5) >> 1
            }
        } else {
            let target_x16 = if active <= 10 {
                40_usize
            } else {
                40_usize
                    .saturating_sub((active - 10).saturating_mul(3))
                    .max(12)
            };
            // On sparse lines (mark_span > 4 * d), sample sort cannot use dense_shift_fast,
            // so low-k regular interleaved runs (active <= 10 with >= 96.875% run switching,
            // e.g. teeth_5_1..teeth_9_1) keep target_x16 across all d, while unpredictable
            // randruns_5..10 keep the d-ramped allowance so R24-07 aborts still fire.
            let allow_x16 = if is_sparse
                && active <= 10
                && window_run_switches.saturating_mul(32) >= window.saturating_mul(31)
            {
                target_x16
            } else if d <= 131_072 {
                6_usize
            } else if d >= 262_144 {
                target_x16
            } else {
                let num = (d - 131_072).saturating_mul(target_x16 - 6);
                6 + (num >> 17)
            };
            (window * allow_x16) >> 4
        };
        if window_sift_swaps < max_swaps {
            return None;
        }
        let mut max_rem_run = (top_end - (top_pos + 1)) as usize;
        for entry in heap {
            max_rem_run = max_rem_run.max((entry.run_end - entry.run_pos) as usize);
        }
        if max_rem_run * 3 <= rem.saturating_mul(2) {
            if emitted <= (d >> 3) {
                return Some(KWayMergeOutcome::EarlyAbort);
            }
            let sub_min_mark =
                Self::kway_compact_remaining_runs(arena, buf, heap, top_pos + 1, top_end, rem);
            return Some(KWayMergeOutcome::SuffixAbort { rem, sub_min_mark });
        }
        None
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn try_link_kway_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
        kway_avl: &mut StreamAvlBuilder,
        abort_enabled: bool,
        is_sparse: bool,
    ) -> KWayMergeOutcome {
        if abort_enabled {
            Self::try_link_kway_merge_into_avl_impl::<true>(
                arena, buf, split_pos, kway_heap, kway_avl, is_sparse,
            )
        } else {
            Self::try_link_kway_merge_into_avl_impl::<false>(
                arena, buf, split_pos, kway_heap, kway_avl, is_sparse,
            )
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn init_kway_merge_heap(
        arena: &[MarkPairNode],
        buf: &[u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
    ) -> (usize, usize, usize) {
        let d = buf.len();
        let k = split_pos.len() + 1;
        debug_assert!((3..=SAMPLE_SORT_KWAY_HEAP_CAP).contains(&k));
        if kway_heap.capacity() < SAMPLE_SORT_KWAY_HEAP_CAP {
            let _ =
                MaterializeSortScratch::try_reserve_exact_vec(kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP);
        }
        kway_heap.clear();
        let mut prev = 0_usize;
        let mut max1 = 0_usize;
        let mut max2 = 0_usize;
        for &end_u32 in split_pos {
            let end = end_u32 as usize;
            let run_len = end - prev;
            if run_len >= max1 {
                max2 = max1;
                max1 = run_len;
            } else if run_len > max2 {
                max2 = run_len;
            }
            let node_idx = buf[prev];
            let n = &arena[node_idx as usize];
            kway_heap.push(KWayHeapEntry {
                mark: n.mark,
                index: n.index,
                node_idx,
                run_pos: prev as u32,
                run_end: end_u32,
            });
            prev = end;
        }
        {
            let run_len = d - prev;
            if run_len >= max1 {
                max2 = max1;
                max1 = run_len;
            } else if run_len > max2 {
                max2 = run_len;
            }
            let node_idx = buf[prev];
            let n = &arena[node_idx as usize];
            kway_heap.push(KWayHeapEntry {
                mark: n.mark,
                index: n.index,
                node_idx,
                run_pos: prev as u32,
                run_end: d as u32,
            });
        }
        let short_total = d - max1 - max2;
        let window: usize = if d <= 4_096 {
            if k > 16 { 32 } else { 64 }
        } else if d <= 8_192 {
            128
        } else if d <= 32_768 {
            256
        } else {
            1_024
        };
        let min_abort_rem = (d >> 3).clamp(256, 8_192);

        let heap = &mut kway_heap[..k];
        for i in (0..(k >> 1)).rev() {
            let _ = Self::kway_sift_down(heap, i);
        }
        (short_total, window, min_abort_rem)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn kway_check_and_save_abort(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        top_pos: u32,
        top_end: u32,
        d: usize,
        emitted: usize,
        short_total: usize,
        window: usize,
        min_abort_rem: usize,
        window_sift_swaps: usize,
        window_run_switches: usize,
        is_sparse: bool,
        kway_avl: &mut StreamAvlBuilder,
        local_stack: &[StreamAvlFrame; 36],
        sp: usize,
        cur_child: u32,
        last_idx: u32,
    ) -> Option<KWayMergeOutcome> {
        let outcome = Self::kway_check_window_abort(
            arena,
            buf,
            heap,
            top_pos,
            top_end,
            d,
            emitted,
            short_total,
            window,
            min_abort_rem,
            window_sift_swaps,
            window_run_switches,
            is_sparse,
        )?;
        if matches!(outcome, KWayMergeOutcome::SuffixAbort { .. }) {
            kway_avl.stack = *local_stack;
            kway_avl.sp = sp;
            kway_avl.cur_child = cur_child;
            kway_avl.last_idx = last_idx;
        }
        Some(outcome)
    }

    #[inline(never)]
    fn try_link_kway_merge_into_avl_impl<const ABORT_ENABLED: bool>(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
        kway_avl: &mut StreamAvlBuilder,
        is_sparse: bool,
    ) -> KWayMergeOutcome {
        let d = buf.len();
        let k = split_pos.len() + 1;
        let (short_total, window, min_abort_rem) =
            Self::init_kway_merge_heap(arena, buf, split_pos, kway_heap);

        let heap = &mut kway_heap[..k];

        let first = heap[0];
        let mut heap_len = k - 1;
        heap[0] = heap[heap_len];
        let _ = Self::kway_sift_down(&mut heap[..heap_len], 0);

        let mut top_node = first.node_idx;
        let mut top_pos = first.run_pos;
        let mut top_end = first.run_end;
        let mut local_stack = [StreamAvlFrame {
            node_idx: EMPTY_NODE,
            right_n: 0,
            bf: 0,
        }; 36];
        let (mut sp, mut cur_child, mut last_idx) = StreamAvlBuilder::init_raw(d, &mut local_stack);
        let mut emitted = 0_usize;
        let mut window_rem = window;
        let mut window_sift_swaps = 0_usize;
        let mut window_run_switches = 0_usize;

        loop {
            StreamAvlBuilder::push_raw(
                &mut local_stack,
                &mut sp,
                &mut cur_child,
                &mut last_idx,
                arena,
                top_node,
            );
            if ABORT_ENABLED {
                window_rem -= 1;
                if window_rem == 0 {
                    emitted += window;
                    window_rem = window;
                    if let Some(outcome) = Self::kway_check_and_save_abort(
                        arena,
                        buf,
                        &heap[..heap_len],
                        top_pos,
                        top_end,
                        d,
                        emitted,
                        short_total,
                        window,
                        min_abort_rem,
                        window_sift_swaps,
                        window_run_switches,
                        is_sparse,
                        kway_avl,
                        &local_stack,
                        sp,
                        cur_child,
                        last_idx,
                    ) {
                        return outcome;
                    }
                    window_sift_swaps = 0;
                    window_run_switches = 0;
                }
            }
            top_pos += 1;
            if top_pos < top_end {
                let next_node = buf[top_pos as usize];
                let n = &arena[next_node as usize];
                let (nm, ni) = (n.mark, n.index);
                if heap_len == 0 || (nm, ni) <= (heap[0].mark, heap[0].index) {
                    top_node = next_node;
                    continue;
                }
                let old = heap[0];
                heap[0] = KWayHeapEntry {
                    mark: nm,
                    index: ni,
                    node_idx: next_node,
                    run_pos: top_pos,
                    run_end: top_end,
                };
                let swaps = Self::kway_sift_down(&mut heap[..heap_len], 0);
                if ABORT_ENABLED {
                    window_sift_swaps += swaps;
                    window_run_switches += 1;
                }
                top_node = old.node_idx;
                top_pos = old.run_pos;
                top_end = old.run_end;
            } else if heap_len > 0 {
                let next = heap[0];
                heap_len -= 1;
                if heap_len > 0 {
                    heap[0] = heap[heap_len];
                    let swaps = Self::kway_sift_down(&mut heap[..heap_len], 0);
                    if ABORT_ENABLED {
                        window_sift_swaps += swaps;
                    }
                }
                if ABORT_ENABLED {
                    window_run_switches += 1;
                }
                top_node = next.node_idx;
                top_pos = next.run_pos;
                top_end = next.run_end;
            } else {
                break;
            }
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        KWayMergeOutcome::Completed {
            root,
            top: last_idx,
        }
    }

    #[inline(never)]
    fn link_disjoint_runs_raw_loop(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        runs: &[DisjointRunDesc],
    ) -> (u32, u32) {
        let d = buf.len();
        let mut local_stack = [StreamAvlFrame {
            node_idx: EMPTY_NODE,
            right_n: 0,
            bf: 0,
        }; 36];
        let (mut sp, mut cur_child, mut last_idx) = StreamAvlBuilder::init_raw(d, &mut local_stack);
        for r in runs {
            for &node_idx in &buf[r.start as usize..r.end as usize] {
                StreamAvlBuilder::push_raw(
                    &mut local_stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    node_idx,
                );
            }
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, last_idx)
    }

    #[inline(never)]
    fn try_link_disjoint_runs_into_avl(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        split_pos: &[u32],
    ) -> Option<(u32, u32)> {
        let d = buf.len();
        let k = split_pos.len() + 1;
        debug_assert!((3..=65).contains(&k));
        let mut runs = [DisjointRunDesc { start: 0, end: 0 }; 65];
        let mut prev = 0_usize;
        let mut rev_disjoint = true;
        let mut prev_first = (0_u128, 0_u128);
        let mut prev_last = (0_u128, 0_u128);
        for r in 0..k {
            let end = if r + 1 < k { split_pos[r] as usize } else { d };
            let first_node = &arena[buf[prev] as usize];
            let last_node = &arena[buf[end - 1] as usize];
            let cur_first = (first_node.mark, first_node.index);
            let cur_last = (last_node.mark, last_node.index);
            if r > 0 {
                if (cur_first < prev_first && cur_last > prev_first)
                    || (prev_first < cur_first && prev_last > cur_first)
                {
                    return None;
                }
                rev_disjoint &= cur_last <= prev_first;
            }
            runs[r] = DisjointRunDesc {
                start: prev as u32,
                end: end as u32,
            };
            prev_first = cur_first;
            prev_last = cur_last;
            prev = end;
        }
        if rev_disjoint {
            runs[..k].reverse();
        } else {
            runs[..k].sort_unstable_by_key(|r| {
                let first = &arena[buf[r.start as usize] as usize];
                (first.mark, first.index)
            });
            for w in runs[..k].windows(2) {
                let prev_last = &arena[buf[w[0].end as usize - 1] as usize];
                let next_first = &arena[buf[w[1].start as usize] as usize];
                if (prev_last.mark, prev_last.index) > (next_first.mark, next_first.index) {
                    return None;
                }
            }
        }
        Some(Self::link_disjoint_runs_raw_loop(arena, buf, &runs[..k]))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_mark_pairs(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) {
        Self::sample_sort_mark_pairs_entry(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            #[cfg(test)]
            None,
        );
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_mark_pairs_with_stats(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> SampleSortTestStats {
        let mut stats = SampleSortTestStats::default();
        Self::sample_sort_mark_pairs_entry(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            Some(&mut stats),
        );
        stats
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_mark_pairs_entry(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let d = buf.len();
        if d <= 1 {
            return;
        }
        if d == 2 {
            Self::sort_2_mark_pairs_slice(arena, buf);
            return;
        }
        if d <= 64 {
            Self::sort_small_mark_pairs_slice(arena, buf);
            return;
        }
        if min_mark == max_mark && min_index == max_index {
            return;
        }
        if d <= SAMPLE_SORT_LEAF_U64_CAP {
            scratch.ensure_leaf_u64(d);
            Self::sort_leaf_u64_with_tmp(
                arena,
                buf,
                &mut scratch.leaf_u64,
                &mut scratch.leaf_u64_tmp,
                &mut scratch.radix_hist,
                min_mark,
                max_mark,
                min_index,
                max_index,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            return;
        }
        let mark_span = max_mark - min_mark;
        let dense_shift_fast = mark_span > 0
            && mark_span <= (d as u128).saturating_mul(4)
            && mark_span <= u64::MAX as u128;
        if d <= 12_288 && !dense_shift_fast {
            scratch.ensure_full_reserved();
            if scratch.leaf_u64.len() < SAMPLE_SORT_LEAF_U64_CAP {
                scratch.leaf_u64.resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
            }
            if scratch.leaf_u64_tmp.len() < SAMPLE_SORT_LEAF_U64_CAP {
                scratch
                    .leaf_u64_tmp
                    .resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
            }
            if scratch.radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
                scratch.radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
            }
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.medium_3way_leaf_hits += 1;
            }
            Self::sort_medium_3way_leaf(
                arena,
                buf,
                scratch,
                &(min_mark, max_mark, min_index, max_index, all_index_eq_mark),
                #[cfg(test)]
                stats,
            );
            return;
        }

        Self::sample_sort_mark_pairs_multibucket(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            #[cfg(test)]
            stats,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_dense_shift_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let span = range.max_mark - range.min_mark;
        let span_u64 = span as u64;
        let shift = (64 - span_u64.leading_zeros()).saturating_sub(8);
        let num_buckets = ((span_u64 >> shift) as usize) + 1;
        #[cfg(test)]
        if range.depth == 0
            && let Some(st) = stats.as_deref_mut()
            && st.first_pass_buckets == 0
        {
            st.first_pass_buckets = num_buckets;
        }
        let base = range.min_mark;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let sub = &mut buf[sub_lo..sub_hi];
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let b = (((node.mark - base) as u64) >> shift) as usize;
            let c = scratch.counts[b];
            scratch.counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = scratch.heads_16[lane];
            scratch.heads_16[lane] = idx;
        }

        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let lo_off = (b as u128) << shift;
            let hi_off = if shift == 0 {
                lo_off
            } else {
                lo_off | ((1_u128 << shift) - 1)
            };
            let lo_m = base + lo_off;
            let hi_m = base + hi_off.min(span);
            let (b_min_idx, b_max_idx) = if all_index_eq_mark {
                (lo_m, hi_m)
            } else {
                (range.min_idx, range.max_idx)
            };
            if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                range.retried,
                range.force_msd,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_msd_drain_skewed(
        arena: &[MarkPairNode],
        out: &mut [u32],
        lanes: &[u32],
        b_lo: usize,
        b_hi: usize,
        next_depth: u8,
        max_depth: u8,
        pending: &mut Vec<SampleSortPendingRange>,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = out.len();
        Self::drain_lanes_into_slice(arena, lanes, len, out);
        if next_depth < max_depth && pending.len() < SAMPLE_SORT_PENDING_CAP {
            let first = &arena[out[0] as usize];
            let (mut mm, mut xm, mut mi, mut xi) =
                (first.mark, first.mark, first.index, first.index);
            for &idx in out.iter().skip(1) {
                let node = &arena[idx as usize];
                mm = mm.min(node.mark);
                xm = xm.max(node.mark);
                mi = mi.min(node.index);
                xi = xi.max(node.index);
            }
            if mm != xm || mi != xi {
                pending.push(SampleSortPendingRange {
                    lo: b_lo,
                    hi: b_hi,
                    min_mark: mm,
                    max_mark: xm,
                    min_idx: mi,
                    max_idx: xi,
                    depth: next_depth,
                    retried: false,
                    force_msd: false,
                });
            }
        } else {
            #[cfg(test)]
            if let Some(st) = stats {
                st.guard_triggers += 1;
                st.max_depth_seen = st.max_depth_seen.max(next_depth);
            }
            Self::sort_small_mark_pairs_slice(arena, out);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_msd_shift_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let mark_span = range.max_mark - range.min_mark;
        let use_mark = mark_span > 0;
        let (base, span) = if use_mark {
            (range.min_mark, mark_span)
        } else {
            (range.min_idx, range.max_idx - range.min_idx)
        };
        if span == 0 {
            return;
        }
        let shift = (128 - span.leading_zeros()).saturating_sub(8);
        let num_buckets = ((span >> shift) as usize) + 1;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let sub = &mut buf[sub_lo..sub_hi];
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let val = if use_mark { node.mark } else { node.index };
            let b = ((val - base) >> shift) as usize;
            let c = scratch.counts[b];
            scratch.counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = scratch.heads_16[lane];
            scratch.heads_16[lane] = idx;
        }

        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let lo_off = (b as u128) << shift;
            let hi_off = if shift == 0 {
                lo_off
            } else {
                lo_off | ((1_u128 << shift) - 1)
            };
            let lo_val = base + lo_off;
            let hi_val = base + hi_off.min(span);
            let (lo_m, hi_m, b_min_idx, b_max_idx) = if use_mark {
                let (mi, xi) = if all_index_eq_mark {
                    (lo_val, hi_val)
                } else {
                    (range.min_idx, range.max_idx)
                };
                (lo_val, hi_val, mi, xi)
            } else {
                (range.min_mark, range.max_mark, lo_val, hi_val)
            };

            if len > SAMPLE_SORT_LEAF_U64_CAP && len > (n >> 1) {
                let lane_base = b << 4;
                Self::sample_sort_msd_drain_skewed(
                    arena,
                    &mut buf[b_lo..b_hi],
                    &scratch.heads_16[lane_base..lane_base + 16],
                    b_lo,
                    b_hi,
                    next_depth,
                    max_depth,
                    &mut scratch.pending,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            } else if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                false,
                true,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    const fn sample_sort_target_buckets(n: usize, _mark_span: u128, _idx_span: u128) -> usize {
        if n <= 12_288 {
            2
        } else if n <= 16_384 {
            4
        } else {
            let b = n.div_ceil(2_048).div_ceil(8).saturating_mul(8);
            if b < 8 {
                8
            } else if b > SAMPLE_SORT_BUCKETS {
                SAMPLE_SORT_BUCKETS
            } else {
                b
            }
        }
    }

    #[cfg(test)]
    #[inline(never)]
    fn sample_sort_choose_splitters(
        arena: &[MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        sub_lo: usize,
        range: &SampleSortPendingRange,
    ) -> usize {
        Self::sample_sort_choose_splitters_impl(
            arena,
            sub,
            scratch,
            sub_lo,
            range,
            range.min_idx != range.max_idx,
            None,
        )
    }

    #[inline(never)]
    fn sample_sort_choose_splitters_impl(
        arena: &[MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        sub_lo: usize,
        range: &SampleSortPendingRange,
        index_varies: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> usize {
        let n = sub.len();
        let target_buckets = Self::sample_sort_target_buckets(
            n,
            range.max_mark.saturating_sub(range.min_mark),
            range.max_idx.saturating_sub(range.min_idx),
        );
        let mut s = n.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
        scratch.samples.clear();
        let retry_salt = if range.retried {
            0x9E37_79B9_7F4A_7C15_u64
        } else {
            0
        };
        let seed: u64 = (n as u64)
            ^ (sub_lo as u64).rotate_left(17)
            ^ (range.depth as u64).rotate_left(33)
            ^ (range.min_mark as u64).rotate_left(7)
            ^ (range.max_mark as u64).rotate_left(41)
            ^ scratch.seed_counter.rotate_left(23)
            ^ scratch.seed_salt.rotate_left(13)
            ^ retry_salt;
        for i in 0..s {
            let pos = (((Self::sample_sort_mix64(seed.wrapping_add(i as u64)) as u128)
                * (n as u128))
                >> 64) as usize;
            let node = &arena[sub[pos] as usize];
            scratch.samples.push((node.mark, node.index));
        }
        scratch.samples.sort_unstable();

        let distinct_marks = if scratch.samples.is_empty() {
            0
        } else {
            1 + scratch
                .samples
                .windows(2)
                .filter(|w| w[0].0 < w[1].0)
                .count()
        };
        let mut effective_buckets = target_buckets;
        if index_varies && distinct_marks <= target_buckets && target_buckets < SAMPLE_SORT_BUCKETS
        {
            let mark_span = range.max_mark.saturating_sub(range.min_mark);
            let idx_span = range.max_idx.saturating_sub(range.min_idx);
            let mark_bits = if mark_span == 0 {
                0
            } else {
                128 - mark_span.leading_zeros()
            };
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            if mark_bits + idx_bits <= 64 {
                effective_buckets = n
                    .div_ceil(512)
                    .next_power_of_two()
                    .clamp(target_buckets, SAMPLE_SORT_BUCKETS);
            }
            let s2 = n.min(effective_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
            if s2 > s {
                for i in s..s2 {
                    let pos = (((Self::sample_sort_mix64(seed.wrapping_add(i as u64)) as u128)
                        * (n as u128))
                        >> 64) as usize;
                    let node = &arena[sub[pos] as usize];
                    scratch.samples.push((node.mark, node.index));
                }
                s = s2;
                scratch.samples.sort_unstable();
            }
        }

        scratch.sorted_splitters.clear();
        let nudge_mark_ties = index_varies
            && effective_buckets >= 4
            && distinct_marks >= effective_buckets + (effective_buckets >> 1);
        let max_nudge = (s / effective_buckets).max(1);
        for j in 1..effective_buckets {
            let orig_pos = (j * s) / effective_buckets;
            let mut pos = orig_pos;
            if nudge_mark_ties && let Some(&prev) = scratch.sorted_splitters.last() {
                while pos + 1 < s
                    && (pos - orig_pos) < max_nudge
                    && scratch.samples[pos].0 == prev.0
                {
                    pos += 1;
                }
                #[cfg(test)]
                if pos != orig_pos
                    && let Some(st) = stats.as_deref_mut()
                {
                    st.mark_tie_nudge_hits += 1;
                }
            }
            let cand = scratch.samples[pos];
            if scratch
                .sorted_splitters
                .last()
                .is_none_or(|&prev| cand > prev)
            {
                scratch.sorted_splitters.push(cand);
            }
        }
        scratch.sorted_splitters.len()
    }

    #[inline(never)]
    fn sample_sort_classify_partition_point(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        splitters: &[(u128, u128)],
        counts: &mut [u32],
        heads_16: &mut [u32],
        index_varies: bool,
    ) {
        if !index_varies {
            for &idx in sub.iter() {
                let node = &mut arena[idx as usize];
                let key = node.mark;
                let b = splitters.partition_point(|s| s.0 <= key);
                let c = counts[b];
                counts[b] = c + 1;
                let lane = (b << 4) | ((c as usize) & 15);
                node.avl_left = heads_16[lane];
                heads_16[lane] = idx;
            }
        } else {
            for &idx in sub.iter() {
                let node = &mut arena[idx as usize];
                let key = (node.mark, node.index);
                let b = splitters.partition_point(|&s| s <= key);
                let c = counts[b];
                counts[b] = c + 1;
                let lane = (b << 4) | ((c as usize) & 15);
                node.avl_left = heads_16[lane];
                heads_16[lane] = idx;
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_classify_pass(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        k: usize,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        index_varies: bool,
        classify_mark_only: bool,
        use_hi64_splitters: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let num_buckets = k + 1;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let splitters = &scratch.sorted_splitters[..k];
        let pow2_buckets = num_buckets.next_power_of_two();
        let h = pow2_buckets.trailing_zeros();
        let is_padded = k < pow2_buckets - 1;
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        if classify_mark_only {
            if use_hi64_splitters {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (s.0 >> 64) as u64,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark >> 64) as u64,
                );
            } else if mark_span <= u64::MAX as u128 && (!is_padded || mark_span < u64::MAX as u128)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                let base = min_mark;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (s.0 - base) as u64,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark - base) as u64,
                );
            } else if !is_padded || max_mark < u128::MAX {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u128,
                    h,
                    u128::MAX,
                    |s| s.0,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u128,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| node.mark,
                );
            } else {
                Self::sample_sort_classify_partition_point(
                    arena,
                    sub,
                    splitters,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    false,
                );
            }
        } else if mark_span == 0
            && idx_span <= u64::MAX as u128
            && (!is_padded || idx_span < u64::MAX as u128)
        {
            #[cfg(test)]
            if let Some(st) = stats {
                st.eytzinger_u64_hits += 1;
            }
            let base_i = min_idx;
            Self::build_eytzinger_pow2_with(
                splitters,
                &mut scratch.eytzinger_u64,
                h,
                u64::MAX,
                |s| (s.1 - base_i) as u64,
            );
            Self::eytzinger_classify_pow2(
                arena,
                sub,
                &scratch.eytzinger_u64,
                &mut scratch.counts,
                &mut scratch.heads_16,
                h,
                |node| (node.index - base_i) as u64,
            );
        } else {
            let mark_bits = if mark_span == 0 {
                0
            } else {
                128 - mark_span.leading_zeros()
            };
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            if mark_span > 0
                && mark_bits + idx_bits <= 64
                && (!is_padded
                    || mark_bits + idx_bits < 64
                    || (((mark_span as u64) << idx_bits) | (idx_span as u64)) < u64::MAX)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                let base_m = min_mark;
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (((s.0 - base_m) as u64) << idx_bits) | ((s.1 - base_i) as u64),
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| {
                        (((node.mark - base_m) as u64) << idx_bits) | ((node.index - base_i) as u64)
                    },
                );
            } else if mark_span > 0
                && mark_bits + idx_bits <= 128
                && (!is_padded
                    || mark_bits + idx_bits < 128
                    || ((mark_span << idx_bits) | idx_span) < u128::MAX)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_hits += 1;
                }
                let base_m = min_mark;
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u128,
                    h,
                    u128::MAX,
                    |s| ((s.0 - base_m) << idx_bits) | (s.1 - base_i),
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u128,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| ((node.mark - base_m) << idx_bits) | (node.index - base_i),
                );
            } else if idx_span <= u64::MAX as u128 && (!is_padded || idx_span < u64::MAX as u128) {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_pair_hits += 1;
                }
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_pair,
                    h,
                    (u128::MAX, u64::MAX as u128),
                    |s| (s.0, s.1 - base_i),
                );
                Self::eytzinger_classify_u128_u64_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_pair,
                    base_i,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                );
            } else if !is_padded || max_mark < u128::MAX || max_idx < u128::MAX {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_pair_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_pair,
                    h,
                    (u128::MAX, u128::MAX),
                    |s| s,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_pair,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark, node.index),
                );
            } else {
                Self::sample_sort_classify_partition_point(
                    arena,
                    sub,
                    splitters,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    index_varies,
                );
            }
        }
    }

    #[inline(never)]
    fn prepare_multibucket_scratch(
        scratch: &mut MaterializeSortScratch,
        d: usize,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
    ) -> u8 {
        scratch.ensure_full_reserved();
        scratch.seed_counter = scratch.seed_counter.wrapping_add(1);

        if scratch.leaf_u64.len() < SAMPLE_SORT_LEAF_U64_CAP {
            scratch.leaf_u64.resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
        }
        if scratch.leaf_u64_tmp.len() < SAMPLE_SORT_LEAF_U64_CAP {
            scratch
                .leaf_u64_tmp
                .resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
        }
        if scratch.radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
            scratch.radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
        }
        scratch.counts.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.heads_16.resize(SAMPLE_SORT_HEADS_LEN, EMPTY_NODE);
        scratch.eytzinger_u64.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.eytzinger_u128.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.eytzinger_pair.resize(SAMPLE_SORT_BUCKETS, (0, 0));

        let max_depth: u8 = ((usize::BITS - d.leading_zeros()).div_ceil(4) + 2) as u8;
        scratch.pending.clear();
        scratch.pending.push(SampleSortPendingRange {
            lo: 0,
            hi: d,
            min_mark,
            max_mark,
            min_idx: min_index,
            max_idx: max_index,
            depth: 0,
            retried: false,
            force_msd: false,
        });
        max_depth
    }

    #[inline(never)]
    fn sample_sort_pivot_partition_range(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let pivot = scratch.sorted_splitters[0];
        let sub = &mut buf[sub_lo..sub_hi];
        let mut eq_end = 0_usize;
        for i in 0..n {
            let node = &arena[sub[i] as usize];
            if (node.mark, node.index) <= pivot {
                sub.swap(i, eq_end);
                eq_end += 1;
            }
        }
        let rem = n - eq_end;
        if rem > 1 {
            let rem_lo = sub_lo + eq_end;
            let next_depth = range.depth.saturating_add(1);
            let rem_skewed = rem > n - (n >> 2);
            if (rem_skewed && range.retried)
                || next_depth >= max_depth
                || scratch.pending.len() >= SAMPLE_SORT_PENDING_CAP
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.guard_triggers += 1;
                    st.max_depth_seen = st.max_depth_seen.max(next_depth);
                }
                if !range.force_msd
                    && next_depth < max_depth
                    && scratch.pending.len() < SAMPLE_SORT_PENDING_CAP
                {
                    scratch.pending.push(SampleSortPendingRange {
                        lo: rem_lo,
                        hi: sub_hi,
                        min_mark: range.min_mark,
                        max_mark: range.max_mark,
                        min_idx: range.min_idx,
                        max_idx: range.max_idx,
                        depth: next_depth,
                        retried: false,
                        force_msd: true,
                    });
                } else {
                    Self::sort_small_mark_pairs_slice(arena, &mut buf[rem_lo..sub_hi]);
                }
            } else {
                scratch.pending.push(SampleSortPendingRange {
                    lo: rem_lo,
                    hi: sub_hi,
                    min_mark: range.min_mark,
                    max_mark: range.max_mark,
                    min_idx: range.min_idx,
                    max_idx: range.max_idx,
                    depth: next_depth,
                    retried: rem_skewed,
                    force_msd: false,
                });
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_splitter_partition_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        k: usize,
        index_varies: bool,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let mark_span = range.max_mark - range.min_mark;
        let num_buckets = k + 1;
        #[cfg(test)]
        if range.depth == 0
            && let Some(st) = stats.as_deref_mut()
            && st.first_pass_buckets == 0
        {
            st.first_pass_buckets = num_buckets;
        }
        let classify_mark_only = !index_varies
            || (k >= 2 && scratch.sorted_splitters.windows(2).all(|w| w[0].0 < w[1].0));
        let pow2_buckets = num_buckets.next_power_of_two();
        let is_padded = k < pow2_buckets - 1;
        let use_hi64_splitters = classify_mark_only
            && mark_span > u64::MAX as u128
            && (!is_padded || (range.max_mark >> 64) < u64::MAX as u128)
            && (scratch.sorted_splitters[0].0 >> 64) > (range.min_mark >> 64)
            && scratch.sorted_splitters[..k]
                .windows(2)
                .all(|w| (w[0].0 >> 64) < (w[1].0 >> 64));
        if use_hi64_splitters {
            for s in &mut scratch.sorted_splitters[..k] {
                s.0 = (s.0 >> 64) << 64;
                s.1 = range.min_idx;
            }
        }

        Self::sample_sort_classify_pass(
            arena,
            &buf[sub_lo..sub_hi],
            scratch,
            k,
            range.min_mark,
            range.max_mark,
            range.min_idx,
            range.max_idx,
            index_varies,
            classify_mark_only,
            use_hi64_splitters,
            #[cfg(test)]
            stats.as_deref_mut(),
        );

        // Pass 2: 16-way parallel gather directly into L2-local leaf buffers or drain to buf.
        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let (lo_m, lo_i) = if b == 0 {
                (range.min_mark, range.min_idx)
            } else {
                scratch.sorted_splitters[b - 1]
            };
            let (hi_m, hi_i) = if b + 1 == num_buckets {
                (range.max_mark, range.max_idx)
            } else {
                scratch.sorted_splitters[b]
            };
            let (b_min_idx, b_max_idx) = if !classify_mark_only && lo_m == hi_m {
                (lo_i, hi_i)
            } else if all_index_eq_mark {
                (lo_m, hi_m)
            } else {
                (range.min_idx, range.max_idx)
            };
            if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                range.retried,
                range.force_msd,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sample_sort_mark_pairs_multibucket(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let d = buf.len();
        let max_depth =
            Self::prepare_multibucket_scratch(scratch, d, min_mark, max_mark, min_index, max_index);

        while let Some(range) = scratch.pending.pop() {
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.max_depth_seen = st.max_depth_seen.max(range.depth);
            }
            let sub_lo = range.lo;
            let sub_hi = range.hi;
            let n = sub_hi - sub_lo;
            if n <= 1 {
                continue;
            }
            if n == 2 {
                Self::sort_2_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if n <= 64 {
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if range.min_mark == range.max_mark && range.min_idx == range.max_idx {
                continue;
            }
            if range.depth >= max_depth {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.guard_triggers += 1;
                }
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if n <= SAMPLE_SORT_LEAF_U64_CAP {
                Self::sort_leaf_u64_with_tmp(
                    arena,
                    &mut buf[sub_lo..sub_hi],
                    &mut scratch.leaf_u64,
                    &mut scratch.leaf_u64_tmp,
                    &mut scratch.radix_hist,
                    range.min_mark,
                    range.max_mark,
                    range.min_idx,
                    range.max_idx,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }
            let mark_span = range.max_mark - range.min_mark;
            let index_varies = !all_index_eq_mark && range.min_idx != range.max_idx;
            let dense_shift_fast = mark_span > 0
                && mark_span <= (n as u128).saturating_mul(4)
                && mark_span <= u64::MAX as u128;
            if n <= 12_288 && !dense_shift_fast {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.medium_3way_leaf_hits += 1;
                }
                Self::sort_medium_3way_leaf(
                    arena,
                    &mut buf[sub_lo..sub_hi],
                    scratch,
                    &(
                        range.min_mark,
                        range.max_mark,
                        range.min_idx,
                        range.max_idx,
                        all_index_eq_mark,
                    ),
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }
            if range.force_msd {
                Self::sample_sort_msd_shift_pass(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            if mark_span > 0
                && ((!index_varies || n <= 12_288)
                    && mark_span <= (n as u128).saturating_mul(4)
                    && mark_span <= u64::MAX as u128
                    || (index_varies && mark_span < SAMPLE_SORT_BUCKETS as u128))
            {
                Self::sample_sort_dense_shift_pass(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            let k = Self::sample_sort_choose_splitters_impl(
                arena,
                &buf[sub_lo..sub_hi],
                scratch,
                sub_lo,
                &range,
                index_varies,
                #[cfg(test)]
                stats.as_deref_mut(),
            );

            if k == 0 {
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if k == 1 && scratch.sorted_splitters[0] == (range.min_mark, range.min_idx) {
                Self::sample_sort_pivot_partition_range(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            Self::sample_sort_splitter_partition_pass(
                arena,
                buf,
                scratch,
                range,
                k,
                index_varies,
                max_depth,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
    }

    #[inline]
    fn record_materialize_mark_pair(
        &mut self,
        line_u32: u32,
        pair: (u128, u128),
        count: u64,
        order_state: &mut MaterializeOrderState,
    ) {
        let h = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        if let Some(existing) = self.find_mark_pair_node(line_u32, pair.0, pair.1, h) {
            self.mark_pair_arena[existing as usize].count = self.mark_pair_arena[existing as usize]
                .count
                .saturating_add(count);
        } else if let Some(new_node) =
            self.insert_mark_pair_node_with_hash(line_u32, pair.0, pair.1, count, h)
        {
            if let Some(prev) = order_state.prev_pair {
                if pair < prev {
                    if order_state.descents < 64 {
                        self.materialize_scratch.descent_pos[order_state.descents] =
                            self.mark_pair_materialize_buf.len() as u32;
                    }
                    order_state.descents += 1;
                } else if pair > prev {
                    if order_state.ascents < 64 {
                        self.materialize_scratch.ascent_pos[order_state.ascents] =
                            self.mark_pair_materialize_buf.len() as u32;
                    }
                    order_state.ascents += 1;
                }
                order_state.min_mark = order_state.min_mark.min(pair.0);
                order_state.max_mark = order_state.max_mark.max(pair.0);
                order_state.min_index = order_state.min_index.min(pair.1);
                order_state.max_index = order_state.max_index.max(pair.1);
                if pair.0 != pair.1 {
                    order_state.all_index_eq_mark = false;
                }
            } else {
                order_state.min_mark = pair.0;
                order_state.max_mark = pair.0;
                order_state.min_index = pair.1;
                order_state.max_index = pair.1;
                order_state.all_index_eq_mark = pair.0 == pair.1;
            }
            order_state.prev_pair = Some(pair);
            self.mark_pair_materialize_buf.push(new_node);
        }
    }

    #[inline(never)]
    fn materialize_link_sorted_avl(&mut self, reverse: bool) -> (u32, u32) {
        let d = self.mark_pair_materialize_buf.len();
        if reverse {
            self.mark_pair_materialize_buf.reverse();
        }
        let root = Self::link_sorted_mark_pair_avl(
            &mut self.mark_pair_arena,
            &self.mark_pair_materialize_buf,
            0,
            d,
            EMPTY_NODE,
        );
        (root, self.mark_pair_materialize_buf[d - 1])
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn sort_and_link_avl_slice(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> (u32, u32) {
        let d = buf.len();
        Self::sample_sort_mark_pairs(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
        );
        let root = Self::link_sorted_mark_pair_avl(arena, buf, 0, d, EMPTY_NODE);
        (root, buf[d - 1])
    }

    #[inline(never)]
    fn materialize_sort_and_link_avl(&mut self, order_state: &MaterializeOrderState) -> (u32, u32) {
        Self::sort_and_link_avl_slice(
            &mut self.mark_pair_arena,
            &mut self.mark_pair_materialize_buf,
            &mut self.materialize_scratch,
            order_state.min_mark,
            order_state.max_mark,
            order_state.min_index,
            order_state.max_index,
            order_state.all_index_eq_mark,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn link_multi_runs_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> (u32, u32) {
        if let Some((root, top)) = Self::try_link_disjoint_runs_into_avl(arena, buf, split_pos) {
            #[cfg(test)]
            {
                scratch.disjoint_runs_fast_path_hits += 1;
            }
            return (root, top);
        }
        let d = buf.len();
        let m = split_pos.len();
        let mark_span = max_mark - min_mark;
        let is_sparse = mark_span > (d as u128).saturating_mul(4);
        match Self::try_link_kway_merge_into_avl(
            arena,
            buf,
            split_pos,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            m >= 4,
            is_sparse,
        ) {
            KWayMergeOutcome::Completed { root, top } => {
                #[cfg(test)]
                {
                    scratch.kway_merge_hits += 1;
                }
                (root, top)
            }
            KWayMergeOutcome::EarlyAbort => {
                #[cfg(test)]
                {
                    scratch.kway_merge_aborts += 1;
                }
                Self::sort_and_link_avl_slice(
                    arena,
                    buf,
                    scratch,
                    min_mark,
                    max_mark,
                    min_index,
                    max_index,
                    all_index_eq_mark,
                )
            }
            KWayMergeOutcome::SuffixAbort { rem, sub_min_mark } => {
                #[cfg(test)]
                {
                    scratch.kway_merge_aborts += 1;
                }
                let (sub_min_i, sub_max_i) = if all_index_eq_mark {
                    (sub_min_mark, max_mark)
                } else {
                    (min_index, max_index)
                };
                Self::sample_sort_mark_pairs(
                    arena,
                    &mut buf[..rem],
                    scratch,
                    sub_min_mark,
                    max_mark,
                    sub_min_i,
                    sub_max_i,
                    all_index_eq_mark,
                );
                scratch.kway_avl.finish_slice_raw(arena, &buf[..rem])
            }
        }
    }

    #[inline(never)]
    fn materialize_runs_into_avl(&mut self, order_state: &MaterializeOrderState) -> (u32, u32) {
        const MAX_RUN_SPLITS: usize = 64;
        let d = self.mark_pair_materialize_buf.len();
        let m = if order_state.descents <= MAX_RUN_SPLITS {
            order_state.descents
        } else {
            self.mark_pair_materialize_buf.reverse();
            let m = order_state.ascents;
            let d_u32 = d as u32;
            for i in 0..m {
                self.materialize_scratch.descent_pos[i] =
                    d_u32 - self.materialize_scratch.ascent_pos[m - 1 - i];
            }
            m
        };
        if m == 1 {
            let split = self.materialize_scratch.descent_pos[0] as usize;
            let last = &self.mark_pair_arena[self.mark_pair_materialize_buf[d - 1] as usize];
            let first = &self.mark_pair_arena[self.mark_pair_materialize_buf[0] as usize];
            if (last.mark, last.index) <= (first.mark, first.index) {
                #[cfg(test)]
                {
                    self.materialize_scratch.rotate_fast_path_hits += 1;
                }
                self.mark_pair_materialize_buf.rotate_left(split);
                self.materialize_link_sorted_avl(false)
            } else {
                Self::link_2way_merge_into_avl(
                    &mut self.mark_pair_arena,
                    &self.mark_pair_materialize_buf,
                    split,
                    &mut self.materialize_scratch.kway_avl,
                )
            }
        } else {
            let mut splits_local = [0_u32; MAX_RUN_SPLITS];
            splits_local[..m].copy_from_slice(&self.materialize_scratch.descent_pos[..m]);
            Self::link_multi_runs_into_avl(
                &mut self.mark_pair_arena,
                &mut self.mark_pair_materialize_buf,
                &splits_local[..m],
                &mut self.materialize_scratch,
                order_state.min_mark,
                order_state.max_mark,
                order_state.min_index,
                order_state.max_index,
                order_state.all_index_eq_mark,
            )
        }
    }

    #[inline(never)]
    fn materialize_collect_mark_pairs(
        &mut self,
        line_idx: usize,
        line_u32: u32,
        order_state: &mut MaterializeOrderState,
    ) -> (u64, Option<(u128, u128)>, u64, bool) {
        let dirty_known = if self.lines.resting_marks_dirty[line_idx] {
            match self.lines.resting_synced_mark[line_idx] {
                LineSyncedMark::Known { mark, index } => Some((mark, index)),
                LineSyncedMark::Clean => None,
            }
        } else {
            None
        };
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];

        let mut single_pair: Option<(u128, u128)> = None;
        let mut single_count: u64 = 0;
        let mut has_multiple_pairs = false;
        let mut total_orders: u64 = 0;

        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let r_node = &self.resting_arena[cur as usize];
            let next_cur = r_node.line_next;
            let ord_pair = (r_node.ord.mark_price_ticks, r_node.ord.index_price_ticks);
            let pairs: [((u128, u128), u64); 2] = if let Some(synced) = dirty_known {
                let (stale_count, fresh_count) = if r_node.sync_epoch != line_sync_epoch {
                    (u64::from(r_node.total_mult()), 0_u64)
                } else {
                    (u64::from(r_node.stale_mult), u64::from(r_node.cur_mult))
                };
                [(synced, stale_count), (ord_pair, fresh_count)]
            } else {
                let count = u64::from(r_node.total_mult());
                [(ord_pair, count), ((0, 0), 0)]
            };

            for (pair, count) in pairs {
                if count == 0 {
                    continue;
                }
                total_orders = total_orders.saturating_add(count);
                if !has_multiple_pairs {
                    match single_pair {
                        None => {
                            single_pair = Some(pair);
                            single_count = count;
                            continue;
                        }
                        Some(sp) if sp == pair => {
                            single_count = single_count.saturating_add(count);
                            continue;
                        }
                        Some(sp) => {
                            has_multiple_pairs = true;
                            self.record_materialize_mark_pair(
                                line_u32,
                                sp,
                                single_count,
                                order_state,
                            );
                        }
                    }
                }
                self.record_materialize_mark_pair(line_u32, pair, count, order_state);
            }
            cur = next_cur;
        }
        (total_orders, single_pair, single_count, has_multiple_pairs)
    }

    #[inline(never)]
    fn materialize_single_distinct_pair(&mut self, line_idx: usize) {
        let only_idx = self.mark_pair_materialize_buf[0];
        let only_node = self.mark_pair_arena[only_idx as usize];
        self.unlink_mark_pair_node(only_idx);
        self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
        self.lines.posless_top_pair[line_idx] = (only_node.mark, only_node.index);
        self.lines.posless_top_count[line_idx] = only_node.count;
    }

    #[inline(never)]
    fn materialize_line_mark_heap(&mut self, line_idx: usize) {
        self.free_line_mark_heap(line_idx);
        self.mark_pair_materialize_buf.clear();
        self.lines.posless_top_pair[line_idx] = (0, 0);
        self.lines.posless_top_count[line_idx] = 0;
        self.lines.posless_total_orders[line_idx] = 0;

        let Ok(line_u32) = u32::try_from(line_idx) else {
            return;
        };
        let mut order_state = MaterializeOrderState {
            prev_pair: None,
            min_mark: 0,
            max_mark: 0,
            min_index: 0,
            max_index: 0,
            descents: 0,
            ascents: 0,
            all_index_eq_mark: true,
        };
        let (total_orders, single_pair, single_count, has_multiple_pairs) =
            self.materialize_collect_mark_pairs(line_idx, line_u32, &mut order_state);

        self.lines.posless_total_orders[line_idx] = total_orders;
        if has_multiple_pairs {
            let d = self.mark_pair_materialize_buf.len();
            if d >= 2 {
                const MAX_RUN_SPLITS: usize = 64;
                let (tree_root, top_idx) = if order_state.descents == 0 {
                    self.materialize_link_sorted_avl(false)
                } else if order_state.ascents == 0 {
                    self.materialize_link_sorted_avl(true)
                } else if d > 64
                    && (order_state.descents <= MAX_RUN_SPLITS
                        || order_state.ascents <= MAX_RUN_SPLITS)
                {
                    self.materialize_runs_into_avl(&order_state)
                } else {
                    self.materialize_sort_and_link_avl(&order_state)
                };
                self.lines.posless_heap_root[line_idx] = tree_root;
                let top_node = self.mark_pair_arena[top_idx as usize];
                self.lines.posless_top_pair[line_idx] = (top_node.mark, top_node.index);
                self.lines.posless_top_count[line_idx] = top_node.count;
            } else if d == 1 {
                self.materialize_single_distinct_pair(line_idx);
            }
            self.mark_pair_materialize_buf.clear();
        } else if let Some(sp) = single_pair {
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            self.lines.posless_top_pair[line_idx] = sp;
            self.lines.posless_top_count[line_idx] = single_count;
        }
    }

    #[inline]
    fn posless_add_order_lazy(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        count: u64,
    ) -> (u128, u128) {
        if count == 0 {
            return self.lines.posless_top_pair[line_idx];
        }
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = count;
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            return pair;
        }
        let top_pair = self.lines.posless_top_pair[line_idx];
        if pair == top_pair {
            self.lines.posless_top_count[line_idx] =
                self.lines.posless_top_count[line_idx].saturating_add(count);
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return top_pair;
        }
        if pair > top_pair {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return pair;
        }
        self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
        top_pair
    }

    #[inline]
    fn posless_add_order(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        count: u64,
    ) -> (u128, u128) {
        if count == 0 {
            return self.lines.posless_top_pair[line_idx];
        }
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = count;
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            return pair;
        }
        let root = self.lines.posless_heap_root[line_idx];
        if root == EMPTY_NODE {
            let top_count = self.lines.posless_top_count[line_idx];
            let top_pair = self.lines.posless_top_pair[line_idx];
            if top_count == 0 {
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return top_pair;
            }
            if pair == top_pair {
                self.lines.posless_top_count[line_idx] = top_count.saturating_add(count);
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return top_pair;
            }
            if top_count == total
                && let Ok(line_u32) = u32::try_from(line_idx)
            {
                let mut cur_root = EMPTY_NODE;
                let first = self.avl_insert_or_inc(line_u32, &mut cur_root, top_pair, top_count);
                let second = self.avl_insert_or_inc(line_u32, &mut cur_root, pair, count);
                if cur_root != EMPTY_NODE && first.is_some() && second.is_some() {
                    self.lines.posless_heap_root[line_idx] = cur_root;
                    self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                    let new_top = if pair > top_pair {
                        self.lines.posless_top_pair[line_idx] = pair;
                        self.lines.posless_top_count[line_idx] = count;
                        pair
                    } else {
                        top_pair
                    };
                    return new_top;
                }
            }
            if pair > top_pair {
                self.lines.posless_top_pair[line_idx] = pair;
                self.lines.posless_top_count[line_idx] = count;
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return pair;
            }
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return top_pair;
        }

        let Ok(line_u32) = u32::try_from(line_idx) else {
            return self.lines.posless_top_pair[line_idx].max(pair);
        };
        let mut cur_root = root;
        let inserted = self.avl_insert_or_inc(line_u32, &mut cur_root, pair, count);
        self.lines.posless_heap_root[line_idx] = cur_root;
        self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
        let old_top = self.lines.posless_top_pair[line_idx];
        if let Some(node_idx) = inserted {
            if pair > old_top {
                self.lines.posless_top_pair[line_idx] = pair;
                self.lines.posless_top_count[line_idx] =
                    self.mark_pair_arena[node_idx as usize].count;
                return pair;
            }
            if pair == old_top {
                self.lines.posless_top_count[line_idx] =
                    self.mark_pair_arena[node_idx as usize].count;
            }
        }
        old_top
    }

    #[inline(never)]
    fn posless_remove_order_avl(
        &mut self,
        line_idx: usize,
        root: u32,
        pair: (u128, u128),
        next_total: u64,
    ) -> Option<(u128, u128)> {
        self.lines.posless_total_orders[line_idx] = next_total;
        let Ok(line_u32) = u32::try_from(line_idx) else {
            return None;
        };
        let old_top_pair = self.lines.posless_top_pair[line_idx];
        let hash = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        let mut cur_root = root;
        let mut deleted_node = false;
        let mut decremented_count: Option<u64> = None;
        if let Some(pair_idx) = self.find_mark_pair_node(line_u32, pair.0, pair.1, hash) {
            let next_count = self.mark_pair_arena[pair_idx as usize]
                .count
                .saturating_sub(1);
            if next_count == 0 {
                self.avl_delete(&mut cur_root, pair_idx);
                self.lines.posless_heap_root[line_idx] = cur_root;
                self.unlink_mark_pair_node(pair_idx);
                deleted_node = true;
            } else {
                self.mark_pair_arena[pair_idx as usize].count = next_count;
                decremented_count = Some(next_count);
            }
        }
        if cur_root == EMPTY_NODE {
            self.lines.posless_top_pair[line_idx] = (0, 0);
            self.lines.posless_top_count[line_idx] = 0;
            self.lines.posless_total_orders[line_idx] = 0;
            return None;
        }
        let root_node = self.mark_pair_arena[cur_root as usize];
        if root_node.avl_left == EMPTY_NODE && root_node.avl_right == EMPTY_NODE {
            let last_pair = (root_node.mark, root_node.index);
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            self.unlink_mark_pair_node(cur_root);
            self.lines.posless_top_pair[line_idx] = last_pair;
            self.lines.posless_top_count[line_idx] = next_total;
            return Some(last_pair);
        }
        if pair == old_top_pair {
            if deleted_node {
                let top_idx = self.avl_max(cur_root);
                let top_node = self.mark_pair_arena[top_idx as usize];
                let top_pair = (top_node.mark, top_node.index);
                self.lines.posless_top_pair[line_idx] = top_pair;
                self.lines.posless_top_count[line_idx] = top_node.count;
                Some(top_pair)
            } else {
                if let Some(next_c) = decremented_count {
                    self.lines.posless_top_count[line_idx] = next_c;
                }
                Some(old_top_pair)
            }
        } else {
            Some(old_top_pair)
        }
    }

    #[inline]
    fn posless_remove_order(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        defer_materialize: bool,
    ) -> Option<(u128, u128)> {
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            return None;
        }
        if total == 1 {
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (0, 0);
            self.lines.posless_top_count[line_idx] = 0;
            self.lines.posless_total_orders[line_idx] = 0;
            return None;
        }
        let next_total = total - 1;
        let root = self.lines.posless_heap_root[line_idx];
        if root == EMPTY_NODE {
            let top_count = self.lines.posless_top_count[line_idx];
            if top_count == 0 {
                self.lines.posless_total_orders[line_idx] = next_total;
                return None;
            }
            let top_pair = self.lines.posless_top_pair[line_idx];
            if pair != top_pair {
                self.lines.posless_total_orders[line_idx] = next_total;
                return Some(top_pair);
            }
            if top_count > 1 {
                self.lines.posless_top_count[line_idx] = top_count - 1;
                self.lines.posless_total_orders[line_idx] = next_total;
                return Some(top_pair);
            }
            if defer_materialize {
                self.lines.posless_top_count[line_idx] = 0;
                self.lines.posless_total_orders[line_idx] = next_total;
                return None;
            }
            self.materialize_line_mark_heap(line_idx);
            if self.lines.posless_total_orders[line_idx] == 0 {
                return None;
            }
            return Some(self.lines.posless_top_pair[line_idx]);
        }

        self.posless_remove_order_avl(line_idx, root, pair, next_total)
    }

    #[inline]
    fn apply_positionless_transition_mark_or_stale(
        &mut self,
        line: &mut LineAggregate,
        line_idx: usize,
    ) -> bool {
        let mut total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            return false;
        }
        if self.lines.posless_top_count[line_idx] == 0 {
            self.materialize_line_mark_heap(line_idx);
            total = self.lines.posless_total_orders[line_idx];
            if total == 0 {
                return false;
            }
        }
        let top_pair = self.lines.posless_top_pair[line_idx];
        let top_count = self.lines.posless_top_count[line_idx];
        if self.lines.resting_marks_dirty[line_idx] {
            let synced_ok = matches!(
                self.lines.resting_synced_mark[line_idx],
                LineSyncedMark::Known { mark, index } if (mark, index) == top_pair
            );
            if top_count < total
                || top_pair != (line.mark_price_ticks, line.index_price_ticks)
                || !synced_ok
            {
                line.orders_stale = true;
                return true;
            }
            return false;
        }
        if !line.orders_stale {
            line.mark_price_ticks = top_pair.0;
            line.index_price_ticks = top_pair.1;
        }
        false
    }

    #[inline]
    fn bump_line_sync_epoch(&mut self, line_idx: usize) {
        let cur_epoch = self.lines.resting_sync_epoch[line_idx];
        if cur_epoch == u32::MAX {
            let mut cur = self.lines.resting_heads[line_idx];
            while cur != EMPTY_NODE {
                let node = &mut self.resting_arena[cur as usize];
                node.stale_mult = node.stale_mult.saturating_add(node.cur_mult);
                node.cur_mult = 0;
                node.sync_epoch = 0;
                cur = node.line_next;
            }
            self.lines.resting_sync_epoch[line_idx] = 1;
        } else {
            self.lines.resting_sync_epoch[line_idx] = cur_epoch + 1;
        }
    }

    #[inline]
    fn find_shape_node(&self, line_idx: usize, ord: &RestingOrderExposure, sh: u64) -> Option<u32> {
        if self.shape_buckets.is_empty() {
            return None;
        }
        let Ok(line_u32) = u32::try_from(line_idx) else {
            return None;
        };
        let mask = self.shape_buckets.len() - 1;
        let bucket_idx = (sh as usize) & mask;
        let mut cur = self.shape_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &self.shape_arena[cur as usize];
            if node.line_idx == line_u32
                && node.shape_hash == sh
                && node.head_exact != EMPTY_NODE
                && Self::same_order_shape(&self.resting_arena[node.head_exact as usize].ord, ord)
            {
                return Some(cur);
            }
            cur = node.bucket_next;
        }
        None
    }

    #[inline]
    fn get_or_insert_shape_node(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        sh: u64,
    ) -> Option<u32> {
        if let Some(existing_shape) = self.find_shape_node(line_idx, ord, sh) {
            return Some(existing_shape);
        }
        if self.shape_buckets.is_empty() {
            self.shape_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        } else if self.shape_distinct_len.saturating_mul(4)
            >= self.shape_buckets.len().saturating_mul(3)
        {
            let next_cap = self.shape_buckets.len().saturating_mul(2);
            self.rehash_shape_buckets(next_cap);
        }
        let line_u32 = u32::try_from(line_idx).ok()?;
        let s_mask = self.shape_buckets.len() - 1;
        let s_bucket_idx = (sh as usize) & s_mask;
        let s_bucket_head = self.shape_buckets[s_bucket_idx];
        let new_shape = ShapeNode {
            shape_hash: sh,
            total_mult: 0,
            tail_exact: EMPTY_NODE,
            line_idx: line_u32,
            head_exact: EMPTY_NODE,
            bucket_prev: EMPTY_NODE,
            bucket_next: s_bucket_head,
        };
        let new_shape_idx = self.alloc_shape_node(new_shape)?;
        if s_bucket_head != EMPTY_NODE {
            self.shape_arena[s_bucket_head as usize].bucket_prev = new_shape_idx;
        }
        self.shape_buckets[s_bucket_idx] = new_shape_idx;
        self.shape_distinct_len = self.shape_distinct_len.saturating_add(1);
        Some(new_shape_idx)
    }

    #[inline]
    fn link_resting_node_into_shape(
        &mut self,
        shape_idx: u32,
        node_idx: u32,
        mult: u32,
        at_head: bool,
    ) {
        if at_head {
            let head = self.shape_arena[shape_idx as usize].head_exact;
            if head == EMPTY_NODE {
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            } else {
                self.resting_arena[head as usize].shape_member_prev = node_idx;
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = head;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            }
        } else {
            let tail = self.shape_arena[shape_idx as usize].tail_exact;
            if tail == EMPTY_NODE {
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            } else {
                self.resting_arena[tail as usize].shape_member_next = node_idx;
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = tail;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            }
        }
    }

    #[inline]
    fn move_shape_member_to_tail(&mut self, shape_idx: u32, node_idx: u32) {
        let tail = self.shape_arena[shape_idx as usize].tail_exact;
        if tail == node_idx || tail == EMPTY_NODE {
            return;
        }
        let sm_prev = self.resting_arena[node_idx as usize].shape_member_prev;
        let sm_next = self.resting_arena[node_idx as usize].shape_member_next;
        if sm_prev == EMPTY_NODE {
            self.shape_arena[shape_idx as usize].head_exact = sm_next;
        } else {
            self.resting_arena[sm_prev as usize].shape_member_next = sm_next;
        }
        if sm_next != EMPTY_NODE {
            self.resting_arena[sm_next as usize].shape_member_prev = sm_prev;
        }
        self.resting_arena[tail as usize].shape_member_next = node_idx;
        let node = &mut self.resting_arena[node_idx as usize];
        node.shape_member_prev = tail;
        node.shape_member_next = EMPTY_NODE;
        self.shape_arena[shape_idx as usize].tail_exact = node_idx;
    }

    fn ensure_line_shape_indexed(&mut self, line_idx: usize) {
        if self.lines.shape_indexed[line_idx] {
            return;
        }
        self.lines.shape_indexed[line_idx] = true;
        if self.shape_buckets.is_empty() {
            self.shape_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        }
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let (ord, next, sync_epoch, cur_mult, stale_mult) = {
                let node = &self.resting_arena[cur as usize];
                (
                    node.ord,
                    node.line_next,
                    node.sync_epoch,
                    node.cur_mult,
                    node.stale_mult,
                )
            };
            let total_mult = cur_mult.saturating_add(stale_mult);
            let sh = Self::shape_hash(&ord);
            if let Some(shape_idx) = self.get_or_insert_shape_node(line_idx, &ord, sh) {
                let is_stale = sync_epoch != line_sync_epoch || stale_mult > 0;
                self.link_resting_node_into_shape(shape_idx, cur, total_mult, is_stale);
            }
            cur = next;
        }
    }

    #[inline(never)]
    fn find_resting_node_dirty_shape(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
    ) -> Option<(u32, bool)> {
        if !self.lines.resting_marks_dirty[line_idx] {
            return None;
        }
        let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx] else {
            return None;
        };
        if ord.mark_price_ticks != mark || ord.index_price_ticks != index {
            return None;
        }
        self.ensure_line_shape_indexed(line_idx);
        let sh = Self::shape_hash(ord);
        let shape_idx = self.find_shape_node(line_idx, ord, sh)?;
        let head = self.shape_arena[shape_idx as usize].head_exact;
        if head == EMPTY_NODE {
            return None;
        }
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let head_node = &self.resting_arena[head as usize];
        if head_node.sync_epoch != line_sync_epoch || head_node.stale_mult > 0 {
            Some((head, false))
        } else {
            None
        }
    }

    #[inline]
    fn find_resting_node_with_hash(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        eh: u64,
    ) -> Option<(u32, bool)> {
        if !self.resting_buckets.is_empty() {
            let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
            let mask = self.resting_buckets.len() - 1;
            let bucket_idx = (eh as usize) & mask;
            let mut cur = self.resting_buckets[bucket_idx];
            while cur != EMPTY_NODE {
                let node = &self.resting_arena[cur as usize];
                if node.entry_hash == eh && node.ord == *ord {
                    if node.sync_epoch == line_sync_epoch && node.cur_mult > 0 {
                        return Some((cur, true));
                    }
                    break;
                }
                cur = node.bucket_next;
            }
        }
        if !self.lines.resting_marks_dirty[line_idx] {
            return None;
        }
        self.find_resting_node_dirty_shape(line_idx, ord)
    }

    #[inline]
    fn insert_resting_node_with_hash(
        &mut self,
        line_idx: usize,
        ord: RestingOrderExposure,
        eh: u64,
    ) {
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let mask = self.resting_buckets.len() - 1;
        let bucket_idx = (eh as usize) & mask;
        let mut cur = self.resting_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &mut self.resting_arena[cur as usize];
            if node.entry_hash == eh && node.ord == ord {
                node.normalize(line_sync_epoch);
                if let Some(next_cur) = node.cur_mult.checked_add(1) {
                    node.cur_mult = next_cur;
                    let shape_idx = node.shape_node;
                    if shape_idx != EMPTY_NODE {
                        let s_node = &mut self.shape_arena[shape_idx as usize];
                        s_node.total_mult = s_node.total_mult.saturating_add(1);
                    }
                }
                return;
            }
            cur = node.bucket_next;
        }

        if self.resting_distinct_len.saturating_mul(4)
            >= self.resting_buckets.len().saturating_mul(3)
        {
            let next_cap = self.resting_buckets.len().saturating_mul(2);
            self.rehash_resting_buckets(next_cap);
        }

        let mask = self.resting_buckets.len() - 1;
        let bucket_idx = (eh as usize) & mask;
        let line_head = self.lines.resting_heads[line_idx];
        let bucket_head = self.resting_buckets[bucket_idx];

        let new_node = RestingNode {
            ord,
            entry_hash: eh,
            sync_epoch: line_sync_epoch,
            cur_mult: 1,
            stale_mult: 0,
            shape_node: EMPTY_NODE,
            line_prev: EMPTY_NODE,
            line_next: line_head,
            bucket_prev: EMPTY_NODE,
            bucket_next: bucket_head,
            shape_member_prev: EMPTY_NODE,
            shape_member_next: EMPTY_NODE,
        };
        let Some(node_idx) = self.alloc_resting_node(new_node) else {
            return;
        };
        if line_head != EMPTY_NODE {
            self.resting_arena[line_head as usize].line_prev = node_idx;
        }
        self.lines.resting_heads[line_idx] = node_idx;

        if bucket_head != EMPTY_NODE {
            self.resting_arena[bucket_head as usize].bucket_prev = node_idx;
        }
        self.resting_buckets[bucket_idx] = node_idx;
        self.resting_distinct_len = self.resting_distinct_len.saturating_add(1);

        if self.lines.shape_indexed[line_idx] {
            let sh = Self::shape_hash(&ord);
            if let Some(shape_idx) = self.get_or_insert_shape_node(line_idx, &ord, sh) {
                self.link_resting_node_into_shape(shape_idx, node_idx, 1, false);
            }
        }
    }

    #[inline]
    fn unlink_shape_node(&mut self, shape_idx: u32) {
        let s_node = self.shape_arena[shape_idx as usize];
        let b_prev = s_node.bucket_prev;
        let b_next = s_node.bucket_next;
        if b_prev == EMPTY_NODE {
            let mask = self.shape_buckets.len() - 1;
            let bucket_idx = (s_node.shape_hash as usize) & mask;
            self.shape_buckets[bucket_idx] = b_next;
        } else {
            self.shape_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.shape_arena[b_next as usize].bucket_prev = b_prev;
        }
        self.shape_distinct_len = self.shape_distinct_len.saturating_sub(1);
        self.free_shape_node(shape_idx);
    }

    #[inline]
    fn unlink_resting_node(&mut self, line_idx: usize, node_idx: u32) {
        let node = self.resting_arena[node_idx as usize];
        let l_prev = node.line_prev;
        let l_next = node.line_next;
        if l_prev == EMPTY_NODE {
            self.lines.resting_heads[line_idx] = l_next;
        } else {
            self.resting_arena[l_prev as usize].line_next = l_next;
        }
        if l_next != EMPTY_NODE {
            self.resting_arena[l_next as usize].line_prev = l_prev;
        }
        if self.lines.resting_heads[line_idx] == EMPTY_NODE {
            self.lines.shape_indexed[line_idx] = false;
        }

        let b_prev = node.bucket_prev;
        let b_next = node.bucket_next;
        if b_prev == EMPTY_NODE {
            let mask = self.resting_buckets.len() - 1;
            let bucket_idx = (node.entry_hash as usize) & mask;
            self.resting_buckets[bucket_idx] = b_next;
        } else {
            self.resting_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.resting_arena[b_next as usize].bucket_prev = b_prev;
        }

        let shape_idx = node.shape_node;
        if shape_idx != EMPTY_NODE {
            let sm_prev = node.shape_member_prev;
            let sm_next = node.shape_member_next;
            if sm_prev == EMPTY_NODE {
                self.shape_arena[shape_idx as usize].head_exact = sm_next;
            } else {
                self.resting_arena[sm_prev as usize].shape_member_next = sm_next;
            }
            if sm_next == EMPTY_NODE {
                self.shape_arena[shape_idx as usize].tail_exact = sm_prev;
            } else {
                self.resting_arena[sm_next as usize].shape_member_prev = sm_prev;
            }
            let s_node = &mut self.shape_arena[shape_idx as usize];
            s_node.total_mult = s_node.total_mult.saturating_sub(node.total_mult());
            if s_node.total_mult == 0 || s_node.head_exact == EMPTY_NODE {
                self.unlink_shape_node(shape_idx);
            }
        }

        self.resting_distinct_len = self.resting_distinct_len.saturating_sub(1);
        self.free_resting_node(node_idx);
    }

    #[inline]
    fn decrement_resting_node(&mut self, line_idx: usize, node_idx: u32, matched_exact: bool) {
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let (cur_mult, stale_mult, shape_idx) = {
            let node = &mut self.resting_arena[node_idx as usize];
            node.normalize(line_sync_epoch);
            if matched_exact {
                node.cur_mult = node.cur_mult.saturating_sub(1);
            } else {
                node.stale_mult = node.stale_mult.saturating_sub(1);
            }
            (node.cur_mult, node.stale_mult, node.shape_node)
        };
        if cur_mult == 0 && stale_mult == 0 {
            if shape_idx != EMPTY_NODE {
                let s_node = &mut self.shape_arena[shape_idx as usize];
                s_node.total_mult = s_node.total_mult.saturating_sub(1);
            }
            self.unlink_resting_node(line_idx, node_idx);
            return;
        }
        if shape_idx != EMPTY_NODE {
            let s_node = &mut self.shape_arena[shape_idx as usize];
            s_node.total_mult = s_node.total_mult.saturating_sub(1);
            if !matched_exact && stale_mult == 0 && cur_mult > 0 {
                self.move_shape_member_to_tail(shape_idx, node_idx);
            }
        }
    }

    #[inline]
    fn free_line_resting_nodes(&mut self, line_idx: usize) {
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let next = self.resting_arena[cur as usize].line_next;
            self.unlink_resting_node(line_idx, cur);
            cur = next;
        }
        self.lines.resting_heads[line_idx] = EMPTY_NODE;
        self.lines.resting_marks_dirty[line_idx] = false;
        self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Clean;
        self.lines.shape_indexed[line_idx] = false;
        self.free_line_mark_heap(line_idx);
        self.lines.posless_top_pair[line_idx] = (0, 0);
        self.lines.posless_top_count[line_idx] = 0;
        self.lines.posless_total_orders[line_idx] = 0;
    }

    /// Rebuilds the incremental cache from current host positions and resting orders.
    pub fn rebuild(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        marks_epoch: u64,
    ) {
        if self.resting_distinct_len > 0 {
            let clear_r_fill = !self.resting_buckets.is_empty()
                && (self.resting_buckets.len() <= 1024
                    || self.resting_distinct_len.saturating_mul(4) >= self.resting_buckets.len());
            let clear_s_fill = self.shape_distinct_len > 0
                && !self.shape_buckets.is_empty()
                && (self.shape_buckets.len() <= 1024
                    || self.shape_distinct_len.saturating_mul(4) >= self.shape_buckets.len());
            if clear_r_fill {
                self.resting_buckets.fill(EMPTY_NODE);
            }
            if clear_s_fill {
                self.shape_buckets.fill(EMPTY_NODE);
            }
            if (!clear_r_fill && !self.resting_buckets.is_empty())
                || (self.shape_distinct_len > 0 && !clear_s_fill && !self.shape_buckets.is_empty())
            {
                let r_mask = self.resting_buckets.len().saturating_sub(1);
                let s_mask = self.shape_buckets.len().saturating_sub(1);
                let clear_s =
                    self.shape_distinct_len > 0 && !clear_s_fill && !self.shape_buckets.is_empty();
                for &line_idx_u32 in &self.lines.active_lines {
                    let line_idx = line_idx_u32 as usize;
                    let mut cur = self.lines.resting_heads[line_idx];
                    while cur != EMPTY_NODE {
                        let node = &self.resting_arena[cur as usize];
                        if !clear_r_fill && !self.resting_buckets.is_empty() {
                            self.resting_buckets[(node.entry_hash as usize) & r_mask] = EMPTY_NODE;
                        }
                        if clear_s {
                            let shape_idx = node.shape_node;
                            if shape_idx != EMPTY_NODE {
                                let shape = &self.shape_arena[shape_idx as usize];
                                self.shape_buckets[(shape.shape_hash as usize) & s_mask] =
                                    EMPTY_NODE;
                            }
                        }
                        cur = node.line_next;
                    }
                }
            }
        }
        if self.mark_pair_distinct_len > 0 {
            let clear_mp_fill = !self.mark_pair_buckets.is_empty()
                && (self.mark_pair_buckets.len() <= 1024
                    || self.mark_pair_distinct_len.saturating_mul(4)
                        >= self.mark_pair_buckets.len());
            if clear_mp_fill {
                self.mark_pair_buckets.fill(EMPTY_NODE);
            } else if !self.mark_pair_buckets.is_empty() {
                for &line_idx_u32 in &self.lines.active_lines {
                    let mut cur = self.lines.posless_heap_root[line_idx_u32 as usize];
                    while cur != EMPTY_NODE {
                        let left = self.mark_pair_arena[cur as usize].avl_left;
                        if left != EMPTY_NODE {
                            self.mark_pair_arena[cur as usize].avl_left = EMPTY_NODE;
                            cur = left;
                            continue;
                        }
                        let right = self.mark_pair_arena[cur as usize].avl_right;
                        if right != EMPTY_NODE {
                            self.mark_pair_arena[cur as usize].avl_right = EMPTY_NODE;
                            cur = right;
                            continue;
                        }
                        let node = self.mark_pair_arena[cur as usize];
                        if (node.bucket_prev & BUCKET_HEAD_TAG) != 0 {
                            debug_assert_ne!(node.bucket_prev, EMPTY_NODE);
                            self.mark_pair_buckets
                                [(node.bucket_prev & !BUCKET_HEAD_TAG) as usize] = EMPTY_NODE;
                        }
                        cur = node.avl_parent;
                    }
                }
            }
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
        }
        self.mark_pair_materialize_buf.clear();
        self.lines.clear();

        let target_arena = resting.len().max(self.reserved_resting_capacity);
        self.resting_arena.clear();
        let additional = target_arena.saturating_sub(self.resting_arena.len());
        if self.resting_arena.capacity() < target_arena {
            self.resting_arena.reserve(additional);
        }
        self.resting_free_head = EMPTY_NODE;
        self.resting_distinct_len = 0;

        self.shape_arena.clear();
        self.shape_free_head = EMPTY_NODE;
        self.shape_distinct_len = 0;
        if self.reserved_resting_capacity > 0 {
            let target_shape_arena = self.reserved_resting_capacity;
            let shape_additional = target_shape_arena.saturating_sub(self.shape_arena.len());
            if self.shape_arena.capacity() < target_shape_arena {
                self.shape_arena.reserve(shape_additional);
            }
            let target_shape_buckets = Self::bucket_capacity_for(target_shape_arena);
            if self.shape_buckets.len() < target_shape_buckets {
                self.shape_buckets.resize(target_shape_buckets, EMPTY_NODE);
            }
        }

        let target_buckets = Self::bucket_capacity_for(target_arena);
        if self.resting_buckets.len() < target_buckets {
            self.resting_buckets.resize(target_buckets, EMPTY_NODE);
        }
        self.marks_epoch = marks_epoch;
        self.built = true;
        self.stale_lines_count = 0;
        self.positions_snapshot_dirty = false;
        self.resting_snapshot_dirty = false;
        self.tracked_state_version = Some(marks_epoch);
        self.tracked_positions_len = positions.len();
        self.tracked_resting_len = resting.len();
        self.stats.builds = self.stats.builds.saturating_add(1);

        let mut pos_sum_hash = 0_u64;
        for pos in positions {
            let ph = Self::position_entry_hash(pos);
            pos_sum_hash = pos_sum_hash.wrapping_add(ph);
            let mut line = LineAggregate::from_position(pos, ph);
            if let Some(existing) = self.lines.get(pos.instrument_id) {
                line.pos_count = existing.pos_count.saturating_add(1);
            }
            self.lines.upsert(pos.instrument_id, line);
        }
        self.tracked_positions_hash = pos_sum_hash;

        let mut rest_sum_hash = 0_u64;
        let cash_quantum = self.tier_table.cash_quantum;
        for ord in resting {
            let rh = Self::resting_entry_hash(ord);
            rest_sum_hash = rest_sum_hash.wrapping_add(rh);
            let (line_idx, line, existed) =
                if let Some((idx, l)) = self.lines.get_idx_and_mut(ord.instrument_id) {
                    (idx, l, true)
                } else {
                    let (idx, l) = self
                        .lines
                        .upsert_with_idx(ord.instrument_id, LineAggregate::from_resting(ord));
                    (idx, l, false)
                };
            line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
            line.apply_resting_order(cash_quantum, ord);
            let accum_bad = line.accum_bad;
            let is_posless = !accum_bad && line.is_positionless();
            let prev_pair = if existed {
                Some((line.mark_price_ticks, line.index_price_ticks))
            } else {
                None
            };
            if accum_bad {
                self.free_line_resting_nodes(line_idx);
            } else {
                let ord_pair = (ord.mark_price_ticks, ord.index_price_ticks);
                let top_pair = self.posless_add_order_lazy(line_idx, ord_pair, 1);
                if is_posless && existed && top_pair != prev_pair.unwrap_or(top_pair) {
                    let line_mut = &mut self.lines.slab[line_idx].line;
                    line_mut.mark_price_ticks = top_pair.0;
                    line_mut.index_price_ticks = top_pair.1;
                }
                self.insert_resting_node_with_hash(line_idx, *ord, rh);
            }
        }
        self.tracked_resting_hash = rest_sum_hash;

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
        let mut stale_count = 0_usize;

        let tier_table = &self.tier_table;
        let semantics = self.semantics;
        let fee_treatment = self.fee_treatment;

        for &line_idx_u32 in &self.lines.active_lines {
            let line = &mut self.lines.slab[line_idx_u32 as usize].line;
            if line.is_stale() {
                stale_count += 1;
            }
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
        self.stale_lines_count = stale_count;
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
        let (had_old, old_bad, old_stale, old_res, old_req, old_abs) = match old {
            Some(l) => (
                true,
                l.bad_line,
                l.is_stale(),
                l.res_quanta,
                l.req_line,
                l.line_abs,
            ),
            None => (false, false, false, 0, 0, 0),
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
            new_line.orders_stale = false;
            new_line.pos_mark_unknown = false;
            if let Some(idx) = self.lines.get_idx(inst) {
                self.free_line_resting_nodes(idx);
            }
            self.lines.remove(inst);
        } else {
            new_line.rev = old.map_or(0, |l| l.rev.wrapping_add(1));
            self.lines.upsert(inst, new_line);
        }

        let old_stale_n = usize::from(had_old && old_stale);
        let new_stale_n = usize::from(!remove_line && new_line.is_stale());
        self.stale_lines_count = self.stale_lines_count - old_stale_n + new_stale_n;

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
    /// On a clean position-less line (`pos_count == 0 && q_lots == 0`, `!orders_stale`,
    /// `!resting_marks_dirty`), updates `(mark_price_ticks, index_price_ticks)` to the
    /// lexicographic maximum across live resting orders (or directly from `ord` if no resting
    /// lots remain). On a dirty synced position-less line (`pos_count == 0`,
    /// `resting_marks_dirty == true`), off-mark orders are rejected with [`RiskError::InvalidInput`].
    ///
    /// On a uniform/clean line (`top_count == total`, both position-less and positioned), adding a
    /// distinct `(mark, index)` pair promotes that line's mark tracker in `O(1)` to a 2-node
    /// intrusive `64 B` balanced AVL tree over `mark_pair_arena`, allocating **2 `MarkPairNode`s**
    /// counted toward `reserved_mark_pair_capacity` summed across all lines (`0` heap allocations
    /// when `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes`, e.g. `1_024` for up to `512`
    /// lines or `>= 1_200` for `600` lines; allocates if live pairs across all lines exceed
    /// `reserved_mark_pair_capacity`), with subsequent inserts/removals running in worst-case
    /// `O(log D)` and position closes staying `O(1)`. Note that the `O(log D)` intrusive `64 B` AVL
    /// constant factor (`Z5P` / `M3`) applies to positioned lines carrying multiple distinct
    /// `(mark, index)` pairs just as it does to position-less lines, trading a modest mean constant
    /// factor for worst-case `O(log D)` bounds and `O(1)` position closes. On a mixed-mark rebuilt
    /// line (`0 < top_count < total`), lazy top-mark tracking remains `O(1)` until the unique top is
    /// removed.
    ///
    /// Preserves [`Self::evaluate_candidate_versioned`]'s tracked state version; call
    /// [`Self::ack_state_version`] if the host bumped its snapshot version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark or an
    /// off-mark order on a dirty synced position-less line, or [`RiskError::ArithmeticOverflow`]
    /// if `i128` accumulation overflows.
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

        let rh = Self::resting_entry_hash(ord);
        let existing_idx = self.lines.get_idx(ord.instrument_id);
        let existing = existing_idx.map(|idx| *self.lines.get_by_idx(idx));
        if let Some(line_idx) = existing_idx
            && let Some(ex) = existing
            && ex.pos_count == 0
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
            && (ord.mark_price_ticks, ord.index_price_ticks) != (mark, index)
        {
            return Err(RiskError::InvalidInput(
                "cannot apply off-mark resting order to a synced position-less line",
            ));
        }

        let mut line = existing.unwrap_or_else(|| LineAggregate::from_resting(ord));
        if let Some(line_idx) = existing_idx
            && let Some(ex) = existing
            && ex.is_positionless()
            && !ex.orders_stale
            && !self.lines.resting_marks_dirty[line_idx]
            && ((ex.buys_lots == 0 && ex.sells_lots == 0)
                || (ord.mark_price_ticks, ord.index_price_ticks)
                    > (line.mark_price_ticks, line.index_price_ticks))
        {
            line.mark_price_ticks = ord.mark_price_ticks;
            line.index_price_ticks = ord.index_price_ticks;
        }
        line.apply_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
        self.commit_line_delta(ord.instrument_id, existing.as_ref(), line)?;
        if let Some(line_idx) = self.lines.get_idx(ord.instrument_id) {
            let _ =
                self.posless_add_order(line_idx, (ord.mark_price_ticks, ord.index_price_ticks), 1);
            self.insert_resting_node_with_hash(line_idx, *ord, rh);
        }
        self.built = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_add(1);
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_add(rh);
        Ok(())
    }

    #[inline(never)]
    fn remove_order_commit_line_delta(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        rh: u64,
    ) -> Result<(), RiskError> {
        let old_line = *self.lines.get_by_idx(line_idx);
        let mut line = old_line;
        line.remove_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_sub(rh);
        self.commit_line_delta(ord.instrument_id, Some(&old_line), line)
    }

    #[inline(never)]
    fn remove_order_clear_empty_line(&mut self, cur_line_idx: usize) {
        self.lines.resting_marks_dirty[cur_line_idx] = false;
        self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
        self.lines.shape_indexed[cur_line_idx] = false;
        self.free_line_mark_heap(cur_line_idx);
        self.lines.posless_top_pair[cur_line_idx] = (0, 0);
        self.lines.posless_top_count[cur_line_idx] = 0;
        self.lines.posless_total_orders[cur_line_idx] = 0;
    }

    #[inline(never)]
    fn remove_order_sync_next_top(
        &mut self,
        inst: InstrumentId,
        cur_line_idx: usize,
        next_mark: u128,
        next_index: u128,
    ) -> Result<(), RiskError> {
        let l = *self.lines.get_by_idx(cur_line_idx);
        if l.is_positionless()
            && !l.is_stale()
            && !self.lines.resting_marks_dirty[cur_line_idx]
            && (next_mark, next_index) != (l.mark_price_ticks, l.index_price_ticks)
        {
            let mut updated = l;
            updated.mark_price_ticks = next_mark;
            updated.index_price_ticks = next_index;
            self.commit_line_delta(inst, Some(&l), updated)?;
        }
        Ok(())
    }

    /// Incrementally removes a resting order (cancel or release) from its single instrument line,
    /// adjusting cache totals by delta.
    ///
    /// Note on dirty-line shape-fallback and mixed-mark heap complexity:
    /// - The first shape-fallback removal/fill on a dirty line (`resting_marks_dirty`) after a
    ///   `rebuild` lazily builds that line's shape chains in a one-off `O(R_line)` scan (`0` heap
    ///   allocations when [`Self::reserve_resting_capacity`] is sized; allocates on unreserved
    ///   caches), while all subsequent removals/fills on that line run in `O(1)`.
    /// - On a clean/uniform line, removing an order runs in `O(1)` (or worst-case `O(log D)` when an
    ///   intrusive `64 B` balanced AVL tree is active, collapsing back to `O(1)` when down to 1
    ///   pair; the `O(log D)` intrusive `64 B` AVL constant factor applies to positioned lines
    ///   carrying multiple distinct `(mark, index)` pairs just as it does to position-less lines,
    ///   trading a modest mean constant factor for worst-case `O(log D)` bounds and `O(1)` position
    ///   closes). On a mixed-mark line built by [`Self::rebuild`] (`0 < top_count < total`), removing
    ///   the unique top-mark order on a positioned (`pos_count > 0 || q_lots != 0`) line defers
    ///   materialization in `O(1)` (`top_count = 0`) until [`Self::remove_position`] / transition to
    ///   position-less; removing it on a position-less line runs a one-off iterative bottom-up
    ///   balanced AVL build in `materialize_line_mark_heap` (`O(R_line + D)` monotonic, pairwise-disjoint
    ///   `2..=65`-way streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for
    ///   `5..=65` runs applies a small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort
    ///   check and monitors sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with
    ///   `d`/sparsity-aware `log2` thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on
    ///   abort performs an early abort (`<= 12.5%` emitted -> full sample sort + AVL link) or
    ///   suffix-preserving late abort (`> 12.5%` emitted -> preserves the emitted AVL prefix while
    ///   compacting/sample-sorting and streaming only the unconsumed suffix) — or worst-case
    ///   `O(R_line + D log D)` via dense-mark shift-bucket fast path and per-cache salted SplitMix64
    ///   smooth padded Eytzinger (`2..=256`) sample sort with top-8-bit MSD shift-bucket
    ///   skew fallback + introsort depth guard + 16-lane intrusive gather + L2-local `16 B` `(u64, u32)`
    ///   LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)` using exact unshifted `u64` keys +
    ///   in-register tie-breaking for `<= 64`-bit spans (and `<= 512` L1 cache / shifted `u64` radix
    ///   for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with recursive radix tie-breaking
    ///   for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`, reserved when
    ///   capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key` over `leaf_u64`
    ///   when only `leaf_u64` is reserved for `<= 8,192` pairs, with `<= 16 KiB`
    ///   caller stack in release builds and `<= 32 KiB` in debug builds) at
    ///   most once per line per rebuild (`0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::reserve_resting_capacity_with_mark_pairs`] is
    ///   sized; allocates lazily on unreserved caches — `0 B` `materialize_scratch` for `D <= 64`,
    ///   `O(D)` leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket materialize
    ///   runs — where `1M` distinct-mark first materialization measures `~37.7 ms` reserved monotonic /
    ///   `~51.3–54.9 ms` reserved scrambled, sparse `random_wide`, and outlier; `100k`: `~4.44 ms`
    ///   unreserved vs `~1.51 ms` reserved monotonic / `~2.36 ms` reserved scrambled — preallocate
    ///   whenever first-top-cancel tail latency matters), with subsequent arbitrary and top-mark
    ///   removals in worst-case `O(log D)`.
    ///
    /// Preserves [`Self::evaluate_candidate_versioned`]'s tracked state version; call
    /// [`Self::ack_state_version`] if the host bumped its snapshot version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument line or target order is absent/invalid,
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
        let Some(line_idx) = self.lines.get_idx(ord.instrument_id) else {
            return Err(RiskError::InvalidInput(
                "remove_order target instrument not present in cache",
            ));
        };
        let rh = Self::resting_entry_hash(ord);
        let Some((node_idx, matched_exact)) = self.find_resting_node_with_hash(line_idx, ord, rh)
        else {
            return Err(RiskError::InvalidInput(
                "remove_order target order not present in cache",
            ));
        };
        let eff_pair = if !matched_exact
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
        {
            (mark, index)
        } else {
            (ord.mark_price_ticks, ord.index_price_ticks)
        };
        self.remove_order_commit_line_delta(line_idx, ord, rh)?;
        if let Some(cur_line_idx) = self.lines.get_idx(ord.instrument_id) {
            self.decrement_resting_node(cur_line_idx, node_idx, matched_exact);
            let (is_empty, is_posless) = {
                let l = self.lines.get_by_idx(cur_line_idx);
                (l.buys_lots == 0 && l.sells_lots == 0, l.is_positionless())
            };
            if is_empty {
                self.remove_order_clear_empty_line(cur_line_idx);
            } else {
                let next_top = self.posless_remove_order(cur_line_idx, eff_pair, !is_posless);
                if is_posless && let Some((next_mark, next_index)) = next_top {
                    self.remove_order_sync_next_top(
                        ord.instrument_id,
                        cur_line_idx,
                        next_mark,
                        next_index,
                    )?;
                }
            }
        }
        self.built = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_sub(rh);
        Ok(())
    }

    /// Incrementally applies an execution fill of `filled_lots` against `old_ord`, replacing any
    /// remaining resting order with `new_ord` (`None` on full fill) and updating position `q_lots`.
    ///
    /// Hosts must call [`Self::on_position_entry`] after an opening fill on a position-less
    /// non-[`InstrumentKind::Spot`] line (`pos_count == 0`, `q_lots: 0 -> != 0`) to supply the
    /// host `PositionEntry` mark/basis: while `pos_count == 0 && q_lots != 0`, the line is flagged
    /// `pos_mark_unknown` (counted in `stale_lines_count`), so [`Self::evaluate_cached`] fails
    /// closed with [`RejectReason::InvalidState`] and [`Self::evaluate_candidate_versioned`]
    /// rebuilds automatically until [`Self::on_position_entry`] (or a closing fill returning
    /// `q_lots` to `0`) clears it.
    ///
    /// Note on dirty-line shape-fallback and mixed-mark heap complexity:
    /// - The first shape-fallback lookup on a dirty line (`resting_marks_dirty`) after a `rebuild`
    ///   lazily builds that line's shape chains in a one-off `O(R_line)` scan (`0` heap allocations
    ///   when [`Self::reserve_resting_capacity`] is sized; allocates on unreserved caches), while all
    ///   subsequent fills/removals on that line run in `O(1)`.
    /// - Adding/promoting a distinct mark on a uniform/clean line (both position-less and
    ///   positioned, `top_count == total`) runs in `O(1)` via 2-node AVL promotion (allocating
    ///   **2 `MarkPairNode`s** counted toward `reserved_mark_pair_capacity` summed across all
    ///   lines, allocating if live pairs across all lines exceed `reserved_mark_pair_capacity`). On
    ///   a mixed-mark line built by [`Self::rebuild`] (`0 < top_count < total`, or a deferred
    ///   `pos_count == 0` line whose fill closes `q_lots` back to `0`), filling/replacing the
    ///   unique top-mark order with a lower mark or `None` on a position-less line runs a one-off
    ///   iterative bottom-up balanced AVL build in `materialize_line_mark_heap` (`O(R_line + D)`
    ///   monotonic, pairwise-disjoint block concatenation, or budgeted `2..=65`-way streaming run-merge
    ///   directly into balanced AVL — unbudgeted for `<= 4` runs; for `5..=65` runs applies a
    ///   small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort check and monitors sift swaps
    ///   per `d`-adaptive window (`128`/`256`/`1,024` keys with `d`/sparsity-aware `log2` thresholds,
    ///   `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on abort performs an early abort (`<= 12.5%`
    ///   emitted -> full sample sort + AVL link) or suffix-preserving late abort (`> 12.5%` emitted ->
    ///   preserves the emitted AVL prefix while compacting/sample-sorting and streaming only the
    ///   unconsumed suffix) — or worst-case `O(R_line + D log D)` via dense-mark shift-bucket fast path
    ///   and per-cache salted SplitMix64 smooth padded Eytzinger (`2..=256`) sample
    ///   sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard + 16-lane intrusive
    ///   gather + L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)`
    ///   using exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit spans (and `<= 512`
    ///   L1 cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with
    ///   recursive radix tie-breaking for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`,
    ///   reserved when capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key`
    ///   over `leaf_u64` when only `leaf_u64` is reserved for `<= 8,192` pairs,
    ///   `<= 16 KiB` caller stack in release builds and `<= 32 KiB` in debug builds) at most once per line per rebuild (`0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::try_reserve_resting_capacity`] /
    ///   [`Self::reserve_resting_capacity_with_mark_pairs`] /
    ///   [`Self::try_reserve_resting_capacity_with_mark_pairs`] is sized for all live pairs summed
    ///   across lines; allocates lazily on unreserved caches — `0 B` `materialize_scratch` for
    ///   `D <= 64`, `O(D)` leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket
    ///   materialize runs — `1M` first materialization measures `~72.8 ms` unreserved vs `~37.7 ms`
    ///   reserved monotonic / `~51.3–54.9 ms` reserved scrambled, sparse `random_wide`, and outlier;
    ///   `100k`: `~4.44 ms` unreserved vs `~1.51 ms` reserved monotonic / `~2.36 ms` reserved
    ///   scrambled — or if live pairs exceed `reserved_mark_pair_capacity`; deferred in `O(1)` on
    ///   positioned lines until transitioning to position-less), with subsequent top operations in
    ///   worst-case `O(log D)`.
    ///
    /// Updates tracked position and resting hashes incrementally (when `pos_count == 1`) and
    /// preserves [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid fill sizes, an off-mark replacement order on a dirty
    /// synced position-less line, or arithmetic overflow.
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

        let Some(line_idx) = self.lines.get_idx(old_ord.instrument_id) else {
            return Err(RiskError::InvalidInput(
                "on_fill target instrument not present in cache",
            ));
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if let Some(next_ord) = new_ord
            && old_line.pos_count == 0
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
            && (next_ord.mark_price_ticks, next_ord.index_price_ticks) != (mark, index)
        {
            return Err(RiskError::InvalidInput(
                "cannot apply off-mark resting order to a synced position-less line",
            ));
        }
        let old_rh = Self::resting_entry_hash(old_ord);
        let Some((old_node_idx, matched_exact)) =
            self.find_resting_node_with_hash(line_idx, old_ord, old_rh)
        else {
            return Err(RiskError::InvalidInput(
                "on_fill target order not present in cache",
            ));
        };
        let old_eff_pair = if !matched_exact
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
        {
            (mark, index)
        } else {
            (old_ord.mark_price_ticks, old_ord.index_price_ticks)
        };
        let new_rh = new_ord.map(Self::resting_entry_hash);
        let mut line = old_line;

        line.remove_resting_order_checked(self.tier_table.cash_quantum, old_ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_sub(old_rh);
        let emptied_before_replace = line.buys_lots == 0 && line.sells_lots == 0;
        if let Some(next_ord) = new_ord {
            line.apply_resting_order_checked(self.tier_table.cash_quantum, next_ord)?;
            if let Some(rh) = new_rh {
                line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
            }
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
        if line.pos_count == 0 {
            line.pos_mark_unknown = line.q_lots != 0;
        }
        line.reducing_buys = if line.q_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if line.q_lots > 0 { line.sells_lots } else { 0 };

        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };

        self.commit_line_delta(old_ord.instrument_id, Some(&old_line), line)?;
        if let Some(cur_line_idx) = self.lines.get_idx(old_ord.instrument_id) {
            self.decrement_resting_node(cur_line_idx, old_node_idx, matched_exact);
            let l = *self.lines.get_by_idx(cur_line_idx);
            if l.buys_lots == 0 && l.sells_lots == 0 {
                self.lines.resting_marks_dirty[cur_line_idx] = false;
                self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
                self.lines.shape_indexed[cur_line_idx] = false;
                self.free_line_mark_heap(cur_line_idx);
                self.lines.posless_top_pair[cur_line_idx] = (0, 0);
                self.lines.posless_top_count[cur_line_idx] = 0;
                self.lines.posless_total_orders[cur_line_idx] = 0;
            } else {
                if emptied_before_replace && let Some(next_ord) = new_ord {
                    self.lines.resting_marks_dirty[cur_line_idx] = false;
                    self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
                    self.lines.shape_indexed[cur_line_idx] = false;
                    self.free_line_mark_heap(cur_line_idx);
                    self.lines.posless_top_pair[cur_line_idx] =
                        (next_ord.mark_price_ticks, next_ord.index_price_ticks);
                    self.lines.posless_top_count[cur_line_idx] = 1;
                    self.lines.posless_total_orders[cur_line_idx] = 1;
                } else {
                    let defer_materialize = !l.is_positionless();
                    let new_ord_pair = new_ord.map(|n| (n.mark_price_ticks, n.index_price_ticks));
                    if new_ord_pair != Some(old_eff_pair) {
                        if self.lines.posless_heap_root[cur_line_idx] == EMPTY_NODE
                            && self.lines.posless_top_count[cur_line_idx] == 0
                            && self.lines.posless_total_orders[cur_line_idx] > 0
                        {
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                        } else if self.lines.posless_heap_root[cur_line_idx] == EMPTY_NODE
                            && new_ord_pair
                                .is_some_and(|np| np >= self.lines.posless_top_pair[cur_line_idx])
                        {
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                        } else {
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                        }
                    }
                }
                if let Some(next_ord) = new_ord {
                    let rh = new_rh.unwrap_or_else(|| Self::resting_entry_hash(next_ord));
                    self.insert_resting_node_with_hash(cur_line_idx, *next_ord, rh);
                }
                if l.is_positionless() {
                    let mut updated = l;
                    let bump_epoch = self
                        .apply_positionless_transition_mark_or_stale(&mut updated, cur_line_idx);
                    if updated != l {
                        self.commit_line_delta(old_ord.instrument_id, Some(&l), updated)?;
                    }
                    if bump_epoch {
                        self.marks_epoch = self.marks_epoch.wrapping_add(1);
                    }
                }
            }
        }
        self.built = true;
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if (old_line.pos_count == 0 && old_line.kind != InstrumentKind::Spot)
            || old_line.pos_count > 1
        {
            self.positions_snapshot_dirty = true;
        }
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_sub(old_rh);
        if let Some(rh) = new_rh {
            self.tracked_resting_hash = self.tracked_resting_hash.wrapping_add(rh);
        } else {
            self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        }
        Ok(())
    }

    /// Incrementally updates signed `position_lots` for an instrument already present in the cache.
    ///
    /// Setting `position_lots = 0` keeps the `PositionEntry` in the cache (`pos_count` unchanged,
    /// retaining the position mark) for hosts that keep zero-lot entries in their `positions`
    /// slice. Hosts that drop zero-lot entries from their slice must call
    /// [`Self::remove_position`] instead.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `instrument` is absent and `position_lots != 0`, or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_position(
        &mut self,
        instrument: InstrumentId,
        position_lots: i64,
    ) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            if position_lots == 0 {
                return Ok(());
            }
            return Err(RiskError::InvalidInput(
                "unknown instrument in on_position; use on_position_entry or rebuild",
            ));
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        let mut line = old_line;
        line.q_lots = position_lots;
        line.reducing_buys = if position_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if position_lots > 0 {
            line.sells_lots
        } else {
            0
        };
        let mut bump_epoch = false;
        if old_line.pos_count == 0 {
            if position_lots == 0 {
                line.pos_mark_unknown = false;
                if line.buys_lots > 0 || line.sells_lots > 0 {
                    bump_epoch =
                        self.apply_positionless_transition_mark_or_stale(&mut line, line_idx);
                }
            } else {
                line.pos_mark_unknown = true;
            }
        }
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };

        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if bump_epoch {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if (old_line.pos_count == 0 && position_lots != 0) || old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally upserts a [`PositionEntry`] into the cache, adjusting totals by delta.
    ///
    /// Setting `pos.position_lots = 0` keeps the `PositionEntry` in the cache (`pos_count = 1`,
    /// retaining the position mark) for hosts that keep zero-lot entries in their `positions`
    /// slice. Hosts that drop zero-lot entries from their slice must call
    /// [`Self::remove_position`] when closing a position.
    ///
    /// Mark/index refreshes on lines with resting orders must go through
    /// [`Self::on_mark_with_losses`]: if resting orders exist on `pos.instrument_id` and `pos`
    /// changes `(mark_price_ticks, index_price_ticks)`, the line is marked `orders_stale = true`
    /// (failing closed until refreshed via [`Self::on_mark_with_losses`] or re-applying orders)
    /// and [`Self::marks_epoch`] is incremented without altering the resting synced mark.
    ///
    /// Updates `tracked_positions_hash` incrementally (when `pos_count <= 1`) and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark, on
    /// mutating contract terms (`kind`, `lot_size`, `contract_num`, `contract_den`, `tick_size`)
    /// while resting orders exist, or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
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
        let ph = Self::position_entry_hash(pos);
        let existing = self.lines.get(pos.instrument_id).copied();
        let has_resting = existing.is_some_and(|l| l.buys_lots > 0 || l.sells_lots > 0);
        let mark_changed = existing.is_some_and(|old_line| {
            pos.mark_price_ticks != old_line.mark_price_ticks
                || pos.index_price_ticks != old_line.index_price_ticks
        });
        if let Some(old_line) = existing
            && has_resting
            && (pos.kind != old_line.kind
                || pos.lot_size != old_line.lot_size
                || pos.contract_num != old_line.contract_num
                || pos.contract_den != old_line.contract_den
                || pos.tick_size != old_line.tick_size)
        {
            return Err(RiskError::InvalidInput(
                "on_position_entry cannot mutate contract terms while resting orders exist",
            ));
        }
        let old_pos_count = existing.map_or(0, |l| l.pos_count);
        let old_ph = existing.map_or(0, |l| l.pos_entry_hash);
        let mut line = existing.unwrap_or_else(|| LineAggregate::from_position(pos, ph));
        line.kind = pos.kind;
        line.q_lots = pos.position_lots;
        line.basis_quanta = pos.basis_quanta;
        line.mark_price_ticks = pos.mark_price_ticks;
        line.index_price_ticks = pos.index_price_ticks;
        line.lot_size = pos.lot_size;
        line.contract_num = pos.contract_num;
        line.contract_den = pos.contract_den;
        line.tick_size = pos.tick_size;
        line.pos_entry_hash = ph;
        line.pos_count = 1;
        line.pos_mark_unknown = false;
        if has_resting && mark_changed {
            line.orders_stale = true;
        }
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
        if has_resting && mark_changed {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        if old_pos_count == 1 {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_ph)
                .wrapping_add(ph);
        } else if old_pos_count == 0 {
            self.tracked_positions_len = self.tracked_positions_len.saturating_add(1);
            self.tracked_positions_hash = self.tracked_positions_hash.wrapping_add(ph);
        } else {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally removes a [`PositionEntry`] for `instrument` when a host drops closed or
    /// zero-lot position entries from its `positions` slice.
    ///
    /// - If `instrument` is absent or has `pos_count == 0`, returns `Ok(())`.
    /// - If `pos_count == 1` and no resting orders remain, removes the instrument line.
    /// - If `pos_count == 1` and resting orders remain, transitions the line to position-less
    ///   (`pos_count = 0, q_lots = 0`), resolves position-less mark tracking from the live
    ///   resting orders (running the one-off iterative `materialize_line_mark_heap` balanced AVL
    ///   build — `O(R_line + D)` monotonic, pairwise-disjoint block concatenation, or budgeted `2..=65`-way
    ///   streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for `5..=65` runs
    ///   applies a small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort check and monitors
    ///   sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with `d`/sparsity-aware `log2`
    ///   thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on abort performs an early
    ///   abort (`<= 12.5%` emitted -> full sample sort + AVL link) or suffix-preserving late abort
    ///   (`> 12.5%` emitted -> preserves the emitted AVL prefix while compacting/sample-sorting and
    ///   streaming only the unconsumed suffix) — or worst-case `O(R_line + D log D)` via dense-mark
    ///   shift-bucket fast path and per-cache salted SplitMix64 smooth padded Eytzinger (`2..=256`)
    ///   sample sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard +
    ///   16-lane intrusive gather + L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs)
    ///   on `(mark, index)` using exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit
    ///   spans (and `<= 512` L1 cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit
    ///   shifted keys with recursive radix tie-breaking for `> 64`-bit spans when full scratch
    ///   (`leaf_u64_tmp` + `radix_hist`, reserved when capacity `> 8,192` pairs) is
    ///   available, falling back to `sort_unstable_by_key` over `leaf_u64` when only `leaf_u64` is
    ///   reserved for `<= 8,192` pairs, `<= 16 KiB` caller stack in release builds and
    ///   `<= 32 KiB` in debug builds — only if top-mark tracking was deferred
    ///   on a mixed-mark positioned line; `0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::reserve_resting_capacity_with_mark_pairs`] is
    ///   sized, whereas unreserved `materialize_scratch` sizes lazily (`0 B` for `D <= 64`, `O(D)`
    ///   leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket materialize runs) and
    ///   `1M` first materialization
    ///   measures `~72.8 ms` vs `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` reserved scrambled,
    ///   sparse `random_wide`, and outlier;
    ///   the `O(log D)` intrusive `64 B` AVL constant factor applies to positioned lines carrying
    ///   multiple distinct `(mark, index)` pairs just as it does to position-less lines, trading a
    ///   modest mean constant factor for worst-case `O(log D)` bounds and `O(1)` position closes),
    ///   and (when
    ///   `!orders_stale && !resting_marks_dirty`) updates the line mark to the lexicographic
    ///   maximum across those live resting orders, or marks `orders_stale = true` if a dirty line
    ///   holds mixed or off-mark resting orders.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `pos_count > 1` (multiple [`PositionEntry`] rows
    /// share `instrument`; caller must `rebuild`), or [`RiskError::ArithmeticOverflow`] on `i128`
    /// overflow.
    pub fn remove_position(&mut self, instrument: InstrumentId) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            return Ok(());
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if old_line.pos_count == 0 {
            return Ok(());
        }
        if old_line.pos_count > 1 {
            return Err(RiskError::InvalidInput(
                "cannot remove_position incrementally when multiple PositionEntry rows share an instrument; use rebuild",
            ));
        }

        let mut line = old_line;
        let has_resting = old_line.buys_lots > 0 || old_line.sells_lots > 0;
        line.pos_count = 0;
        line.q_lots = 0;
        line.basis_quanta = 0;
        line.pos_entry_hash = 0;
        line.reducing_buys = 0;
        line.reducing_sells = 0;
        line.pos_mark_unknown = false;
        let bump_epoch = if has_resting {
            self.apply_positionless_transition_mark_or_stale(&mut line, line_idx)
        } else {
            line.orders_stale = false;
            false
        };

        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if bump_epoch {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        self.tracked_positions_len = self.tracked_positions_len.saturating_sub(1);
        self.tracked_positions_hash = self
            .tracked_positions_hash
            .wrapping_sub(old_line.pos_entry_hash);
        Ok(())
    }

    /// Incrementally refreshes `(mark_ticks, index_ticks)` for `instrument` and adjusts totals
    /// by delta.
    ///
    /// If the line has resting order lots (`buys_lots > 0 || sells_lots > 0`) and `mark_ticks`
    /// or `index_ticks` changed, marks the line's resting order losses as stale so
    /// [`Self::evaluate_cached`] fails closed until refreshed via [`Self::on_mark_with_losses`]
    /// or by re-applying orders.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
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
        let Some(old_line) = self.lines.get(instrument).copied() else {
            return Ok(());
        };
        if old_line.kind != InstrumentKind::Option && mark_ticks == 0 {
            return Err(RiskError::InvalidInput(
                "mark_ticks must be positive for non-option instruments",
            ));
        }
        let mark_changed =
            mark_ticks != old_line.mark_price_ticks || index_ticks != old_line.index_price_ticks;
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        if mark_changed && (old_line.buys_lots > 0 || old_line.sells_lots > 0) {
            line.orders_stale = true;
        }
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally refreshes `(mark_ticks, index_ticks)` together with updated resting order
    /// loss sums (`new_frag_loss_sum`, `new_raw_loss_pos_sum`) for `instrument`, clearing any
    /// resting-order staleness flag set by [`Self::on_mark`].
    ///
    /// **Contract:** Calling `on_mark_with_losses` certifies that every resting record on
    /// `instrument` has been repriced to `(mark_ticks, index_ticks)` (otherwise call
    /// [`Self::rebuild`]). Calling it on a clean/stale position-less line with mixed resting marks
    /// fails closed with [`RiskError::InvalidInput`].
    ///
    /// Note on dirty-line shape-fallback and mark-pair free complexity:
    /// - Marking a line dirty does not pre-build shape chains; the first dirty-line shape-fallback
    ///   lookup (`remove_order` / `on_fill`) per line per rebuild pays a one-off `O(R_line)` scan
    ///   (`0` heap allocations when [`Self::reserve_resting_capacity`] is sized; allocates on
    ///   unreserved caches), while all subsequent lookups on that line are `O(1)`.
    /// - If the line has accumulated a mark-pair AVL tree (`D_line` distinct `(mark, index)` pairs
    ///   placed since the previous sync, including positioned lines carrying multiple distinct
    ///   quote marks), `on_mark_with_losses` frees that line's tree in `free_line_mark_heap` with
    ///   `0` heap allocations and zero `mark_pair_hash` recomputation via `BUCKET_HEAD_TAG`: a bulk
    ///   `memset` reset (`O(buckets)`) or dense sequential zero-hash arena reset (`O(D_line)`) when
    ///   the line owns all active mark-pair nodes, a linear sequential arena scan (`O(D_arena)`) in
    ///   multi-line books (`~40.8 µs p50` / `~45.2 µs` Criterion at `D = 10k` and `~397.1 µs p50` /
    ///   `~463.1 µs` Criterion at `D = 100k` on cold multi-line arenas), or a single-pass `O(D_line)`
    ///   zero-hash intrusive preorder unlink on sparse multi-line arenas — amortized `O(1)` per
    ///   distinct pair placed since the previous sync.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-option `mark_ticks == 0` or a position-less
    /// line with mixed resting marks, or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_mark_with_losses(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
        new_frag_loss_sum: i128,
        new_raw_loss_pos_sum: i128,
    ) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            return Ok(());
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if old_line.kind != InstrumentKind::Option && mark_ticks == 0 {
            return Err(RiskError::InvalidInput(
                "mark_ticks must be positive for non-option instruments",
            ));
        }
        if old_line.pos_count == 0
            && old_line.q_lots == 0
            && (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && self.lines.posless_top_count[line_idx] < self.lines.posless_total_orders[line_idx]
        {
            return Err(RiskError::InvalidInput(
                "cannot call on_mark_with_losses on a position-less line with mixed resting marks",
            ));
        }
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        line.frag_loss_sum = new_frag_loss_sum;
        line.raw_loss_pos_sum = new_raw_loss_pos_sum;
        line.orders_stale = false;
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && let Some(line_idx) = self.lines.get_idx(instrument)
        {
            self.lines.resting_marks_dirty[line_idx] = true;
            self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Known {
                mark: mark_ticks,
                index: index_ticks,
            };
            self.bump_line_sync_epoch(line_idx);
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (mark_ticks, index_ticks);
            self.lines.posless_top_count[line_idx] = self.lines.posless_total_orders[line_idx];
            self.resting_snapshot_dirty = true;
        }
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    #[inline]
    fn on_mark_single_line_in_place(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
        new_losses: Option<(i128, i128)>,
        new_pos_entry_hash: Option<u64>,
        new_rest_entry_hash: Option<u64>,
    ) -> Result<(), RiskError> {
        let Some(old_line) = self.lines.get(instrument).copied() else {
            return Ok(());
        };
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        if let Some((frag_sum, raw_sum)) = new_losses {
            line.frag_loss_sum = frag_sum;
            line.raw_loss_pos_sum = raw_sum;
            line.orders_stale = false;
        }
        if let Some(ph) = new_pos_entry_hash {
            line.pos_entry_hash = ph;
        }
        if let Some(rh) = new_rest_entry_hash {
            line.rest_entry_hash = rh;
        }
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if new_losses.is_some()
            && (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && let Some(line_idx) = self.lines.get_idx(instrument)
        {
            self.lines.resting_marks_dirty[line_idx] = true;
            self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Known {
                mark: mark_ticks,
                index: index_ticks,
            };
            self.bump_line_sync_epoch(line_idx);
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (mark_ticks, index_ticks);
            self.lines.posless_top_count[line_idx] = self.lines.posless_total_orders[line_idx];
            if new_rest_entry_hash.is_none() {
                self.resting_snapshot_dirty = true;
            }
        }
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        Ok(())
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    fn fast_eval_line_worst_case_req(
        &self,
        side: Side,
        q: i128,
        buys: i128,
        sells: i128,
        frag_loss_sum: i128,
        raw_loss_pos_sum: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, i128)> {
        let (im_b, im_s) = match side {
            Side::Buy => {
                let q_plus_b = q.checked_add(buys)?;
                let im_b = self
                    .tier_table
                    .im_for_lots(
                        q_plus_b,
                        existing_line.mark_price_ticks,
                        existing_line.lot_size,
                        existing_line.contract_num,
                        existing_line.contract_den,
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
                        existing_line.mark_price_ticks,
                        existing_line.lot_size,
                        existing_line.contract_num,
                        existing_line.contract_den,
                    )
                    .ok()?;
                (existing_line.im_b, im_s)
            }
        };
        let im = existing_line.im0.max(im_b).max(im_s);
        let dv = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => frag_loss_sum,
            FeeTreatment::Adr0014 => raw_loss_pos_sum,
        };
        Some((im, existing_line.mm0, dv))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn fast_eval_line_all_filled_req(
        &self,
        new_lots: i128,
        cash_buy_net: i128,
        cash_sell_net: i128,
        value_new: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, i128)> {
        let (im, mm) = self
            .tier_table
            .margin_for_lots(
                new_lots,
                existing_line.mark_price_ticks,
                existing_line.lot_size,
                existing_line.contract_num,
                existing_line.contract_den,
            )
            .ok()?;
        let dv = cash_buy_net
            .checked_add(cash_sell_net)?
            .checked_add(value_new)?
            .checked_sub(existing_line.value_old)?;
        Some((im, mm, dv))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn fast_eval_non_spot_buy_line(
        &self,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, u128)> {
        let (buys_lots, sells_lots) = match cand.side {
            Side::Buy => (
                existing_line.buys_lots.checked_add(cand.qty_lots)?,
                existing_line.sells_lots,
            ),
            Side::Sell => (
                existing_line.buys_lots,
                existing_line.sells_lots.checked_add(cand.qty_lots)?,
            ),
        };
        let frag_loss_sum = existing_line.frag_loss_sum.checked_add(cand_frag_loss)?;
        let raw_loss_pos_sum = if cand_raw_loss > 0 {
            existing_line.raw_loss_pos_sum.checked_add(cand_raw_loss)?
        } else {
            existing_line.raw_loss_pos_sum
        };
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
        let (cash_buy_net, cash_sell_net) = match cand.side {
            Side::Buy => (
                existing_line.cash_buy_net.checked_add(cm)?,
                existing_line.cash_sell_net,
            ),
            Side::Sell => (
                existing_line.cash_buy_net,
                existing_line.cash_sell_net.checked_add(cm)?,
            ),
        };

        let q = i128::from(existing_line.q_lots);
        let buys = i128::from(buys_lots);
        let sells = i128::from(sells_lots);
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
            existing_line.mark_price_ticks,
            existing_line.lot_size,
            existing_line.contract_num,
            existing_line.contract_den,
        )
        .ok()?;

        let (im_req, mm_req, dv) = if existing_line.kind == InstrumentKind::Spot {
            (0, 0, 0)
        } else {
            match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => self.fast_eval_line_worst_case_req(
                    cand.side,
                    q,
                    buys,
                    sells,
                    frag_loss_sum,
                    raw_loss_pos_sum,
                    existing_line,
                )?,
                FillSubsetSemantics::AllOrdersFilled => self.fast_eval_line_all_filled_req(
                    new_lots,
                    cash_buy_net,
                    cash_sell_net,
                    value_new,
                    existing_line,
                )?,
            }
        };

        let req = match self.semantics {
            FillSubsetSemantics::WorstCaseFillSubset => im_req.checked_add(dv)?,
            FillSubsetSemantics::AllOrdersFilled => im_req.checked_sub(dv)?,
        };
        let new_line_abs = cash_buy_net
            .unsigned_abs()
            .saturating_add(cash_sell_net.unsigned_abs())
            .saturating_add(value_new.unsigned_abs())
            .saturating_add(existing_line.value_old.unsigned_abs())
            .saturating_add(dv.unsigned_abs())
            .saturating_add(im_req.unsigned_abs())
            .saturating_add(mm_req.unsigned_abs());
        Some((existing_line.res_quanta, req, new_line_abs))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    fn fast_eval_with_line(
        &self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
        baseline_res: i128,
        baseline_req: i128,
        baseline_abs: u128,
        existing_line: &LineAggregate,
    ) -> Option<(bool, i128, i128)> {
        if self.bad_count != 0 {
            return None;
        }

        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };

        let (new_line_res, new_line_req, new_line_abs) = if cand.kind == InstrumentKind::Spot
            && cand.side == Side::Buy
        {
            let res = existing_line.res_quanta.checked_add(cand_res)?;
            (res, existing_line.req_line, existing_line.line_abs)
        } else {
            self.fast_eval_non_spot_buy_line(cand, cand_frag_loss, cand_raw_loss, existing_line)?
        };

        let proj_res = self
            .total_res
            .checked_sub(baseline_res)?
            .checked_add(new_line_res)?;
        let proj_req = self
            .total_req_lines
            .checked_sub(baseline_req)?
            .checked_add(new_line_req)?;

        let total_abs = collateral_quanta
            .unsigned_abs()
            .saturating_add(proj_res.unsigned_abs())
            .saturating_add(extra_lhs_fee.unsigned_abs())
            .saturating_add(self.abs_sum.saturating_sub(baseline_abs))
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

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    fn fast_eval_candidate_on_cache(
        &self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
    ) -> Option<(bool, i128, i128)> {
        if let Some(line) = self.lines.get(cand.instrument_id) {
            self.fast_eval_with_line(
                collateral_quanta,
                cand,
                cand_frag_loss,
                cand_raw_loss,
                cand_res,
                cand_fee_lhs,
                line.res_quanta,
                line.req_line,
                line.line_abs,
                line,
            )
        } else {
            let empty = LineAggregate::from_candidate(cand);
            self.fast_eval_with_line(
                collateral_quanta,
                cand,
                cand_frag_loss,
                cand_raw_loss,
                cand_res,
                cand_fee_lhs,
                0,
                0,
                0,
                &empty,
            )
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fast_eval_differing_mark_overlay(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
        line_idx: usize,
    ) -> Result<Option<(bool, i128, i128)>, RejectReason> {
        let stored_line = self.lines.get_by_idx(line_idx);
        let has_resting = stored_line.buys_lots > 0 || stored_line.sells_lots > 0;
        if let Some(memo) = self.lines.overlay_memos[line_idx]
            && memo.line_rev == stored_line.rev
            && memo.mark_price_ticks == cand.mark_price_ticks
            && memo.index_price_ticks == cand.index_price_ticks
            && memo.has_resting_orders == has_resting
        {
            let fee_ok = if !memo.used_fee_model {
                true
            } else {
                matches!(
                    (memo.fee_identity, fee_model.schedule_identity()),
                    (Some(cached_id), Some(current_id)) if cached_id == current_id
                )
            };
            if fee_ok {
                return Ok(self.fast_eval_with_line(
                    collateral_quanta,
                    cand,
                    cand_frag_loss,
                    cand_raw_loss,
                    cand_res,
                    cand_fee_lhs,
                    stored_line.res_quanta,
                    stored_line.req_line,
                    stored_line.line_abs,
                    &memo.overlaid_line,
                ));
            }
        }

        let stored_copy = *stored_line;
        let mut overlaid = stored_copy;
        overlaid.mark_price_ticks = cand.mark_price_ticks;
        overlaid.index_price_ticks = cand.index_price_ticks;
        let used_fee_model = if has_resting {
            let scan = self.scan_indexed_line_resting_at_mark(
                line_idx,
                &stored_copy,
                cand.mark_price_ticks,
                cand.index_price_ticks,
                fee_model,
            )?;
            match scan {
                LineRestingScan::Matched(patch) => {
                    overlaid.frag_loss_sum = patch.frag_loss_sum;
                    overlaid.raw_loss_pos_sum = patch.raw_loss_pos_sum;
                    patch.used_fee_model
                }
                LineRestingScan::Mismatch | LineRestingScan::Overflow => return Ok(None),
            }
        } else {
            false
        };
        if Self::recompute_line_with(
            &self.tier_table,
            self.semantics,
            self.fee_treatment,
            &mut overlaid,
        )
        .is_err()
        {
            return Ok(None);
        }
        if !used_fee_model {
            self.lines.overlay_memos[line_idx] = Some(LineOverlayMemo {
                line_rev: stored_copy.rev,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                has_resting_orders: has_resting,
                used_fee_model: false,
                fee_identity: None,
                overlaid_line: overlaid,
            });
        } else if let Some(fee_id) = fee_model.schedule_identity() {
            self.lines.overlay_memos[line_idx] = Some(LineOverlayMemo {
                line_rev: stored_copy.rev,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                has_resting_orders: has_resting,
                used_fee_model: true,
                fee_identity: Some(fee_id),
                overlaid_line: overlaid,
            });
        } else {
            self.lines.overlay_memos[line_idx] = None;
            self.stats.overlay_unmemoizable_misses =
                self.stats.overlay_unmemoizable_misses.saturating_add(1);
        }
        Ok(self.fast_eval_with_line(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
            stored_copy.res_quanta,
            stored_copy.req_line,
            stored_copy.line_abs,
            &overlaid,
        ))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    fn fast_eval_candidate_with_overlay(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
    ) -> Result<Option<(bool, i128, i128)>, RejectReason> {
        if self.bad_count != 0 {
            return Ok(None);
        }
        let empty;
        let (baseline_res, baseline_req, baseline_abs, existing_line): (
            i128,
            i128,
            u128,
            &LineAggregate,
        ) = if let Some(line_idx) = self.lines.get_idx(cand.instrument_id) {
            let stored_line = self.lines.get_by_idx(line_idx);
            let mark_differs = stored_line.mark_price_ticks != cand.mark_price_ticks
                || stored_line.index_price_ticks != cand.index_price_ticks;
            if mark_differs && !Self::line_terms_differ(stored_line, cand) {
                return self.fast_eval_differing_mark_overlay(
                    collateral_quanta,
                    cand,
                    fee_model,
                    cand_frag_loss,
                    cand_raw_loss,
                    cand_res,
                    cand_fee_lhs,
                    line_idx,
                );
            }
            (
                stored_line.res_quanta,
                stored_line.req_line,
                stored_line.line_abs,
                stored_line,
            )
        } else {
            empty = LineAggregate::from_candidate(cand);
            (0, 0, 0, &empty)
        };

        Ok(self.fast_eval_with_line(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
            baseline_res,
            baseline_req,
            baseline_abs,
            existing_line,
        ))
    }

    /// Evaluates candidate admission using only the incrementally maintained cache state
    /// (without re-passing `positions`/`resting` slices).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on invalid order terms or when resting order losses
    /// are stale after [`Self::on_mark`], or [`RejectReason::ArithmeticOverflow`] if
    /// `bad_count > 0` or `ABS >= 2^126`.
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
        if self.stale_lines_count > 0 {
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

    #[inline]
    fn validate_candidate(cand: &NewOrderInput) -> Result<(), RejectReason> {
        if cand.lot_size == 0
            || cand.contract_num == 0
            || cand.contract_den == 0
            || cand.tick_size == 0
            || (cand.kind != InstrumentKind::Option && cand.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }
        Ok(())
    }

    #[inline]
    fn line_terms_differ(existing: &LineAggregate, cand: &NewOrderInput) -> bool {
        existing.kind != cand.kind
            || existing.lot_size != cand.lot_size
            || existing.contract_num != cand.contract_num
            || existing.contract_den != cand.contract_den
            || existing.tick_size != cand.tick_size
    }

    fn step_line_resting_acc(
        acc: &mut LineRestingAcc,
        ctx: &LineRestingScanCtx<'_>,
        ord: &RestingOrderExposure,
        multiplicity: u32,
        fee_model: &dyn FeeModel,
    ) -> Result<core::ops::ControlFlow<LineRestingScan>, RejectReason> {
        use core::ops::ControlFlow;
        let existing = ctx.existing;
        let mark_ticks = ctx.mark_ticks;
        let index_ticks = ctx.index_ticks;
        let cash_quantum = ctx.cash_quantum;
        if ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }
        if ord.kind != existing.kind
            || ord.lot_size != existing.lot_size
            || ord.contract_num != existing.contract_num
            || ord.contract_den != existing.contract_den
            || ord.tick_size != existing.tick_size
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }
        if ctx.require_matching_order_marks
            && (ord.mark_price_ticks != mark_ticks || ord.index_price_ticks != index_ticks)
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }

        let mult_u64 = u64::from(multiplicity);
        let mult_i128 = i128::from(multiplicity);

        if ctx.compute_hash {
            acc.rest_entry_hash = acc
                .rest_entry_hash
                .wrapping_add(Self::resting_entry_hash(ord).wrapping_mul(mult_u64));
        }
        let Some(total_qty) = ord.qty_lots.checked_mul(mult_u64) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        match ord.side {
            Side::Buy => {
                let Some(next) = acc.buys_lots.checked_add(total_qty) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.buys_lots = next;
            }
            Side::Sell => {
                let Some(next) = acc.sells_lots.checked_add(total_qty) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.sells_lots = next;
            }
        }

        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            let Some(total_res) = ord.res_quanta.checked_mul(mult_i128) else {
                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
            };
            let Some(next_res) = acc.res_quanta.checked_add(total_res) else {
                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
            };
            acc.res_quanta = next_res;
            return Ok(ControlFlow::Continue(()));
        }

        let Ok(cash_move_one) = Self::order_cash_signed_cq(
            cash_quantum,
            ord.side,
            ord.qty_lots,
            ord.limit_price_ticks,
            ord.lot_size,
            ord.contract_num,
            ord.contract_den,
        ) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(cash_move) = cash_move_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        match ord.side {
            Side::Buy => {
                let Some(next) = acc.cash_buy_net.checked_add(cash_move) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.cash_buy_net = next;
            }
            Side::Sell => {
                let Some(next) = acc.cash_sell_net.checked_add(cash_move) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.cash_sell_net = next;
            }
        }

        let (fl_one, rl_one) = if ctx.allow_stored_order_losses
            && ord.mark_price_ticks == mark_ticks
            && ord.index_price_ticks == index_ticks
        {
            (ord.frag_loss_quanta, ord.raw_loss_quanta)
        } else {
            let is_spot_buy = ord.kind == InstrumentKind::Spot && ord.side == Side::Buy;
            let qty_i128 = i128::from(ord.qty_lots);
            match ctx.fee_treatment {
                FeeTreatment::Adr0014 => {
                    // Under Adr0014, resting-order risk terms depend only on per-lot mark delta
                    // (`fl = max(0, qty * d_lot)`, `rl = qty * d_lot`) and never touch `fee_model`.
                    let d_lot = if let Some(cached) = acc.last_terms
                        && cached.side == ord.side
                        && cached.limit_price_ticks == ord.limit_price_ticks
                    {
                        cached.d_lot
                    } else {
                        let (d_lot, _) = match per_lot_mark_delta_and_principal(
                            ord.side,
                            ord.limit_price_ticks,
                            mark_ticks,
                            ord.lot_size,
                            ord.contract_num,
                            ord.contract_den,
                            cash_quantum,
                        ) {
                            Ok(v) => v,
                            Err(RiskError::InvalidInput(_) | RiskError::InvalidConfig(_)) => {
                                return Err(RejectReason::InvalidState);
                            }
                            Err(_) => return Ok(ControlFlow::Break(LineRestingScan::Overflow)),
                        };
                        acc.last_terms = Some(CachedPerLotTerms {
                            side: ord.side,
                            limit_price_ticks: ord.limit_price_ticks,
                            d_lot,
                            fee_ind: 0,
                            pos_per_lot: 0,
                            spot_buy_per_lot_res: 0,
                        });
                        d_lot
                    };
                    let Some(raw_d_order) = qty_i128.checked_mul(d_lot) else {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    };
                    let fl = if is_spot_buy || raw_d_order <= 0 {
                        0
                    } else {
                        raw_d_order
                    };
                    (fl, raw_d_order)
                }
                FeeTreatment::RestingFeesIncluded => {
                    acc.used_fee_model = true;
                    let terms = if let Some(cached) = acc.last_terms
                        && cached.side == ord.side
                        && cached.limit_price_ticks == ord.limit_price_ticks
                    {
                        cached
                    } else {
                        let (d_lot, principal_per_lot) = match per_lot_mark_delta_and_principal(
                            ord.side,
                            ord.limit_price_ticks,
                            mark_ticks,
                            ord.lot_size,
                            ord.contract_num,
                            ord.contract_den,
                            cash_quantum,
                        ) {
                            Ok(v) => v,
                            Err(RiskError::InvalidInput(_) | RiskError::InvalidConfig(_)) => {
                                return Err(RejectReason::InvalidState);
                            }
                            Err(_) => return Ok(ControlFlow::Break(LineRestingScan::Overflow)),
                        };
                        let fee_ind = fee_model
                            .max_fee_per_lot_index_independent(
                                ord.instrument_id,
                                ord.side,
                                ord.limit_price_ticks,
                            )
                            .map_err(|_| RejectReason::InvalidState)?;
                        let spot_buy_per_lot_res = if is_spot_buy {
                            let Some(v) = principal_per_lot.checked_add(fee_ind) else {
                                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                            };
                            v
                        } else {
                            0
                        };
                        let pos_per_lot = if is_spot_buy {
                            0
                        } else {
                            let sell_bound = match ord.side {
                                Side::Buy => SellFeeBound::NonIncreasing,
                                Side::Sell => match acc.cached_sell_bound {
                                    Some(b) => b,
                                    None => {
                                        let b = fee_model.sell_fee_bound(ord.instrument_id);
                                        acc.cached_sell_bound = Some(b);
                                        b
                                    }
                                },
                            };
                            let combined = match (ord.side, sell_bound) {
                                (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => {
                                    d_lot.checked_add(fee_ind)
                                }
                                (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => {
                                    let Ok(cq_i128) = i128::try_from(cash_quantum) else {
                                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                                    };
                                    d_lot
                                        .checked_add(fee_ind)
                                        .and_then(|v| v.checked_add(cq_i128))
                                }
                                (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => {
                                    let opt = fee_model
                                        .certified_max_loss_plus_fee_per_lot(
                                            ord.instrument_id,
                                            Side::Sell,
                                            ord.limit_price_ticks,
                                            mark_ticks,
                                            index_ticks,
                                        )
                                        .map_err(|_| RejectReason::InvalidState)?;
                                    Some(opt.ok_or(RejectReason::FeeUncertified)?)
                                }
                            };
                            let Some(per_lot_combined_signed) = combined else {
                                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                            };
                            if per_lot_combined_signed > 0 {
                                per_lot_combined_signed
                            } else {
                                0
                            }
                        };
                        let t = CachedPerLotTerms {
                            side: ord.side,
                            limit_price_ticks: ord.limit_price_ticks,
                            d_lot,
                            fee_ind,
                            pos_per_lot,
                            spot_buy_per_lot_res,
                        };
                        acc.last_terms = Some(t);
                        t
                    };
                    if qty_i128.checked_mul(terms.fee_ind).is_none() {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    }
                    if is_spot_buy && qty_i128.checked_mul(terms.spot_buy_per_lot_res).is_none() {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    }
                    let Some(raw_d_order) = qty_i128.checked_mul(terms.d_lot) else {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    };
                    let fl = if is_spot_buy {
                        0
                    } else {
                        let Some(v) = qty_i128.checked_mul(terms.pos_per_lot) else {
                            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                        };
                        v
                    };
                    (fl, raw_d_order)
                }
            }
        };

        let Some(fl) = fl_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(next_frag) = acc.frag_loss_sum.checked_add(fl) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        acc.frag_loss_sum = next_frag;
        let raw_pos_one = if rl_one > 0 { rl_one } else { 0 };
        let Some(raw_pos) = raw_pos_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(next_raw) = acc.raw_loss_pos_sum.checked_add(raw_pos) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        acc.raw_loss_pos_sum = next_raw;
        Ok(ControlFlow::Continue(()))
    }

    fn finish_line_resting_acc(acc: LineRestingAcc, existing: &LineAggregate) -> LineRestingScan {
        if acc.buys_lots != existing.buys_lots
            || acc.sells_lots != existing.sells_lots
            || acc.res_quanta != existing.res_quanta
            || acc.cash_buy_net != existing.cash_buy_net
            || acc.cash_sell_net != existing.cash_sell_net
        {
            return LineRestingScan::Mismatch;
        }
        LineRestingScan::Matched(LineRestingPatch {
            frag_loss_sum: acc.frag_loss_sum,
            raw_loss_pos_sum: acc.raw_loss_pos_sum,
            rest_entry_hash: acc.rest_entry_hash,
            used_fee_model: acc.used_fee_model,
        })
    }

    fn scan_indexed_line_resting_at_mark(
        &self,
        line_idx: usize,
        existing: &LineAggregate,
        mark_ticks: u128,
        index_ticks: u128,
        fee_model: &dyn FeeModel,
    ) -> Result<LineRestingScan, RejectReason> {
        let mut acc = LineRestingAcc::default();
        let ctx = LineRestingScanCtx {
            existing,
            mark_ticks,
            index_ticks,
            cash_quantum: self.tier_table.cash_quantum,
            fee_treatment: self.fee_treatment,
            require_matching_order_marks: false,
            allow_stored_order_losses: !self.lines.resting_marks_dirty[line_idx],
            compute_hash: false,
        };
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let node = &self.resting_arena[cur as usize];
            if let core::ops::ControlFlow::Break(early) = Self::step_line_resting_acc(
                &mut acc,
                &ctx,
                &node.ord,
                node.total_mult(),
                fee_model,
            )? {
                return Ok(early);
            }
            cur = node.line_next;
        }
        Ok(Self::finish_line_resting_acc(acc, existing))
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_line_resting_at_mark(
        &self,
        resting: &[RestingOrderExposure],
        existing: &LineAggregate,
        mark_ticks: u128,
        index_ticks: u128,
        fee_model: &dyn FeeModel,
        require_matching_order_marks: bool,
        compute_hash: bool,
    ) -> Result<LineRestingScan, RejectReason> {
        let mut acc = LineRestingAcc::default();
        let ctx = LineRestingScanCtx {
            existing,
            mark_ticks,
            index_ticks,
            cash_quantum: self.tier_table.cash_quantum,
            fee_treatment: self.fee_treatment,
            require_matching_order_marks,
            allow_stored_order_losses: true,
            compute_hash,
        };
        for ord in resting {
            if ord.instrument_id != existing.instrument_id {
                continue;
            }
            if let core::ops::ControlFlow::Break(early) =
                Self::step_line_resting_acc(&mut acc, &ctx, ord, 1, fee_model)?
            {
                return Ok(early);
            }
        }
        Ok(Self::finish_line_resting_acc(acc, existing))
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, using an explicit host `state_version` for O(1) staleness detection
    /// and falling back to `oracle` when out of domain (**I5**).
    ///
    /// - **Version-matched fast path (`O(1)` for equal marks and per-line memoized overlays, zero
    ///   slice hashing):** when the cache is built, has no stale lines (`stale_lines_count == 0`),
    ///   and its tracked version equals `state_version`, slice hashing is skipped entirely. If
    ///   `cand`'s `(mark_price_ticks, index_price_ticks)` differs from the cached line and
    ///   contract terms match, `cand`'s mark/index is applied as a non-mutating single-evaluation
    ///   overlay without mutating cached lines or triggering a `rebuild`:
    ///   - when the line has no resting orders, or under [`FeeTreatment::Adr0014`] (where resting
    ///     losses depend only on per-lot mark deltas and never touch `fee_model`), the overlay is
    ///     `O(1)` on repeat evaluations via the per-line memo regardless of
    ///     [`FeeModel::schedule_identity`], and the first miss scans only that instrument's
    ///     `R_line` resting orders in `O(R_line)` (not `O(R_total)`);
    ///   - under [`FeeTreatment::RestingFeesIncluded`] when resting orders require fee-model
    ///     repricing, the first candidate-mark overlay at `(instrument, mark, index)` scans only
    ///     that line's resting orders in `O(R_line)` via the per-line doubly-linked multiset
    ///     resting index (even after [`Self::on_mark_with_losses`] or single-line mark patches,
    ///     which mark the line dirty in `O(1)` so nodes are repriced from
    ///     `(side, qty_lots, limit_price_ticks)` without scanning the full `resting` slice) and
    ///     memoizes per line if and only if
    ///     [`FeeModel::schedule_identity`] returns `Some(id)` (so repeat evaluations with matching
    ///     `(line_rev, mark, index, id)` run in `O(1)` even across mutations or alternating
    ///     evaluations on other instruments); fee models returning `None` (the default) increment
    ///     [`CacheStats::overlay_unmemoizable_misses`] and recompute conservatively in `O(R_line)`
    ///     on every differing-mark evaluation.
    /// - **Version-bumped single-instrument mark patch (`O(P + R)`, zero `rebuild`):** when
    ///   `state_version` advances, before falling back to a full `rebuild`, the cache checks
    ///   the `(positions, resting)` hashes modulo `cand.instrument_id`; if only
    ///   `cand.instrument_id`'s host slice mark/index/resting-losses moved (all other
    ///   instruments, lots, terms, and slice lengths unchanged), only that line is patched
    ///   in-place and `state_version` is recorded without rebuilding.
    /// - **Constant-time mark updates across version bumps (`O(1)`):** hosts that apply
    ///   incremental mark/loss updates via [`Self::on_mark_with_losses`] (or [`Self::on_mark`]
    ///   when no resting orders exist) followed by [`Self::ack_state_version`] stay on the
    ///   `O(1)` version-matched fast path on every tick with zero slice hashing and zero rebuilds.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_candidate_versioned(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        state_version: u64,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        Self::validate_candidate(cand)?;

        let version_ok = self.built
            && self.stale_lines_count == 0
            && self.tracked_state_version == Some(state_version);

        if !version_ok {
            if self.try_patch_candidate_from_slices(positions, resting, cand, fee_model)? {
                self.tracked_state_version = Some(state_version);
            } else {
                self.stats.deferred = self.stats.deferred.saturating_add(1);
                self.rebuild(positions, resting, state_version);
            }
        } else if let Some(existing) = self.lines.get(cand.instrument_id)
            && Self::line_terms_differ(existing, cand)
        {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            self.rebuild(positions, resting, state_version);
        }

        self.evaluate_candidate_inner(
            collateral_quanta,
            positions,
            resting,
            cand,
            fee_model,
            oracle,
        )
    }

    fn try_patch_candidate_from_slices(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
    ) -> Result<bool, RejectReason> {
        if !self.built
            || self.stale_lines_count > 0
            || self.positions_snapshot_dirty
            || self.resting_snapshot_dirty
            || positions.len() != self.tracked_positions_len
            || resting.len() != self.tracked_resting_len
        {
            return Ok(false);
        }

        let r_hash = Self::resting_sum_hash(resting);
        let p_hash = Self::positions_sum_hash(positions);
        let r_changed = r_hash != self.tracked_resting_hash;
        let p_changed = p_hash != self.tracked_positions_hash;

        if !r_changed && !p_changed {
            if let Some(existing) = self.lines.get(cand.instrument_id)
                && Self::line_terms_differ(existing, cand)
            {
                return Ok(false);
            }
            return Ok(true);
        }

        let Some(existing) = self.lines.get(cand.instrument_id).copied() else {
            return Ok(false);
        };
        if Self::line_terms_differ(&existing, cand) {
            return Ok(false);
        }

        let new_pos_hash = if p_changed {
            if existing.pos_count != 1 {
                return Ok(false);
            }
            let new_pos = PositionEntry {
                instrument_id: cand.instrument_id,
                kind: existing.kind,
                position_lots: existing.q_lots,
                basis_quanta: existing.basis_quanta,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                lot_size: existing.lot_size,
                contract_num: existing.contract_num,
                contract_den: existing.contract_den,
                tick_size: existing.tick_size,
            };
            let new_ph = Self::position_entry_hash(&new_pos);
            let expected_p_hash = self
                .tracked_positions_hash
                .wrapping_sub(existing.pos_entry_hash)
                .wrapping_add(new_ph);
            if p_hash != expected_p_hash {
                return Ok(false);
            }
            Some(new_ph)
        } else {
            None
        };

        let mark_differs = existing.mark_price_ticks != cand.mark_price_ticks
            || existing.index_price_ticks != cand.index_price_ticks;

        if r_changed {
            if existing.buys_lots == 0 && existing.sells_lots == 0 {
                return Ok(false);
            }
            if !p_changed && existing.pos_count > 0 && mark_differs {
                return Ok(false);
            }
            match self.scan_line_resting_at_mark(
                resting,
                &existing,
                cand.mark_price_ticks,
                cand.index_price_ticks,
                fee_model,
                true,
                true,
            )? {
                LineRestingScan::Matched(patch) => {
                    let expected_r_hash = self
                        .tracked_resting_hash
                        .wrapping_sub(existing.rest_entry_hash)
                        .wrapping_add(patch.rest_entry_hash);
                    if r_hash != expected_r_hash {
                        return Ok(false);
                    }
                    self.stats.deferred = self.stats.deferred.saturating_add(1);
                    if self
                        .on_mark_single_line_in_place(
                            cand.instrument_id,
                            cand.mark_price_ticks,
                            cand.index_price_ticks,
                            Some((patch.frag_loss_sum, patch.raw_loss_pos_sum)),
                            new_pos_hash,
                            Some(patch.rest_entry_hash),
                        )
                        .is_err()
                    {
                        return Ok(false);
                    }
                    if let Some(line_idx) = self.lines.get_idx(cand.instrument_id) {
                        self.free_line_resting_nodes(line_idx);
                        let line_snap = *self.lines.get_by_idx(line_idx);
                        if !line_snap.accum_bad {
                            for ord in resting {
                                if ord.instrument_id == cand.instrument_id {
                                    let rh = Self::resting_entry_hash(ord);
                                    let _ = self.posless_add_order_lazy(
                                        line_idx,
                                        (ord.mark_price_ticks, ord.index_price_ticks),
                                        1,
                                    );
                                    self.insert_resting_node_with_hash(line_idx, *ord, rh);
                                }
                            }
                        }
                    }
                    if p_changed {
                        self.tracked_positions_hash = p_hash;
                    }
                    self.tracked_resting_hash = r_hash;
                    return Ok(true);
                }
                LineRestingScan::Mismatch | LineRestingScan::Overflow => return Ok(false),
            }
        }

        if mark_differs {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            if self
                .on_mark_single_line_in_place(
                    cand.instrument_id,
                    cand.mark_price_ticks,
                    cand.index_price_ticks,
                    None,
                    new_pos_hash,
                    None,
                )
                .is_err()
            {
                return Ok(false);
            }
            if p_changed {
                self.tracked_positions_hash = p_hash;
            }
            return Ok(true);
        }

        if let Some(ph) = new_pos_hash {
            if let Some(line_mut) = self.lines.get_mut(cand.instrument_id) {
                line_mut.pos_entry_hash = ph;
                line_mut.rev = line_mut.rev.wrapping_add(1);
                self.tracked_positions_hash = p_hash;
                return Ok(true);
            }
            return Ok(false);
        }

        Ok(true)
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, falling back to `oracle` otherwise (**I5**, ADR 0003 §4.A).
    ///
    /// Automatically detects stale cache snapshots against `(positions, resting)` or candidate
    /// line terms by hashing every field of `positions` and `resting`. When host slices moved
    /// only `cand.instrument_id`'s mark/index (and losses when resting orders moved), only that
    /// single line is patched in-place without a full `rebuild`. When only `cand`'s
    /// `(mark_price_ticks, index_price_ticks)` differs from the host slices and contract terms
    /// match, `cand`'s mark/index is applied as a non-mutating single-evaluation overlay
    /// (memoized per line across repeat evaluations with unchanged line revision whenever no
    /// fee-model repricing was needed — including all [`FeeTreatment::Adr0014`] lines — or
    /// [`FeeModel::schedule_identity`] returns `Some(id)`, and recomputed in `O(R_line)`
    /// otherwise while incrementing [`CacheStats::overlay_unmemoizable_misses`]) without mutating
    /// cached lines or tracked hashes.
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
        Self::validate_candidate(cand)?;

        if !self.try_patch_candidate_from_slices(positions, resting, cand, fee_model)? {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            self.rebuild(positions, resting, self.marks_epoch.wrapping_add(1));
        }

        self.evaluate_candidate_inner(
            collateral_quanta,
            positions,
            resting,
            cand,
            fee_model,
            oracle,
        )
    }

    fn evaluate_candidate_inner(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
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

        if let Some(res) = self.fast_eval_candidate_with_overlay(
            collateral_quanta,
            cand,
            fee_model,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
        )? {
            self.stats.answered = self.stats.answered.saturating_add(1);
            return Ok(res);
        }

        // Transparent fallback to full-precision oracle when ABS >= 2^126 or out-of-domain.
        // Uses reusable `fallback_resting_scratch` so oracle always sees `cand` with 0 allocs when warm.
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        let Some(oracle_impl) = oracle else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };
        let res_excluded = cand.kind == InstrumentKind::Spot && cand.side == Side::Buy;
        let cand_exp = RestingOrderExposure {
            instrument_id: cand.instrument_id,
            kind: cand.kind,
            side: cand.side,
            qty_lots: cand.qty_lots,
            limit_price_ticks: cand.limit_price_ticks,
            mark_price_ticks: cand.mark_price_ticks,
            index_price_ticks: cand.index_price_ticks,
            lot_size: cand.lot_size,
            contract_num: cand.contract_num,
            contract_den: cand.contract_den,
            tick_size: cand.tick_size,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            res_excluded,
            res_quanta: cand_res,
        };
        self.fallback_resting_scratch.clear();
        self.fallback_resting_scratch.extend_from_slice(resting);
        self.fallback_resting_scratch.push(cand_exp);
        let query = MarginQuery {
            account: self.account,
            collateral_quanta,
            fee_treatment: self.fee_treatment,
            positions,
            resting_orders: &self.fallback_resting_scratch,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::ZeroFeeModel;

    static UNIT_PERF_RWLOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

    #[cfg(not(debug_assertions))]
    fn unit_perf_write_guard() -> std::sync::RwLockWriteGuard<'static, ()> {
        UNIT_PERF_RWLOCK
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn unit_perf_read_guard() -> std::sync::RwLockReadGuard<'static, ()> {
        UNIT_PERF_RWLOCK
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn incremental_node_sizes_and_lazy_shape_arena_on_collapsed_rebuild() {
        let _read_guard = unit_perf_read_guard();
        assert_eq!(core::mem::size_of::<ShapeNode>(), 32);
        assert_eq!(core::mem::size_of::<RestingNode>(), 240);
        assert_eq!(core::mem::size_of::<MarkPairNode>(), 64);

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();

        let positions: Vec<PositionEntry> = (0..1_000_u64)
            .map(|i| PositionEntry {
                instrument_id: InstrumentId(i),
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: 1,
                basis_quanta: 0,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            })
            .collect();
        // 100,000 orders with 100 distinct placement marks per line collapsing to 1,000 shapes.
        let resting: Vec<RestingOrderExposure> = (0..100_000_usize)
            .map(|k| RestingOrderExposure {
                instrument_id: InstrumentId((k % 1_000) as u64),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 95,
                mark_price_ticks: 100 + ((k / 1_000) as u128),
                index_price_ticks: 100 + ((k / 1_000) as u128),
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 5 + ((k / 1_000) as i128),
                raw_loss_quanta: 5 + ((k / 1_000) as i128),
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();

        cache.rebuild(&positions, &resting, 1);
        // #134: clean rebuild builds ZERO ShapeNodes and allocates ZERO shape_arena/shape_buckets.
        assert_eq!(cache.shape_distinct_len, 0);
        assert_eq!(cache.shape_arena.capacity(), 0);
        assert_eq!(cache.shape_buckets.capacity(), 0);
        assert_eq!(cache.mark_pair_distinct_len, 0);
        assert_eq!(cache.mark_pair_arena.capacity(), 0);
        assert_eq!(cache.mark_pair_buckets.capacity(), 0);
        assert_eq!(cache.mark_pair_materialize_buf.capacity(), 0);
        assert_eq!(cache.materialize_scratch.allocated_bytes(), 0);

        // Dirty-line shape fallback lazily builds ONLY line 0's shape chain (1 shape).
        cache
            .on_mark_with_losses(InstrumentId(0), 105, 105, 1_000, 1_000)
            .unwrap();
        let synced_line0_ord = RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 95,
            mark_price_ticks: 105,
            index_price_ticks: 105,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 10,
            raw_loss_quanta: 10,
            res_excluded: false,
            res_quanta: 0,
        };
        cache.remove_order(&synced_line0_ord).unwrap();
        assert_eq!(cache.shape_distinct_len, 1);

        let cand = NewOrderInput {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            is_cancel: false,
        };
        assert!(
            cache
                .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                .is_ok()
        );

        // Verify exact byte footprint for reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024)
        // (< 300 MiB) and reserve_resting_capacity(1_000_000) (< 350 MiB).
        let mut reserved_bounded_1m = IncrementalAccountCache::new(
            AccountId(20),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        reserved_bounded_1m.reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024);
        let bounded_bytes = reserved_bounded_1m.resting_arena.capacity()
            * core::mem::size_of::<RestingNode>()
            + reserved_bounded_1m.resting_buckets.capacity() * core::mem::size_of::<u32>()
            + reserved_bounded_1m.shape_arena.capacity() * core::mem::size_of::<ShapeNode>()
            + reserved_bounded_1m.shape_buckets.capacity() * core::mem::size_of::<u32>()
            + reserved_bounded_1m.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>()
            + reserved_bounded_1m.mark_pair_buckets.capacity() * core::mem::size_of::<u32>()
            + reserved_bounded_1m.mark_pair_materialize_buf.capacity()
                * core::mem::size_of::<u32>()
            + reserved_bounded_1m.materialize_scratch.allocated_bytes();
        assert!(
            bounded_bytes < 300 * 1024 * 1024,
            "expected reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024) footprint < 300 MiB, got {bounded_bytes} B"
        );
        assert!(
            bounded_bytes < 285 * 1024 * 1024,
            "expected reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024) footprint < 285 MiB, got {bounded_bytes} B"
        );

        // Verify exact byte footprint for reserve_resting_capacity(1_000_000) and collapsed 1M rebuild.
        let mut reserved_1m = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        reserved_1m.reserve_resting_capacity(1_000_000);
        let reserved_r_arena_b =
            reserved_1m.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
        let reserved_r_buckets_b =
            reserved_1m.resting_buckets.capacity() * core::mem::size_of::<u32>();
        let reserved_s_arena_b =
            reserved_1m.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
        let reserved_s_buckets_b =
            reserved_1m.shape_buckets.capacity() * core::mem::size_of::<u32>();
        let reserved_mp_arena_b =
            reserved_1m.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>();
        let reserved_mp_buckets_b =
            reserved_1m.mark_pair_buckets.capacity() * core::mem::size_of::<u32>();
        let reserved_mp_buf_b =
            reserved_1m.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();
        let reserved_scratch_b = reserved_1m.materialize_scratch.allocated_bytes();
        let reserved_bytes = reserved_r_arena_b
            + reserved_r_buckets_b
            + reserved_s_arena_b
            + reserved_s_buckets_b
            + reserved_mp_arena_b
            + reserved_mp_buckets_b
            + reserved_mp_buf_b
            + reserved_scratch_b;
        assert!(
            reserved_bytes < 350 * 1024 * 1024,
            "expected reserve_resting_capacity(1_000_000) footprint < 350 MiB, got {reserved_bytes} B"
        );

        #[cfg(not(debug_assertions))]
        {
            let rest_1m_collapsed: Vec<RestingOrderExposure> = (0..1_000_000_usize)
                .map(|k| RestingOrderExposure {
                    instrument_id: InstrumentId((k % 1_000) as u64),
                    kind: InstrumentKind::LinearFutureOrPerp,
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 95,
                    mark_price_ticks: 100 + ((k / 1_000) as u128),
                    index_price_ticks: 100 + ((k / 1_000) as u128),
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 5 + ((k / 1_000) as i128),
                    raw_loss_quanta: 5 + ((k / 1_000) as i128),
                    res_excluded: false,
                    res_quanta: 0,
                })
                .collect();
            let mut c_col = IncrementalAccountCache::new(
                AccountId(3),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                LinearTierTable::flat(1_000, 500, 1).unwrap(),
            )
            .unwrap();
            c_col.rebuild(&positions, &rest_1m_collapsed, 1);
            assert_eq!(c_col.shape_distinct_len, 0);
            assert_eq!(c_col.shape_arena.capacity(), 0);
            let col_s_arena_b = c_col.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
            let col_s_buckets_b = c_col.shape_buckets.capacity() * core::mem::size_of::<u32>();
            let col_r_arena_b =
                c_col.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
            let col_r_buckets_b = c_col.resting_buckets.capacity() * core::mem::size_of::<u32>();
            let col_total_b = col_r_arena_b + col_r_buckets_b + col_s_arena_b + col_s_buckets_b;

            let rest_1m_distinct: Vec<RestingOrderExposure> = (0..1_000_000_usize)
                .map(|k| RestingOrderExposure {
                    instrument_id: InstrumentId((k % 1_000) as u64),
                    kind: InstrumentKind::LinearFutureOrPerp,
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 90 + ((k / 1_000) as u128),
                    mark_price_ticks: 100,
                    index_price_ticks: 100,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                })
                .collect();
            let mut c_dist = IncrementalAccountCache::new(
                AccountId(4),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                LinearTierTable::flat(1_000, 500, 1).unwrap(),
            )
            .unwrap();
            c_dist.rebuild(&positions, &rest_1m_distinct, 1);
            assert_eq!(c_dist.shape_distinct_len, 0);
            assert_eq!(c_dist.shape_arena.capacity(), 0);
            assert_eq!(c_dist.mark_pair_arena.capacity(), 0);
            assert_eq!(c_dist.mark_pair_buckets.capacity(), 0);
            assert_eq!(c_dist.mark_pair_materialize_buf.capacity(), 0);
            assert_eq!(c_dist.materialize_scratch.allocated_bytes(), 0);
            let dist_s_arena_b = c_dist.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
            let dist_s_buckets_b = c_dist.shape_buckets.capacity() * core::mem::size_of::<u32>();
            let dist_r_arena_b =
                c_dist.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
            let dist_r_buckets_b = c_dist.resting_buckets.capacity() * core::mem::size_of::<u32>();
            let dist_mp_arena_b =
                c_dist.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>();
            let dist_mp_buckets_b =
                c_dist.mark_pair_buckets.capacity() * core::mem::size_of::<u32>();
            let dist_mp_buf_b =
                c_dist.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();
            let dist_total_b = dist_r_arena_b
                + dist_r_buckets_b
                + dist_s_arena_b
                + dist_s_buckets_b
                + dist_mp_arena_b
                + dist_mp_buckets_b
                + dist_mp_buf_b;

            // #149/#148: unreserved 1M position-less distinct-mark rebuild keeps mark_pair_arena &
            // shape_arena completely unallocated (0 B) -> < 250 MiB (236.88 MiB).
            let mut c_posless_dist = IncrementalAccountCache::new(
                AccountId(5),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                LinearTierTable::flat(1_000, 500, 1).unwrap(),
            )
            .unwrap();
            c_posless_dist.rebuild(&[], &rest_1m_collapsed, 1);
            assert_eq!(c_posless_dist.shape_distinct_len, 0);
            assert_eq!(c_posless_dist.shape_arena.capacity(), 0);
            assert_eq!(c_posless_dist.mark_pair_distinct_len, 0);
            assert_eq!(c_posless_dist.mark_pair_arena.capacity(), 0);
            assert_eq!(c_posless_dist.mark_pair_buckets.capacity(), 0);
            assert_eq!(c_posless_dist.mark_pair_materialize_buf.capacity(), 0);
            assert_eq!(c_posless_dist.materialize_scratch.allocated_bytes(), 0);
            let posless_total_b = c_posless_dist.resting_arena.capacity()
                * core::mem::size_of::<RestingNode>()
                + c_posless_dist.resting_buckets.capacity() * core::mem::size_of::<u32>()
                + c_posless_dist.shape_arena.capacity() * core::mem::size_of::<ShapeNode>()
                + c_posless_dist.shape_buckets.capacity() * core::mem::size_of::<u32>()
                + c_posless_dist.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>()
                + c_posless_dist.mark_pair_buckets.capacity() * core::mem::size_of::<u32>()
                + c_posless_dist.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();

            assert!(
                col_total_b < 250 * 1024 * 1024,
                "expected collapsed 1M rebuild footprint < 250 MiB, got {col_total_b} B"
            );
            assert!(
                dist_total_b < 250 * 1024 * 1024,
                "expected distinct 1M rebuild footprint < 250 MiB, got {dist_total_b} B"
            );
            assert!(
                posless_total_b < 250 * 1024 * 1024,
                "expected position-less distinct-mark 1M rebuild footprint < 250 MiB, got {posless_total_b} B"
            );
        }
    }

    #[test]
    fn issue138_single_node_per_identical_record_and_u32_epoch_wrap() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers,
        )
        .unwrap();
        let pos = PositionEntry {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 10,
            basis_quanta: 1_000,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let ord = RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let resting = vec![ord; 1_000];
        cache.rebuild(&[pos], &resting, 1);
        assert_eq!(cache.resting_distinct_len, 1);

        for t in 0..2_100_u64 {
            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            cache.ack_state_version(2 + t);
            cache.remove_order(&ord).unwrap();
            cache.apply_order(&ord).unwrap();
        }
        assert_eq!(cache.resting_distinct_len, 1);

        // Simulate u32::MAX wrap on line 0: all cur_mult becomes stale_mult and epoch resets to 1.
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.lines.resting_sync_epoch[line_idx] = u32::MAX;
        let node_idx = cache.lines.resting_heads[line_idx];
        cache.resting_arena[node_idx as usize].sync_epoch = u32::MAX;
        cache.resting_arena[node_idx as usize].cur_mult = 400;
        cache.resting_arena[node_idx as usize].stale_mult = 600;
        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.resting_sync_epoch[line_idx], 1);
        let node = &cache.resting_arena[node_idx as usize];
        assert_eq!(node.sync_epoch, 0);
        assert_eq!(node.cur_mult, 0);
        assert_eq!(node.stale_mult, 1_000);
        assert_eq!(node.total_mult(), 1_000);
        cache.remove_order(&ord).unwrap();
        assert_eq!(cache.resting_arena[node_idx as usize].total_mult(), 999);
    }

    #[test]
    fn issue139_r12_01_2node_promote_collapse_and_issue152_deferred_state() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity_with_mark_pairs(1_024, 16);

        let uniform: Vec<RestingOrderExposure> = (0..500_usize)
            .map(|i| RestingOrderExposure {
                instrument_id: InstrumentId(0),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 50 + (i as u128),
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();
        cache.rebuild(&[], &uniform, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_eq!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
        assert_eq!(cache.lines.posless_top_count[line_idx], 500);
        assert_eq!(cache.lines.posless_total_orders[line_idx], 500);
        assert_eq!(cache.mark_pair_distinct_len, 0);

        // Adding a higher-mark quote promotes to a 2-node pairing heap in O(1), then collapses cleanly.
        let quote_hi = RestingOrderExposure {
            limit_price_ticks: 60,
            mark_price_ticks: 101,
            index_price_ticks: 101,
            ..uniform[0]
        };
        cache.apply_order(&quote_hi).unwrap();
        assert_ne!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
        assert_eq!(cache.mark_pair_distinct_len, 2);
        assert_eq!(cache.lines.posless_top_pair[line_idx], (101, 101));
        assert_eq!(cache.lines.posless_top_count[line_idx], 1);
        assert_eq!(cache.lines.posless_total_orders[line_idx], 501);

        cache.remove_order(&quote_hi).unwrap();
        assert_eq!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
        assert_eq!(cache.mark_pair_distinct_len, 0);
        assert_eq!(cache.lines.posless_top_pair[line_idx], (100, 100));
        assert_eq!(cache.lines.posless_top_count[line_idx], 500);
        assert_eq!(cache.lines.posless_total_orders[line_idx], 500);

        // Positioned mixed-mark rebuild defers materialization until remove_position.
        let pos = PositionEntry {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 5,
            basis_quanta: 0,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let mixed: Vec<RestingOrderExposure> = (0..100_usize)
            .map(|i| RestingOrderExposure {
                mark_price_ticks: 100 + (i as u128),
                index_price_ticks: 100 + (i as u128),
                ..uniform[0]
            })
            .collect();
        let mut pos_cache = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        pos_cache.rebuild(&[pos], &mixed, 1);
        let p_line = pos_cache.lines.get_idx(InstrumentId(0)).unwrap();
        pos_cache.remove_order(&mixed[99]).unwrap();
        assert_eq!(pos_cache.lines.posless_heap_root[p_line], EMPTY_NODE);
        assert_eq!(pos_cache.lines.posless_top_count[p_line], 0);
        assert_eq!(pos_cache.lines.posless_total_orders[p_line], 99);
        assert_eq!(pos_cache.mark_pair_distinct_len, 0);

        // Transitioning to position-less materializes once and resolves top_pair == (198, 198).
        pos_cache.on_position(InstrumentId(0), 0).unwrap();
        pos_cache.remove_position(InstrumentId(0)).unwrap();
        let p_line = pos_cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_ne!(pos_cache.lines.posless_heap_root[p_line], EMPTY_NODE);
        assert_eq!(pos_cache.lines.posless_top_pair[p_line], (198, 198));
        assert_eq!(pos_cache.lines.posless_top_count[p_line], 1);
        assert_eq!(pos_cache.lines.posless_total_orders[p_line], 99);
        assert_eq!(pos_cache.lines.get_by_idx(p_line).mark_price_ticks, 198);
    }

    #[test]
    fn issue154_checked_bucket_capacity_and_try_reserve_bounds() {
        let _read_guard = unit_perf_read_guard();
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(0),
            Some(INITIAL_RESTING_BUCKETS)
        );
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(1_024),
            Some(2_048)
        );
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(MAX_RESERVABLE_NODES + 1),
            None
        );
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(u32::MAX as usize),
            None
        );
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(usize::MAX / 2),
            None
        );
        assert_eq!(
            IncrementalAccountCache::checked_bucket_capacity_for(usize::MAX),
            None
        );

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(9),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        cache
            .try_reserve_resting_capacity_with_mark_pairs(64, 16)
            .unwrap();
        assert_eq!(cache.reserved_resting_capacity, 64);
        assert_eq!(cache.reserved_mark_pair_capacity, 16);

        // Out-of-range reservations fail cleanly and preserve prior reservation counts.
        assert!(matches!(
            cache.try_reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            cache.try_reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            cache.try_reserve_resting_capacity_with_mark_pairs(u32::MAX as usize, 0),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            cache.try_reserve_resting_capacity_with_mark_pairs(0, u32::MAX as usize),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            cache.try_reserve_resting_capacity(usize::MAX / 2),
            Err(RiskError::InvalidInput(_))
        ));
        assert_eq!(cache.reserved_resting_capacity, 64);
        assert_eq!(cache.reserved_mark_pair_capacity, 16);

        // Infallible wrappers ignore out-of-range requests without panicking or mutating state.
        cache.reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2);
        cache.reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0);
        cache.reserve_resting_capacity(usize::MAX / 2);
        assert_eq!(cache.reserved_resting_capacity, 64);
        assert_eq!(cache.reserved_mark_pair_capacity, 16);
    }

    #[test]
    fn issue161_n14_01_try_reserve_order_and_failure_atomicity() {
        let _read_guard = unit_perf_read_guard();
        let unfilled = IncrementalAccountCache::try_reserve_unfilled_buckets(256).unwrap();
        assert_eq!(unfilled.len(), 0);
        assert!(unfilled.capacity() >= 256);

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let make_order = |limit: u128, mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 2,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let cand = NewOrderInput {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 95,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 101,
            index_price_ticks: 101,
            tick_size: 1,
            is_cancel: false,
        };

        let init_cache = |tiers: &LinearTierTable| {
            let mut c = IncrementalAccountCache::new(
                AccountId(7),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            c.try_reserve_resting_capacity_with_mark_pairs(32, 16)
                .unwrap();
            c.rebuild(&[], &[make_order(90, 100), make_order(92, 101)], 1);
            c
        };

        // 1. Exact reservation order: all arenas & scratch buffer -> all bucket reserves -> fill & rehash.
        let mut ordered = init_cache(&tiers);
        let baseline = ordered
            .evaluate_cached(1_000_000, &cand, &ZeroFeeModel)
            .unwrap();
        let mut trace = Vec::new();
        ordered
            .try_reserve_resting_capacity_with_mark_pairs_inner(256, 128, None, Some(&mut trace))
            .unwrap();
        assert_eq!(
            trace,
            vec![
                ReserveStep::RestingArena,
                ReserveStep::ShapeArena,
                ReserveStep::MarkPairArena,
                ReserveStep::MarkPairMaterializeBuf,
                ReserveStep::MarkPairMaterializeScratch,
                ReserveStep::RestingBucketsReserve,
                ReserveStep::ShapeBucketsReserve,
                ReserveStep::MarkPairBucketsReserve,
                ReserveStep::BucketsFillAndRehash,
            ]
        );
        assert_eq!(ordered.reserved_resting_capacity, 256);
        assert_eq!(ordered.reserved_mark_pair_capacity, 128);
        assert_eq!(
            ordered
                .evaluate_cached(1_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            baseline
        );

        // 2. Failing on any arena/buffer step never allocates or replaces any bucket table,
        //    and failing on any bucket step preserves live state, bounds, and bucket tables.
        for fail_step in [
            ReserveStep::RestingArena,
            ReserveStep::ShapeArena,
            ReserveStep::MarkPairArena,
            ReserveStep::MarkPairMaterializeBuf,
            ReserveStep::MarkPairMaterializeScratch,
            ReserveStep::RestingBucketsReserve,
            ReserveStep::ShapeBucketsReserve,
            ReserveStep::MarkPairBucketsReserve,
        ] {
            let mut c = init_cache(&tiers);
            let rb_ptr = c.resting_buckets.as_ptr();
            let rb_len = c.resting_buckets.len();
            let rb_cap = c.resting_buckets.capacity();
            let sb_ptr = c.shape_buckets.as_ptr();
            let sb_len = c.shape_buckets.len();
            let sb_cap = c.shape_buckets.capacity();
            let mb_ptr = c.mark_pair_buckets.as_ptr();
            let mb_len = c.mark_pair_buckets.len();
            let mb_cap = c.mark_pair_buckets.capacity();
            let mut step_trace = Vec::new();
            let res = c.try_reserve_resting_capacity_with_mark_pairs_inner(
                256,
                128,
                Some(fail_step),
                Some(&mut step_trace),
            );
            assert!(
                matches!(res, Err(RiskError::InvalidInput(_))),
                "expected Err at {fail_step:?}, got {res:?}"
            );
            assert!(
                !step_trace.contains(&ReserveStep::BucketsFillAndRehash),
                "bucket fill ran despite failure at {fail_step:?}: {step_trace:?}"
            );
            if matches!(
                fail_step,
                ReserveStep::RestingArena
                    | ReserveStep::ShapeArena
                    | ReserveStep::MarkPairArena
                    | ReserveStep::MarkPairMaterializeBuf
                    | ReserveStep::MarkPairMaterializeScratch
            ) {
                assert!(
                    !step_trace.contains(&ReserveStep::RestingBucketsReserve)
                        && !step_trace.contains(&ReserveStep::ShapeBucketsReserve)
                        && !step_trace.contains(&ReserveStep::MarkPairBucketsReserve),
                    "bucket reservation attempted despite arena failure at {fail_step:?}: {step_trace:?}"
                );
            }
            assert_eq!(c.reserved_resting_capacity, 32);
            assert_eq!(c.reserved_mark_pair_capacity, 16);
            assert_eq!(c.resting_distinct_len, 2);
            assert_eq!(c.resting_buckets.as_ptr(), rb_ptr);
            assert_eq!(c.resting_buckets.len(), rb_len);
            assert_eq!(c.resting_buckets.capacity(), rb_cap);
            assert_eq!(c.shape_buckets.as_ptr(), sb_ptr);
            assert_eq!(c.shape_buckets.len(), sb_len);
            assert_eq!(c.shape_buckets.capacity(), sb_cap);
            assert_eq!(c.mark_pair_buckets.as_ptr(), mb_ptr);
            assert_eq!(c.mark_pair_buckets.len(), mb_len);
            assert_eq!(c.mark_pair_buckets.capacity(), mb_cap);
            assert_eq!(
                c.evaluate_cached(1_000_000, &cand, &ZeroFeeModel).unwrap(),
                baseline
            );
        }

        // 3. Overflow / limit failures on a populated cache leave bucket allocations untouched.
        let mut c = init_cache(&tiers);
        let rb_ptr = c.resting_buckets.as_ptr();
        let sb_ptr = c.shape_buckets.as_ptr();
        let mb_ptr = c.mark_pair_buckets.as_ptr();
        for (req_r, req_m) in [
            (MAX_RESERVABLE_NODES + 1, 0),
            (0, MAX_RESERVABLE_NODES + 1),
            (usize::MAX / 2, 128),
            (128, usize::MAX / 2),
        ] {
            assert!(matches!(
                c.try_reserve_resting_capacity_with_mark_pairs(req_r, req_m),
                Err(RiskError::InvalidInput(_))
            ));
            assert_eq!(c.resting_buckets.as_ptr(), rb_ptr);
            assert_eq!(c.shape_buckets.as_ptr(), sb_ptr);
            assert_eq!(c.mark_pair_buckets.as_ptr(), mb_ptr);
            assert_eq!(c.reserved_resting_capacity, 32);
            assert_eq!(c.reserved_mark_pair_capacity, 16);
            assert_eq!(
                c.evaluate_cached(1_000_000, &cand, &ZeroFeeModel).unwrap(),
                baseline
            );
        }
    }

    fn validate_avl_subtree(
        cache: &IncrementalAccountCache,
        line_u32: u32,
        node_idx: u32,
        expected_parent: u32,
        min_key: Option<(u128, u128)>,
        max_key: Option<(u128, u128)>,
    ) -> (isize, usize, u64, (u128, u128), u64) {
        let node = cache.mark_pair_arena[node_idx as usize];
        assert_eq!(node.line_idx(), line_u32);
        assert_eq!(node.avl_parent, expected_parent);
        assert!(node.count > 0);
        let key = (node.mark, node.index);
        if let Some(lo) = min_key {
            assert!(key > lo, "BST violation: {key:?} <= {lo:?}");
        }
        if let Some(hi) = max_key {
            assert!(key < hi, "BST violation: {key:?} >= {hi:?}");
        }
        let h = IncrementalAccountCache::mark_pair_hash(line_u32, node.mark, node.index);
        assert_eq!(
            cache.find_mark_pair_node(line_u32, node.mark, node.index, h),
            Some(node_idx),
            "hash lookup failed for node {node_idx} key={key:?}"
        );

        let (lh, l_cnt, l_sum, _, _) = if node.avl_left != EMPTY_NODE {
            validate_avl_subtree(cache, line_u32, node.avl_left, node_idx, min_key, Some(key))
        } else {
            (0, 0, 0, key, 0)
        };
        let (rh, r_cnt, r_sum, r_max_key, r_max_cnt) = if node.avl_right != EMPTY_NODE {
            validate_avl_subtree(
                cache,
                line_u32,
                node.avl_right,
                node_idx,
                Some(key),
                max_key,
            )
        } else {
            (0, 0, 0, key, node.count)
        };

        let expected_bf = rh - lh;
        assert!(
            (-1..=1).contains(&expected_bf),
            "AVL balance violation at node {node_idx} key={key:?}: lh={lh}, rh={rh}"
        );
        assert_eq!(
            i8::try_from(expected_bf).unwrap(),
            node.bf(),
            "AVL stored bf mismatch at node {node_idx} key={key:?}"
        );
        let height = 1 + lh.max(rh);
        let total_nodes = 1 + l_cnt + r_cnt;
        let total_count = node.count + l_sum + r_sum;
        (height, total_nodes, total_count, r_max_key, r_max_cnt)
    }

    fn validate_line_avl_state(
        cache: &IncrementalAccountCache,
        line_idx: usize,
        expected: &std::collections::BTreeMap<(u128, u128), u64>,
    ) {
        let root = cache.lines.posless_heap_root[line_idx];
        let exp_total: u64 = expected.values().sum();
        assert_eq!(cache.lines.posless_total_orders[line_idx], exp_total);
        if expected.is_empty() {
            assert_eq!(root, EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[line_idx], 0);
            assert_eq!(cache.lines.posless_top_count[line_idx], 0);
            return;
        }
        if expected.len() == 1 {
            assert_eq!(root, EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[line_idx], 0);
            let (&top_pair, &top_cnt) = expected.iter().next_back().unwrap();
            assert_eq!(cache.lines.posless_top_pair[line_idx], top_pair);
            assert_eq!(cache.lines.posless_top_count[line_idx], top_cnt);
            return;
        }
        assert_ne!(root, EMPTY_NODE);
        let line_u32 = u32::try_from(line_idx).unwrap();
        let (_, tree_nodes, tree_sum, max_key, max_cnt) =
            validate_avl_subtree(cache, line_u32, root, EMPTY_NODE, None, None);
        assert_eq!(tree_nodes, expected.len());
        assert_eq!(
            cache.lines.posless_heap_nodes[line_idx] as usize,
            tree_nodes
        );
        let sum_nodes: usize = cache
            .lines
            .posless_heap_nodes
            .iter()
            .map(|&n| n as usize)
            .sum();
        assert_eq!(sum_nodes, cache.mark_pair_distinct_len);
        assert_eq!(tree_sum, exp_total);
        let (&exp_top_pair, &exp_top_cnt) = expected.iter().next_back().unwrap();
        assert_eq!(max_key, exp_top_pair);
        assert_eq!(max_cnt, exp_top_cnt);
        assert_eq!(cache.lines.posless_top_pair[line_idx], exp_top_pair);
        assert_eq!(cache.lines.posless_top_count[line_idx], exp_top_cnt);
    }

    #[test]
    fn issue155_avl_tree_invariants_and_trending_anchor_stress() {
        let _read_guard = unit_perf_read_guard();
        // 1) Bit-packed MarkPairNode line_idx and balance factor round-trips.
        for line_id in [0_u32, 1, 1_000_000, LINE_IDX_MASK] {
            for bf in [-1_i8, 0, 1] {
                let mut node = MarkPairNode {
                    mark: 42,
                    index: 7,
                    count: 3,
                    line_idx_and_bf: line_id,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                };
                node.set_bf(bf);
                assert_eq!(node.line_idx(), line_id);
                assert_eq!(node.bf(), bf);
            }
        }

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);

        let dummy_ord = RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 50,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        // 2) Ascending + Descending + 2-child deletions + collapse verification.
        for ascending in [true, false] {
            cache.rebuild(&[], &[dummy_ord], 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            oracle.insert((100, 100), 1);

            for step in 1..=256_u128 {
                let m = if ascending { 200 + step } else { 1_000 - step };
                let pair = (m, m);
                let _ = cache.posless_add_order(line_idx, pair, 1);
                *oracle.entry(pair).or_insert(0) += 1;
                if step <= 32 || step % 16 == 0 {
                    validate_line_avl_state(&cache, line_idx, &oracle);
                }
            }

            // Explicitly delete root repeatedly (guaranteed 2-child deletions until <= 2 nodes).
            while oracle.len() > 2 {
                let root = cache.lines.posless_heap_root[line_idx];
                let r_node = cache.mark_pair_arena[root as usize];
                let key = (r_node.mark, r_node.index);
                let _ = cache.posless_remove_order(line_idx, key, false);
                let c = oracle.get_mut(&key).unwrap();
                *c -= 1;
                if *c == 0 {
                    oracle.remove(&key);
                }
                validate_line_avl_state(&cache, line_idx, &oracle);
            }

            // Delete remaining pairs down to empty.
            let rem: Vec<(u128, u128)> = oracle.keys().copied().collect();
            for key in rem {
                let _ = cache.posless_remove_order(line_idx, key, false);
                oracle.remove(&key);
                validate_line_avl_state(&cache, line_idx, &oracle);
            }
            assert_eq!(cache.mark_pair_distinct_len, 0);
        }

        // 3) 10,000+ deterministic PRNG mixed inserts, multiplicity increments, 2-child/root/top deletes.
        cache.rebuild(&[], &[dummy_ord], 2);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        oracle.insert((100, 100), 1);
        let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
        let mut live_keys: Vec<(u128, u128)> = vec![(100, 100)];

        for step in 0..10_500_u32 {
            rng = splitmix64(rng ^ u64::from(step));
            let do_insert = oracle.len() < 32 || (rng & 3) != 0 && oracle.len() < 400;
            if do_insert {
                let m = 1 + u128::from((rng >> 8) % 512);
                let idx = 1 + u128::from((rng >> 20) % 4);
                let pair = (m, idx);
                let _ = cache.posless_add_order(line_idx, pair, 1);
                let entry = oracle.entry(pair).or_insert(0);
                if *entry == 0 {
                    live_keys.push(pair);
                }
                *entry += 1;
            } else {
                let key = match (rng >> 4) % 4 {
                    0 => *oracle.keys().next_back().unwrap(), // top delete
                    1 => {
                        let root = cache.lines.posless_heap_root[line_idx];
                        if root != EMPTY_NODE {
                            let rn = cache.mark_pair_arena[root as usize];
                            (rn.mark, rn.index)
                        } else {
                            *oracle.keys().next().unwrap()
                        }
                    }
                    _ => {
                        let pick = (rng as usize) % live_keys.len();
                        live_keys[pick]
                    }
                };
                let _ = cache.posless_remove_order(line_idx, key, false);
                let c = oracle.get_mut(&key).unwrap();
                *c -= 1;
                if *c == 0 {
                    oracle.remove(&key);
                    let pos = live_keys.iter().position(|&k| k == key).unwrap();
                    live_keys.swap_remove(pos);
                }
            }
            if step % 25 == 0 || oracle.len() <= 4 {
                validate_line_avl_state(&cache, line_idx, &oracle);
            }
        }
        validate_line_avl_state(&cache, line_idx, &oracle);

        // 4) Q6-style trending anchor churn on both position-less and positioned lines, plus q_lots != 0 fill deferral.
        let pos = PositionEntry {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 5,
            basis_quanta: 0,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let make_perp = |limit: u128, mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let anchor = make_perp(50, 10_000_000);
        let base_orders: Vec<RestingOrderExposure> =
            (0..500_usize).map(|_i| make_perp(50, 5_000_000)).collect();

        for (positioned, apply_anchor_after_rebuild) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut c = IncrementalAccountCache::new(
                AccountId(2),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            c.reserve_resting_capacity_with_mark_pairs(2_048, 2_048);
            let mut live = base_orders.clone();
            if positioned {
                if apply_anchor_after_rebuild {
                    c.rebuild(&[pos], &live, 1);
                    c.apply_order(&anchor).unwrap();
                } else {
                    live.push(anchor);
                    c.rebuild(&[pos], &live, 1);
                }
            } else if apply_anchor_after_rebuild {
                c.rebuild(&[], &live, 1);
                c.apply_order(&anchor).unwrap();
            } else {
                live.push(anchor);
                c.rebuild(&[], &live, 1);
            }
            if apply_anchor_after_rebuild {
                live.push(anchor);
            }

            let mut cur_mark = 4_999_999_u128;
            for step in 0..1_000_usize {
                let idx = (step * 37) % 500;
                c.remove_order(&live[idx]).unwrap();
                let new_ord = make_perp(50 + ((step % 13) as u128), cur_mark);
                cur_mark -= 1;
                c.apply_order(&new_ord).unwrap();
                live[idx] = new_ord;
            }
            let l_idx = c.lines.get_idx(InstrumentId(0)).unwrap();
            if apply_anchor_after_rebuild {
                // Uniform rebuild + off-mark anchor promotes in O(1) to the 2-node AVL tree on
                // both position-less and positioned lines (#158).
                assert_ne!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
                let mut exp = std::collections::BTreeMap::new();
                for o in &live {
                    *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                        .or_insert(0) += 1;
                }
                validate_line_avl_state(&c, l_idx, &exp);
            } else {
                // Lazy mode stayed O(1) across falling churn while anchor remained untouched.
                assert_eq!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
                assert_eq!(
                    c.lines.posless_top_pair[l_idx],
                    (anchor.mark_price_ticks, anchor.index_price_ticks)
                );
                assert_eq!(c.lines.posless_top_count[l_idx], 1);
            }

            // Cancel anchor and check exact parity with fresh rebuild (AVL state when promoted or
            // position-less; deferred O(1) top_count == 0 only when removing unique lazy top on
            // a mixed-mark positioned line).
            c.remove_order(&anchor).unwrap();
            live.pop();
            if !positioned || apply_anchor_after_rebuild {
                let mut exp = std::collections::BTreeMap::new();
                for o in &live {
                    *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                        .or_insert(0) += 1;
                }
                validate_line_avl_state(&c, l_idx, &exp);
            } else {
                assert_eq!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
                assert_eq!(c.lines.posless_top_count[l_idx], 0);
                assert_eq!(c.mark_pair_distinct_len, 0);
            }
            let mut fresh = IncrementalAccountCache::new(
                AccountId(3),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            if positioned {
                fresh.rebuild(&[pos], &live, 1);
            } else {
                fresh.rebuild(&[], &live, 1);
            }
            let cand = NewOrderInput {
                instrument_id: InstrumentId(0),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 60,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                mark_price_ticks: 4_999_999,
                index_price_ticks: 4_999_999,
                tick_size: 1,
                is_cancel: false,
            };
            assert_eq!(
                c.evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap(),
                fresh
                    .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap()
            );

            // If positioned, transition back to position-less via remove_position and verify AVL tree + parity.
            if positioned {
                c.on_position(InstrumentId(0), 0).unwrap();
                c.remove_position(InstrumentId(0)).unwrap();
                let l_idx2 = c.lines.get_idx(InstrumentId(0)).unwrap();
                let mut exp = std::collections::BTreeMap::new();
                for o in &live {
                    *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                        .or_insert(0) += 1;
                }
                validate_line_avl_state(&c, l_idx2, &exp);
                fresh.rebuild(&[], &live, 1);
                assert_eq!(
                    c.evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    fresh
                        .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                        .unwrap()
                );
            }
        }

        // 5) Fill-opened q_lots != 0 (pos_count == 0) promotes in O(1) on uniform book (#158),
        //    while unique-top removal on a mixed-mark q_lots != 0 rebuild still defers until
        //    closing fill.
        let mut q_cache = IncrementalAccountCache::new(
            AccountId(4),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        q_cache.reserve_resting_capacity_with_mark_pairs(64, 64);
        let buy_open = make_perp(80, 100);
        let sell_close = RestingOrderExposure {
            side: Side::Sell,
            limit_price_ticks: 120,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            ..buy_open
        };
        let extra_hi = make_perp(81, 105);
        let extra_lo = make_perp(82, 95);
        q_cache.rebuild(&[], &[buy_open, sell_close], 1);
        q_cache.on_fill(&buy_open, None, 1).unwrap(); // q_lots: 0 -> +1
        q_cache.apply_order(&extra_hi).unwrap();
        q_cache.apply_order(&extra_lo).unwrap();
        let q_line = q_cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_ne!(q_cache.lines.posless_heap_root[q_line], EMPTY_NODE);
        assert_eq!(q_cache.lines.posless_top_pair[q_line], (105, 105));
        assert_eq!(q_cache.mark_pair_distinct_len, 3);

        // Closing fill returns q_lots: 1 -> 0 -> deletes 100 in O(log D) & updates line mark to 105.
        q_cache.on_fill(&sell_close, None, 1).unwrap();
        assert_ne!(q_cache.lines.posless_heap_root[q_line], EMPTY_NODE);
        assert_eq!(q_cache.lines.posless_top_pair[q_line], (105, 105));
        assert_eq!(q_cache.lines.get_by_idx(q_line).mark_price_ticks, 105);

        // Mixed-mark rebuild with q_lots != 0 defers when removing unique top, then materializes on closing fill.
        let top_mix = make_perp(83, 110);
        q_cache.rebuild(&[], &[buy_open, sell_close, extra_hi, extra_lo, top_mix], 2);
        q_cache.on_fill(&buy_open, None, 1).unwrap(); // q_lots: 0 -> +1
        q_cache.remove_order(&top_mix).unwrap();
        let q_line_mix = q_cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_eq!(q_cache.lines.posless_heap_root[q_line_mix], EMPTY_NODE);
        assert_eq!(q_cache.lines.posless_top_count[q_line_mix], 0);
        assert_eq!(q_cache.mark_pair_distinct_len, 0);
        q_cache.on_fill(&sell_close, None, 1).unwrap();
        assert_ne!(q_cache.lines.posless_heap_root[q_line_mix], EMPTY_NODE);
        assert_eq!(q_cache.lines.posless_top_pair[q_line_mix], (105, 105));
        assert_eq!(q_cache.lines.get_by_idx(q_line_mix).mark_price_ticks, 105);

        let mut fresh_q = IncrementalAccountCache::new(
            AccountId(5),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        fresh_q.rebuild(&[], &[extra_hi, extra_lo], 1);
        let cand_q = NewOrderInput {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 85,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 105,
            index_price_ticks: 105,
            tick_size: 1,
            is_cancel: false,
        };
        assert_eq!(
            q_cache
                .evaluate_cached(100_000_000, &cand_q, &ZeroFeeModel)
                .unwrap(),
            fresh_q
                .evaluate_cached(100_000_000, &cand_q, &ZeroFeeModel)
                .unwrap()
        );
    }

    fn assert_freshly_materialized_bf_only_neg1_or_0(
        cache: &IncrementalAccountCache,
        node_idx: u32,
    ) {
        if node_idx == EMPTY_NODE {
            return;
        }
        let node = cache.mark_pair_arena[node_idx as usize];
        assert!(
            node.bf() == -1 || node.bf() == 0,
            "expected freshly materialized node bf in {{-1, 0}}, got {}",
            node.bf()
        );
        assert_freshly_materialized_bf_only_neg1_or_0(cache, node.avl_left);
        assert_freshly_materialized_bf_only_neg1_or_0(cache, node.avl_right);
    }

    #[test]
    fn issue159_bottomup_avl_materialize_invariants() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let make_spot = |limit: u128, mark: u128, index: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        let mut sizes: Vec<usize> = (2..=65).collect();
        sizes.push(1_000);
        sizes.push(10_000);

        for &d in &sizes {
            for pattern in 0..3_u8 {
                let mut orders: Vec<RestingOrderExposure> = Vec::with_capacity(d + d / 4);
                let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
                for i in 0..d {
                    let key_idx = match pattern {
                        0 => i,
                        1 => d - 1 - i,
                        _ => ((i.wrapping_mul(2_654_435_761)) ^ (i >> 3)) % d,
                    };
                    let m = 100 + u128::try_from(key_idx).unwrap();
                    let idx = 50 + u128::try_from(key_idx % 7).unwrap();
                    let ord = make_spot(10 + u128::try_from(i % 19).unwrap(), m, idx);
                    orders.push(ord);
                    *oracle.entry((m, idx)).or_insert(0) += 1;
                }
                if pattern == 2 {
                    // Add duplicates + ensure exact `d` distinct keys exist.
                    for i in 0..d {
                        let m = 100 + u128::try_from(i).unwrap();
                        let idx = 50 + u128::try_from(i % 7).unwrap();
                        if !oracle.contains_key(&(m, idx)) {
                            let ord = make_spot(15, m, idx);
                            orders.push(ord);
                            *oracle.entry((m, idx)).or_insert(0) += 1;
                        }
                    }
                    let dup_m = 100_u128;
                    let dup_idx = 50_u128;
                    orders.push(make_spot(25, dup_m, dup_idx));
                    *oracle.entry((dup_m, dup_idx)).or_insert(0) += 1;
                }

                let mut cache = IncrementalAccountCache::new(
                    AccountId(1),
                    FillSubsetSemantics::WorstCaseFillSubset,
                    FeeTreatment::Adr0014,
                    tiers.clone(),
                )
                .unwrap();
                cache.rebuild(&[], &orders, 1);
                let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
                cache.materialize_line_mark_heap(line_idx);
                assert!(cache.mark_pair_materialize_buf.is_empty());

                validate_line_avl_state(&cache, line_idx, &oracle);
                assert_freshly_materialized_bf_only_neg1_or_0(
                    &cache,
                    cache.lines.posless_heap_root[line_idx],
                );

                // Post-materialization mutations: insert above, middle, below, and remove top + root.
                if d <= 65 || d == 1_000 {
                    let top_key = *oracle.keys().next_back().unwrap();
                    let hi = make_spot(11, top_key.0 + 10, top_key.1 + 10);
                    cache.apply_order(&hi).unwrap();
                    *oracle
                        .entry((hi.mark_price_ticks, hi.index_price_ticks))
                        .or_insert(0) += 1;
                    validate_line_avl_state(&cache, line_idx, &oracle);

                    let mid_mark = 100 + u128::try_from(d / 2).unwrap();
                    let mid = make_spot(12, mid_mark, 500);
                    cache.apply_order(&mid).unwrap();
                    *oracle
                        .entry((mid.mark_price_ticks, mid.index_price_ticks))
                        .or_insert(0) += 1;
                    validate_line_avl_state(&cache, line_idx, &oracle);

                    let lo = make_spot(13, 1, 1);
                    cache.apply_order(&lo).unwrap();
                    *oracle
                        .entry((lo.mark_price_ticks, lo.index_price_ticks))
                        .or_insert(0) += 1;
                    validate_line_avl_state(&cache, line_idx, &oracle);

                    cache.remove_order(&hi).unwrap();
                    let c = oracle
                        .get_mut(&(hi.mark_price_ticks, hi.index_price_ticks))
                        .unwrap();
                    *c -= 1;
                    if *c == 0 {
                        oracle.remove(&(hi.mark_price_ticks, hi.index_price_ticks));
                    }
                    validate_line_avl_state(&cache, line_idx, &oracle);
                }
            }
        }

        // Dirty Known line materialize: stale orders collapse to synced mark + fresh off-mark orders.
        let pos = PositionEntry {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 2,
            basis_quanta: 0,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let base: Vec<RestingOrderExposure> = (0..16_u128)
            .map(|i| RestingOrderExposure {
                kind: InstrumentKind::LinearFutureOrPerp,
                limit_price_ticks: 50 + i,
                ..make_spot(50 + i, 100, 100)
            })
            .collect();
        let mut dirty_cache = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        dirty_cache.rebuild(&[pos], &base, 1);
        dirty_cache
            .on_mark_with_losses(InstrumentId(0), 200, 200, 0, 0)
            .unwrap();
        for i in 0..8_u128 {
            dirty_cache
                .apply_order(&RestingOrderExposure {
                    kind: InstrumentKind::LinearFutureOrPerp,
                    limit_price_ticks: 80 + i,
                    ..make_spot(80 + i, 201 + i, 201 + i)
                })
                .unwrap();
        }
        let d_line = dirty_cache.lines.get_idx(InstrumentId(0)).unwrap();
        dirty_cache.materialize_line_mark_heap(d_line);
        let mut d_oracle = std::collections::BTreeMap::new();
        d_oracle.insert((200, 200), 16);
        for i in 0..8_u128 {
            d_oracle.insert((201 + i, 201 + i), 1);
        }
        validate_line_avl_state(&dirty_cache, d_line, &d_oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &dirty_cache,
            dirty_cache.lines.posless_heap_root[d_line],
        );
    }

    #[test]
    fn issue159_n15_01_sample_sort_mark_pairs_all_branches_and_avl_invariants() {
        let _read_guard = unit_perf_read_guard();
        let mut scratch = MaterializeSortScratch::default();
        let verify_sort =
            |label: &str, pairs: &[(u128, u128)], scratch: &mut MaterializeSortScratch| {
                let mut arena: Vec<MarkPairNode> = pairs
                    .iter()
                    .map(|&(mark, index)| MarkPairNode {
                        mark,
                        index,
                        count: 1,
                        line_idx_and_bf: 0,
                        avl_left: EMPTY_NODE,
                        avl_right: EMPTY_NODE,
                        avl_parent: EMPTY_NODE,
                        bucket_prev: EMPTY_NODE,
                        bucket_next: EMPTY_NODE,
                    })
                    .collect();
                let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
                let (min_mark, max_mark, min_index, max_index) = if let Some(&fp) = pairs.first() {
                    let mut mm = fp.0;
                    let mut xm = fp.0;
                    let mut mi = fp.1;
                    let mut xi = fp.1;
                    for &(m, idx) in pairs.iter().skip(1) {
                        mm = mm.min(m);
                        xm = xm.max(m);
                        mi = mi.min(idx);
                        xi = xi.max(idx);
                    }
                    (mm, xm, mi, xi)
                } else {
                    (0, 0, 0, 0)
                };
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    scratch,
                    min_mark,
                    max_mark,
                    min_index,
                    max_index,
                    pairs.iter().all(|&(m, idx)| m == idx),
                );
                assert_eq!(buf.len(), pairs.len(), "{label}: length mismatch");
                let mut seen = vec![false; pairs.len()];
                for &idx in &buf {
                    let u = idx as usize;
                    assert!(!seen[u], "{label}: duplicate node idx {u}");
                    seen[u] = true;
                }
                for w in buf.windows(2) {
                    let a = &arena[w[0] as usize];
                    let b = &arena[w[1] as usize];
                    assert!(
                        (a.mark, a.index) <= (b.mark, b.index),
                        "{label}: out of order ({}, {}) > ({}, {})",
                        a.mark,
                        a.index,
                        b.mark,
                        b.index
                    );
                }
            };

        // 1. Small-slice fast paths (d <= 64) keep scratch unallocated.
        for d in [0_usize, 1, 2, 17, 64] {
            let pairs: Vec<(u128, u128)> = (0..d)
                .map(|i| {
                    let k = ((i * 7919) % d.max(1)) as u128;
                    (100 + k, 50 + (k % 5))
                })
                .collect();
            verify_sort("small_slice", &pairs, &mut scratch);
        }
        assert_eq!(scratch.allocated_bytes(), 0);

        // 2. All keys identical.
        verify_sort("all_equal", &vec![(42, 99); 200], &mut scratch);

        // 3. Equal mark, varying index (`leaf_u64` and `sample_sort` paths).
        let idx_only_small: Vec<(u128, u128)> = (0..300_usize)
            .map(|i| (500, 100 + ((i * 7919) % 300) as u128))
            .collect();
        verify_sort("index_only_small", &idx_only_small, &mut scratch);
        let idx_only_large: Vec<(u128, u128)> = (0..10_000_usize)
            .map(|i| (500, 100 + ((i * 7919) % 10_000) as u128))
            .collect();
        verify_sort("index_only_large", &idx_only_large, &mut scratch);

        // 4. Dense scrambled (same index & distinct index).
        let dense_const_idx: Vec<(u128, u128)> = (0..12_000_usize)
            .map(|i| (100 + ((i * 7919) % 12_000) as u128, 7))
            .collect();
        verify_sort("dense_const_idx", &dense_const_idx, &mut scratch);
        let dense_eq_idx: Vec<(u128, u128)> = (0..12_000_usize)
            .map(|i| {
                let v = 100 + ((i * 7919) % 12_000) as u128;
                (v, v)
            })
            .collect();
        verify_sort("dense_eq_idx", &dense_eq_idx, &mut scratch);

        // 5. Random u64 & random_wide (40-bit sparse marks).
        let splitmix = |mut x: u64| -> u64 {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        let random_u64: Vec<(u128, u128)> = (0..15_000_usize)
            .map(|i| {
                let r = splitmix(i as u64);
                (u128::from(r), 42)
            })
            .collect();
        verify_sort("random_u64", &random_u64, &mut scratch);

        let random_wide_40: Vec<(u128, u128)> = (0..15_000_usize)
            .map(|i| {
                let r = splitmix(i as u64) & ((1_u64 << 40) - 1);
                (100 + u128::from(r), 100 + u128::from(r))
            })
            .collect();
        verify_sort("random_wide_40bit", &random_wide_40, &mut scratch);

        // 6. Random u128 marks & 1 mark + random u128 indices.
        let random_u128: Vec<(u128, u128)> = (0..12_000_usize)
            .map(|i| {
                let hi = u128::from(splitmix((i * 2) as u64));
                let lo = u128::from(splitmix((i * 2 + 1) as u64));
                ((hi << 64) | lo, u128::from(splitmix((i * 3) as u64)))
            })
            .collect();
        verify_sort("random_u128", &random_u128, &mut scratch);

        let one_mark_u128_idx: Vec<(u128, u128)> = (0..12_000_usize)
            .map(|i| {
                let hi = u128::from(splitmix((i * 2) as u64));
                let lo = u128::from(splitmix((i * 2 + 1) as u64));
                (777, (hi << 64) | lo)
            })
            .collect();
        verify_sort("one_mark_random_u128_idx", &one_mark_u128_idx, &mut scratch);

        // 7. 16 marks x 30-bit index.
        let sixteen_marks_30bit_idx: Vec<(u128, u128)> = (0..16_000_usize)
            .map(|i| {
                let m = 1_000 + u128::from((splitmix(i as u64) >> 60) & 15);
                let idx = 1_000 + u128::from(splitmix((i + 100_000) as u64) & ((1_u64 << 30) - 1));
                (m, idx)
            })
            .collect();
        verify_sort("16_marks_30bit_idx", &sixteen_marks_30bit_idx, &mut scratch);

        // 8. 2^43 + i scrambled + outlier at mark = 1, and dense-mask outlier (every bit set).
        let mut hi43_outlier: Vec<(u128, u128)> = (0..15_000_usize)
            .map(|i| {
                let k = ((i * 7919) % 15_000) as u128;
                let m = (1_u128 << 43) + k;
                (m, m)
            })
            .collect();
        hi43_outlier[7_500] = (1, 1);
        verify_sort("hi43_plus_outlier", &hi43_outlier, &mut scratch);

        let mut dense_mask_outlier: Vec<(u128, u128)> = (0..15_000_usize)
            .map(|i| {
                let k = ((i * 7919) % 15_000) as u128;
                (100 + k, 100 + k)
            })
            .collect();
        dense_mask_outlier[0] = (u128::MAX ^ 123, 0);
        dense_mask_outlier[1] = (1, 1);
        verify_sort("dense_mask_outlier", &dense_mask_outlier, &mut scratch);

        // 9. Skewed buckets: many identical keys + outliers, and multi-pass > leaf cap.
        let mut skewed_equal = vec![(42_u128, 77_u128); 10_000];
        skewed_equal[0] = (42_u128, 1_u128 << 90);
        skewed_equal[5_000] = (1_u128 << 80, 1);
        verify_sort("skewed_equal_with_outliers", &skewed_equal, &mut scratch);

        let mut skewed_heavy_min = vec![(10_u128, 10_u128); 10_000];
        skewed_heavy_min[9_999] = (1_u128 << 90, 99);
        verify_sort("skewed_heavy_min_one_hi", &skewed_heavy_min, &mut scratch);

        // 10. End-to-end 10,000 scrambled `(i * 7919) % 10_000` + outlier via materialize_line_mark_heap
        //     with full AVL invariant verification (plus iterative link_sorted_mark_pair_avl).
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let k = 10_000_usize;
        let mut orders: Vec<RestingOrderExposure> = (0..k)
            .map(|i| {
                let key = (i * 7919) % k;
                let m = (1_u128 << 43) + (key as u128);
                RestingOrderExposure {
                    instrument_id: InstrumentId(0),
                    kind: InstrumentKind::Spot,
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 50 + ((i % 17) as u128),
                    mark_price_ticks: m,
                    index_price_ticks: m,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                }
            })
            .collect();
        orders.push(RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 1,
            mark_price_ticks: 1,
            index_price_ticks: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        });
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for o in &orders {
            *oracle
                .entry((o.mark_price_ticks, o.index_price_ticks))
                .or_insert(0) += 1;
        }
        let mut cache = IncrementalAccountCache::new(
            AccountId(3),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        cache.reserve_resting_capacity(k + 8);
        assert!(cache.materialize_scratch.is_reserved());
        cache.rebuild(&[], &orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        assert!(cache.mark_pair_materialize_buf.is_empty());
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
    }

    #[test]
    fn issue166_three_tier_free_line_mark_heap_and_line_remove_invariants() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mk_pos = |inst: u64| PositionEntry {
            instrument_id: InstrumentId(inst),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 5,
            basis_quanta: 500,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let mk_ord = |inst: u64, mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(inst),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let check_sync = |cache: &IncrementalAccountCache| {
            let sum: usize = cache
                .lines
                .posless_heap_nodes
                .iter()
                .map(|&n| n as usize)
                .sum();
            assert_eq!(sum, cache.mark_pair_distinct_len);
        };

        // Tier 1: Single-line bulk memset reset (`line_nodes == mark_pair_distinct_len` and
        // `line_nodes * 16 >= mark_pair_buckets.len()`).
        {
            let mut cache = IncrementalAccountCache::new(
                AccountId(1),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            cache.rebuild(&[mk_pos(0)], &[mk_ord(0, 100)], 1);
            for m in 101..164_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
            assert_eq!(cache.lines.posless_heap_nodes[l0], 64);
            assert_eq!(cache.mark_pair_distinct_len, 64);
            assert!(
                (cache.lines.posless_heap_nodes[l0] as usize) * 16 >= cache.mark_pair_buckets.len()
            );
            check_sync(&cache);

            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            assert_eq!(cache.mark_pair_distinct_len, 0);
            assert_eq!(cache.mark_pair_arena.len(), 0);
            assert_eq!(cache.mark_pair_free_head, EMPTY_NODE);
            assert!(cache.mark_pair_buckets.iter().all(|&b| b == EMPTY_NODE));
            check_sync(&cache);
        }

        // Tier 2: Single-line reserved dense sequential reset (`mark_pair_buckets.len() >> 16 * line_nodes`
        // and `mark_pair_arena.len() <= 2 * line_nodes`).
        {
            let mut cache = IncrementalAccountCache::new(
                AccountId(2),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
            cache.rebuild(&[mk_pos(0)], &[mk_ord(0, 100)], 1);
            for m in 101..132_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
            let n0 = cache.lines.posless_heap_nodes[l0] as usize;
            assert_eq!(n0, 32);
            assert_eq!(cache.mark_pair_distinct_len, 32);
            assert!(n0 * 16 < cache.mark_pair_buckets.len());
            assert!(cache.mark_pair_arena.len() <= n0 * 2);
            check_sync(&cache);

            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            assert_eq!(cache.mark_pair_distinct_len, 0);
            assert_eq!(cache.mark_pair_arena.len(), 0);
            assert_eq!(cache.mark_pair_free_head, EMPTY_NODE);
            assert!(cache.mark_pair_buckets.iter().all(|&b| b == EMPTY_NODE));
            check_sync(&cache);
        }

        // Tier 2.5a (Multi-line dense sequential arena scan): `line_nodes < mark_pair_distinct_len`
        // and `mark_pair_arena.len() <= 4 * line_nodes`. Freeing Line A leaves Line B's AVL tree,
        // `posless_heap_nodes[B]`, and `mark_pair_buckets` lookup & `BUCKET_HEAD_TAG` invariants
        // 100% intact across cancels/inserts, plus Tier 3 (sparse multi-line preorder unlink even
        // when `line_nodes * 16 >= mark_pair_buckets.len()`, and single-line sparse fallback), and
        // `LineTable::remove`.
        let validate_mark_pair_buckets = |cache: &IncrementalAccountCache| {
            let mut visited = 0_usize;
            for (b_idx, &head) in cache.mark_pair_buckets.iter().enumerate() {
                let mut cur = head;
                let mut prev = EMPTY_NODE;
                while cur != EMPTY_NODE {
                    let node = cache.mark_pair_arena[cur as usize];
                    assert_ne!(node.count, 0, "freed node reachable in bucket {b_idx}");
                    if prev == EMPTY_NODE {
                        assert_eq!(
                            node.bucket_prev,
                            BUCKET_HEAD_TAG | (b_idx as u32),
                            "bucket head must carry BUCKET_HEAD_TAG | bucket_idx"
                        );
                    } else {
                        assert_eq!(node.bucket_prev, prev);
                        assert_eq!(node.bucket_prev & BUCKET_HEAD_TAG, 0);
                    }
                    assert_eq!(
                        cache.find_mark_pair_node(
                            node.line_idx(),
                            node.mark,
                            node.index,
                            IncrementalAccountCache::mark_pair_hash(
                                node.line_idx(),
                                node.mark,
                                node.index,
                            ),
                        ),
                        Some(cur)
                    );
                    visited += 1;
                    prev = cur;
                    cur = node.bucket_next;
                }
            }
            assert_eq!(visited, cache.mark_pair_distinct_len);
        };

        {
            let mut cache = IncrementalAccountCache::new(
                AccountId(3),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            cache.rebuild(
                &[mk_pos(0), mk_pos(1)],
                &[mk_ord(0, 100), mk_ord(1, 200)],
                1,
            );
            let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
            expected_b.insert((200, 200), 1);

            for m in 101..140_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            for m in 201..235_u128 {
                cache.apply_order(&mk_ord(1, m)).unwrap();
                *expected_b.entry((m, m)).or_insert(0) += 1;
            }
            let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
            let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
            assert_eq!(cache.lines.posless_heap_nodes[l0], 40);
            assert_eq!(cache.lines.posless_heap_nodes[l1], 35);
            assert_eq!(cache.mark_pair_distinct_len, 75);
            assert!(cache.mark_pair_arena.len() <= 40 * 4);
            check_sync(&cache);
            validate_mark_pair_buckets(&cache);

            // Free Line 0 via on_mark_with_losses (Tier 2.5a dense sequential arena scan).
            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            assert_eq!(cache.mark_pair_distinct_len, 35);
            check_sync(&cache);
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);

            // Verify Line 1's mark_pair_buckets & AVL remain 100% intact across cancels and inserts.
            for m in [205_u128, 220, 234, 200] {
                cache.remove_order(&mk_ord(1, m)).unwrap();
                expected_b.remove(&(m, m));
                validate_mark_pair_buckets(&cache);
                validate_line_avl_state(&cache, l1, &expected_b);
            }
            for m in [250_u128, 199, 221] {
                cache.apply_order(&mk_ord(1, m)).unwrap();
                *expected_b.entry((m, m)).or_insert(0) += 1;
                validate_mark_pair_buckets(&cache);
                validate_line_avl_state(&cache, l1, &expected_b);
            }

            // Re-insert distinct marks on Line 0, then cancel all Line 0 orders and close its
            // position completely (triggers `LineTable::remove` and slot reuse).
            for m in 101..115_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            assert_eq!(cache.lines.posless_heap_nodes[l0], 15);
            check_sync(&cache);
            for m in 101..115_u128 {
                cache.remove_order(&mk_ord(0, m)).unwrap();
            }
            for _ in 0..40 {
                cache.remove_order(&mk_ord(0, 100)).unwrap();
            }
            cache.remove_position(InstrumentId(0)).unwrap();
            assert!(cache.lines.get_idx(InstrumentId(0)).is_none());
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);
            check_sync(&cache);

            // Re-open InstrumentId(0) to exercise `free_slots` reuse in `LineTable`.
            cache.on_position_entry(&mk_pos(0)).unwrap();
            let l0_reused = cache.lines.get_idx(InstrumentId(0)).unwrap();
            assert_eq!(l0_reused, l0);
            assert_eq!(cache.lines.posless_heap_nodes[l0_reused], 0);
            cache.remove_position(InstrumentId(0)).unwrap();

            // Now Line 1 is the only line with mark-pair nodes, while arena.len() > 2 * line_nodes
            // (sparse arena after freeing Line 0's 40 nodes earlier). Freeing Line 1 exercises
            // Tier 3 single-line sparse fallback cleanly back to 0!
            cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
            assert!(
                cache.mark_pair_arena.len()
                    > (cache.lines.posless_heap_nodes[l1] as usize).saturating_mul(2)
            );
            cache
                .on_mark_with_losses(InstrumentId(1), 200, 200, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l1], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l1], 0);
            assert_eq!(cache.mark_pair_distinct_len, 0);
            validate_mark_pair_buckets(&cache);
            check_sync(&cache);
        }

        // Tier 3 (Multi-line sparse preorder unlink even when `line_nodes * 16 >= buckets.len()`):
        // `line_nodes < mark_pair_distinct_len` and `arena.len() > 4 * line_nodes`.
        {
            let mut cache = IncrementalAccountCache::new(
                AccountId(4),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            cache.rebuild(
                &[mk_pos(0), mk_pos(1)],
                &[mk_ord(0, 100), mk_ord(1, 500)],
                1,
            );
            let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
            expected_b.insert((500, 500), 1);
            for m in 501..520_u128 {
                cache.apply_order(&mk_ord(1, m)).unwrap();
                *expected_b.entry((m, m)).or_insert(0) += 1;
            }
            // Grow arena to > 200 slots (`buckets.len() == 512`), then remove 165 distinct marks on
            // Line 0 so `l0_nodes == 35` (`35 * 4 = 140 < arena.len()`, `35 * 16 = 560 >= 512`).
            for m in 101..300_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            for m in 135..300_u128 {
                cache.remove_order(&mk_ord(0, m)).unwrap();
            }
            let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
            let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
            let n0 = cache.lines.posless_heap_nodes[l0] as usize;
            assert_eq!(n0, 35);
            assert_eq!(cache.lines.posless_heap_nodes[l1], 20);
            assert_eq!(cache.mark_pair_distinct_len, 55);
            assert!(cache.mark_pair_arena.len() > n0 * 4);
            assert!(n0 * 16 >= cache.mark_pair_buckets.len());
            validate_mark_pair_buckets(&cache);

            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            assert_eq!(cache.mark_pair_distinct_len, 20);
            check_sync(&cache);
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);

            // Verify Line 1 stays 100% intact across removes and inserts after Tier 3 preorder unlink.
            cache.remove_order(&mk_ord(1, 505)).unwrap();
            expected_b.remove(&(505, 505));
            cache.apply_order(&mk_ord(1, 600)).unwrap();
            *expected_b.entry((600, 600)).or_insert(0) += 1;
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);
        }

        // Tier 3 (Multi-line sparse preorder unlink):
        // `line_nodes < mark_pair_distinct_len`, `arena.len() > 4 * line_nodes`, and
        // `line_nodes * 16 < mark_pair_buckets.len()`.
        {
            let mut cache = IncrementalAccountCache::new(
                AccountId(5),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers,
            )
            .unwrap();
            cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
            cache.rebuild(
                &[mk_pos(0), mk_pos(1)],
                &[mk_ord(0, 100), mk_ord(1, 200)],
                1,
            );
            let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
            expected_b.insert((200, 200), 1);
            for m in 201..250_u128 {
                cache.apply_order(&mk_ord(1, m)).unwrap();
                *expected_b.entry((m, m)).or_insert(0) += 1;
            }
            for m in 101..110_u128 {
                cache.apply_order(&mk_ord(0, m)).unwrap();
            }
            let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
            let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
            let n0 = cache.lines.posless_heap_nodes[l0] as usize;
            assert_eq!(n0, 10);
            assert_eq!(cache.lines.posless_heap_nodes[l1], 50);
            assert_eq!(cache.mark_pair_distinct_len, 60);
            assert!(cache.mark_pair_arena.len() > n0 * 4);
            assert!(n0 * 16 < cache.mark_pair_buckets.len());
            validate_mark_pair_buckets(&cache);

            cache
                .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
            assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
            assert_eq!(cache.mark_pair_distinct_len, 50);
            check_sync(&cache);
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);
        }
    }

    #[test]
    fn issue166_bucket_head_tag_unlink_and_rehash_invariants() {
        let _read_guard = unit_perf_read_guard();
        const {
            assert!(BUCKET_HEAD_TAG == (1_u32 << 31));
            assert!(MAX_RESERVABLE_NODES <= (1_usize << 29));
            assert!(BUCKET_HEAD_TAG != EMPTY_NODE);
            assert!((BUCKET_HEAD_TAG | ((1_u32 << 30) - 1)) != EMPTY_NODE);
        }

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut cache = IncrementalAccountCache::new(
            AccountId(10),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        let mk_pos = |inst: u64| PositionEntry {
            instrument_id: InstrumentId(inst),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 5,
            basis_quanta: 500,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let mk_ord = |inst: u64, mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(inst),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        cache.rebuild(
            &[mk_pos(0), mk_pos(1)],
            &[mk_ord(0, 100), mk_ord(1, 200)],
            1,
        );
        // Insert 95 distinct pairs across 128 initial buckets (load < 0.75, no rehash yet),
        // guaranteeing multi-node collision chains via pigeonhole / birthday paradox.
        let mut expected_0 = std::collections::BTreeMap::<(u128, u128), u64>::new();
        expected_0.insert((100, 100), 1);
        for m in 101..155_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
            *expected_0.entry((m, m)).or_insert(0) += 1;
        }
        let mut expected_1 = std::collections::BTreeMap::<(u128, u128), u64>::new();
        expected_1.insert((200, 200), 1);
        for m in 201..240_u128 {
            cache.apply_order(&mk_ord(1, m)).unwrap();
            *expected_1.entry((m, m)).or_insert(0) += 1;
        }
        assert_eq!(cache.mark_pair_buckets.len(), INITIAL_RESTING_BUCKETS);

        let verify_buckets = |c: &IncrementalAccountCache| {
            let mut count = 0_usize;
            for (b_idx, &head) in c.mark_pair_buckets.iter().enumerate() {
                let mut cur = head;
                let mut prev = EMPTY_NODE;
                while cur != EMPTY_NODE {
                    let n = c.mark_pair_arena[cur as usize];
                    assert_ne!(n.count, 0);
                    if prev == EMPTY_NODE {
                        assert_eq!(n.bucket_prev, BUCKET_HEAD_TAG | (b_idx as u32));
                    } else {
                        assert_eq!(n.bucket_prev, prev);
                        assert_eq!(n.bucket_prev & BUCKET_HEAD_TAG, 0);
                    }
                    let h = IncrementalAccountCache::mark_pair_hash(n.line_idx(), n.mark, n.index);
                    assert_eq!((h as usize) & (c.mark_pair_buckets.len() - 1), b_idx);
                    assert_eq!(
                        c.find_mark_pair_node(n.line_idx(), n.mark, n.index, h),
                        Some(cur)
                    );
                    count += 1;
                    prev = cur;
                    cur = n.bucket_next;
                }
            }
            assert_eq!(count, c.mark_pair_distinct_len);
        };
        verify_buckets(&cache);

        // Find a bucket chain with >= 3 nodes and remove middle, tail, and head orders in sequence.
        let mut long_chain_keys = None;
        for &head in &cache.mark_pair_buckets {
            let mut chain = Vec::new();
            let mut cur = head;
            while cur != EMPTY_NODE {
                let n = cache.mark_pair_arena[cur as usize];
                chain.push((cur, n.line_idx(), n.mark));
                cur = n.bucket_next;
            }
            if chain.len() >= 3 {
                long_chain_keys = Some(chain);
                break;
            }
        }
        let chain = long_chain_keys.expect("95 nodes in 128 buckets must produce a >=3-node chain");
        let mid = chain[1];
        let tail = *chain.last().unwrap();
        let head = chain[0];

        let remove_and_check = |c: &mut IncrementalAccountCache,
                                e0: &mut std::collections::BTreeMap<(u128, u128), u64>,
                                e1: &mut std::collections::BTreeMap<(u128, u128), u64>,
                                inst_idx: u32,
                                mark: u128,
                                freed_slot: u32| {
            let inst =
                c.lines.active_lines.iter().copied().find(|&id| {
                    c.lines.get_idx(InstrumentId(id as u64)) == Some(inst_idx as usize)
                });
            let _ = inst;
            let inst_id = if inst_idx == 0 { 0 } else { 1 };
            c.remove_order(&mk_ord(inst_id, mark)).unwrap();
            if inst_id == 0 {
                e0.remove(&(mark, mark));
            } else {
                e1.remove(&(mark, mark));
            }
            assert_eq!(c.mark_pair_arena[freed_slot as usize].count, 0);
            assert_eq!(
                c.mark_pair_arena[freed_slot as usize].bucket_prev,
                EMPTY_NODE
            );
            verify_buckets(c);
        };

        // 1) Unlink middle node.
        remove_and_check(
            &mut cache,
            &mut expected_0,
            &mut expected_1,
            mid.1,
            mid.2,
            mid.0,
        );
        // 2) Unlink tail node.
        remove_and_check(
            &mut cache,
            &mut expected_0,
            &mut expected_1,
            tail.1,
            tail.2,
            tail.0,
        );
        // 3) Unlink head node (new head inherits BUCKET_HEAD_TAG | bucket_idx).
        remove_and_check(
            &mut cache,
            &mut expected_0,
            &mut expected_1,
            head.1,
            head.2,
            head.0,
        );

        // Also find and unlink a sole node in a 1-node bucket.
        let sole = cache
            .mark_pair_buckets
            .iter()
            .copied()
            .find(|&h| {
                h != EMPTY_NODE && cache.mark_pair_arena[h as usize].bucket_next == EMPTY_NODE
            })
            .expect("expected a single-node bucket");
        let sole_node = cache.mark_pair_arena[sole as usize];
        remove_and_check(
            &mut cache,
            &mut expected_0,
            &mut expected_1,
            sole_node.line_idx(),
            sole_node.mark,
            sole,
        );

        // Trigger rehash from 128 -> 256 -> 512 buckets and verify all BUCKET_HEAD_TAG invariants.
        for m in 1000..1220_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
            *expected_0.entry((m, m)).or_insert(0) += 1;
        }
        assert!(cache.mark_pair_buckets.len() >= 512);
        verify_buckets(&cache);

        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
        validate_line_avl_state(&cache, l0, &expected_0);
        validate_line_avl_state(&cache, l1, &expected_1);
    }

    #[test]
    fn issue171_r17_01_sample_sort_adversarial_strided_periodic_and_depth_guard() {
        fn build_adv_ranks(n: usize) -> Vec<usize> {
            let mut ranks = vec![usize::MAX; n];
            let mut cur: Vec<usize> = (0..n).collect();
            let mut hi_rank = n;
            while cur.len() > SAMPLE_SORT_LEAF_U64_CAP {
                let len = cur.len();
                let target_buckets = len
                    .div_ceil(512)
                    .next_power_of_two()
                    .clamp(32, SAMPLE_SORT_BUCKETS);
                let s = len.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
                let cut = s / target_buckets;
                let count = s - cut;
                let mut is_top = vec![false; len];
                for (assign, i) in (hi_rank - count..).zip(cut..s) {
                    let pos = (i * len) / s;
                    is_top[pos] = true;
                    ranks[cur[pos]] = assign;
                }
                hi_rank -= count;

                // Simulate 16-lane LIFO push + round-robin drain for bucket 0.
                let mut lanes: [Vec<usize>; 16] = Default::default();
                let mut b_cnt = 0_usize;
                for (pos, &orig) in cur.iter().enumerate() {
                    if !is_top[pos] {
                        lanes[b_cnt & 15].push(orig);
                        b_cnt += 1;
                    }
                }
                let mut next_cur = Vec::with_capacity(b_cnt);
                let mut cursors = [0_usize; 16];
                for lane in 0..16 {
                    cursors[lane] = lanes[lane].len();
                }
                while next_cur.len() < b_cnt {
                    for lane in 0..16 {
                        if cursors[lane] > 0 {
                            cursors[lane] -= 1;
                            next_cur.push(lanes[lane][cursors[lane]]);
                        }
                    }
                }
                cur = next_cur;
            }
            for (r, &orig) in cur.iter().enumerate() {
                ranks[orig] = r;
            }
            ranks
        }

        let verify_pairs_sorted =
            |label: &str, pairs: &[(u128, u128)], pin_seed: bool| -> SampleSortTestStats {
                let mut scratch = MaterializeSortScratch::default();
                if pin_seed {
                    scratch.seed_salt = 0;
                    scratch.seed_counter = 0;
                }
                let mut arena: Vec<MarkPairNode> = pairs
                    .iter()
                    .map(|&(mark, index)| MarkPairNode {
                        mark,
                        index,
                        count: 1,
                        line_idx_and_bf: 0,
                        avl_left: EMPTY_NODE,
                        avl_right: EMPTY_NODE,
                        avl_parent: EMPTY_NODE,
                        bucket_prev: EMPTY_NODE,
                        bucket_next: EMPTY_NODE,
                    })
                    .collect();
                let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
                let (mut mm, mut xm, mut mi, mut xi) =
                    (pairs[0].0, pairs[0].0, pairs[0].1, pairs[0].1);
                for &(m, i) in pairs.iter().skip(1) {
                    mm = mm.min(m);
                    xm = xm.max(m);
                    mi = mi.min(i);
                    xi = xi.max(i);
                }
                let stats = IncrementalAccountCache::sample_sort_mark_pairs_with_stats(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    pairs.iter().all(|&(m, i)| m == i),
                );
                assert_eq!(buf.len(), pairs.len(), "{label}: length mismatch");
                let mut seen = vec![false; pairs.len()];
                for &idx in &buf {
                    let u = idx as usize;
                    assert!(!seen[u], "{label}: duplicate idx {u}");
                    seen[u] = true;
                }
                for w in buf.windows(2) {
                    let a = &arena[w[0] as usize];
                    let b = &arena[w[1] as usize];
                    assert!(
                        (a.mark, a.index) <= (b.mark, b.index),
                        "{label}: out of order ({}, {}) > ({}, {})",
                        a.mark,
                        a.index,
                        b.mark,
                        b.index
                    );
                }
                stats
            };

        // Single-level fixed-seed SplitMix64 adversary targeting only `(depth=0, retried=false)`:
        // rescued on the deterministic retry (`retried=true`) with `guard_triggers == 0`.
        let build_hashed_adv_ranks_single =
            |n: usize, seed_counter: u64, mark_of: fn(usize) -> u128| -> Vec<usize> {
                let mut ranks = vec![usize::MAX; n];
                let mut cur: Vec<usize> = (0..n).collect();
                let mut hi_rank = n;
                let cur_min_mark = mark_of(0);
                let cur_max_mark = mark_of(n - 1);
                let target_buckets = IncrementalAccountCache::sample_sort_target_buckets(
                    n,
                    cur_max_mark - cur_min_mark,
                    cur_max_mark - cur_min_mark,
                );
                let s = n.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
                let seed: u64 = (n as u64)
                    ^ (0_u64).rotate_left(17)
                    ^ (0_u64).rotate_left(33)
                    ^ (cur_min_mark as u64).rotate_left(7)
                    ^ (cur_max_mark as u64).rotate_left(41)
                    ^ seed_counter.rotate_left(23);
                let mut newly_sampled = Vec::with_capacity(s);
                for i in 0..s {
                    let pos =
                        (((IncrementalAccountCache::sample_sort_mix64(seed.wrapping_add(i as u64))
                            as u128)
                            * (n as u128))
                            >> 64) as usize;
                    newly_sampled.push(cur[pos]);
                }
                newly_sampled.sort_unstable();
                newly_sampled.dedup();
                let new_cnt = newly_sampled.len();
                for (offset, &orig) in newly_sampled.iter().enumerate() {
                    ranks[orig] = hi_rank - new_cnt + offset;
                }
                hi_rank -= new_cnt;
                cur.retain(|&orig| ranks[orig] == usize::MAX);
                for (r, &orig) in cur.iter().enumerate() {
                    ranks[orig] = r;
                }
                debug_assert_eq!(hi_rank, cur.len());
                ranks
            };

        // Multi-level SplitMix64 adversary simulating both `retried=false` (depth=0) and
        // `retried=true` (depth>=1) + Lemire reduction + 16-lane LIFO drain level by level.
        let build_hashed_adv_ranks_multi =
            |n: usize, seed_counter: u64, mark_of: fn(usize) -> u128| -> Vec<usize> {
                let mut ranks = vec![usize::MAX; n];
                let mut cur: Vec<usize> = (0..n).collect();
                let mut hi_rank = n;
                let cur_min_mark = mark_of(0);
                let mut cur_max_mark = mark_of(n - 1);
                let mut depth = 0_u8;
                let mut retried = false;
                while cur.len() > SAMPLE_SORT_LEAF_U64_CAP {
                    let len = cur.len();
                    let target_buckets = IncrementalAccountCache::sample_sort_target_buckets(
                        len,
                        cur_max_mark - cur_min_mark,
                        cur_max_mark - cur_min_mark,
                    );
                    let s = len.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
                    let retry_salt = if retried {
                        0x9E37_79B9_7F4A_7C15_u64
                    } else {
                        0
                    };
                    let seed: u64 = (len as u64)
                        ^ (0_u64).rotate_left(17)
                        ^ (depth as u64).rotate_left(33)
                        ^ (cur_min_mark as u64).rotate_left(7)
                        ^ (cur_max_mark as u64).rotate_left(41)
                        ^ seed_counter.rotate_left(23)
                        ^ retry_salt;
                    let mut sampled_pos = Vec::with_capacity(s);
                    let mut newly_sampled = Vec::with_capacity(s);
                    for i in 0..s {
                        let pos = (((IncrementalAccountCache::sample_sort_mix64(
                            seed.wrapping_add(i as u64),
                        ) as u128)
                            * (len as u128))
                            >> 64) as usize;
                        sampled_pos.push(pos);
                        if ranks[cur[pos]] == usize::MAX {
                            newly_sampled.push(cur[pos]);
                        }
                    }
                    newly_sampled.sort_unstable();
                    newly_sampled.dedup();
                    let new_cnt = newly_sampled.len();
                    for (offset, &orig) in newly_sampled.iter().enumerate() {
                        ranks[orig] = hi_rank - new_cnt + offset;
                    }
                    hi_rank -= new_cnt;

                    let mut samples: Vec<u128> = sampled_pos
                        .iter()
                        .map(|&pos| mark_of(ranks[cur[pos]]))
                        .collect();
                    samples.sort_unstable();
                    let mut splitters = Vec::with_capacity(target_buckets - 1);
                    for j in 1..target_buckets {
                        let cand = samples[(j * s) / target_buckets];
                        if splitters.last().is_none_or(|&prev| cand > prev) {
                            splitters.push(cand);
                        }
                    }
                    let Some(&splitter_0_mark) = splitters.first() else {
                        break;
                    };

                    let mut lanes: [Vec<usize>; 16] = Default::default();
                    let mut b_cnt = 0_usize;
                    for &orig in &cur {
                        let in_b0 =
                            ranks[orig] == usize::MAX || mark_of(ranks[orig]) < splitter_0_mark;
                        if in_b0 {
                            lanes[b_cnt & 15].push(orig);
                            b_cnt += 1;
                        }
                    }
                    let mut next_cur = Vec::with_capacity(b_cnt);
                    let mut cursors = [0_usize; 16];
                    for lane in 0..16 {
                        cursors[lane] = lanes[lane].len();
                    }
                    while next_cur.len() < b_cnt {
                        for lane in 0..16 {
                            if cursors[lane] > 0 {
                                cursors[lane] -= 1;
                                next_cur.push(lanes[lane][cursors[lane]]);
                            }
                        }
                    }
                    cur = next_cur;
                    cur_max_mark = splitter_0_mark;
                    depth = depth.saturating_add(1);
                    retried = true;
                }
                for &orig in &cur {
                    if ranks[orig] == usize::MAX {
                        hi_rank -= 1;
                        ranks[orig] = hi_rank;
                    }
                }
                debug_assert_eq!(hi_rank, 0);
                ranks
            };

        // 1. Adversarial strided order (sparse stride bypasses dense fast path, exercises SplitMix64 + introsort guard).
        let n_adv = 70_000_usize;
        let adv = build_adv_ranks(n_adv);
        let adv_sparse: Vec<(u128, u128)> = adv
            .iter()
            .map(|&r| {
                let m = 1_000 + (r as u128) * 1_000_000;
                (m, m)
            })
            .collect();
        verify_pairs_sorted("adv_sparse_70k", &adv_sparse, false);

        let adv_dense: Vec<(u128, u128)> = adv
            .iter()
            .map(|&r| {
                let m = 1_000 + (r as u128);
                (m, m)
            })
            .collect();
        verify_pairs_sorted("adv_dense_70k", &adv_dense, false);

        // 1b. Single-level fixed-seed adversary (pinned seed_salt=0, seed_counter=0 -> 1):
        // rescued by `retried = true` with `guard_triggers == 0`.
        let mark_of_sparse = |r: usize| 1_000 + (r as u128) * 1_000_000;
        let single_adv = build_hashed_adv_ranks_single(n_adv, 1, mark_of_sparse);
        let single_adv_sparse: Vec<(u128, u128)> = single_adv
            .iter()
            .map(|&r| {
                let m = mark_of_sparse(r);
                (m, m)
            })
            .collect();
        let single_stats = verify_pairs_sorted("hashed_adv_single_70k", &single_adv_sparse, true);
        assert_eq!(
            single_stats.guard_triggers, 0,
            "single-level fixed-seed adversary should be rescued by retry without fallback, got {single_stats:?}"
        );
        assert!(
            single_stats.max_depth_seen <= 2,
            "single-level retry should stay shallow, got {single_stats:?}"
        );

        // 1c. Multi-level SplitMix64 adversary (`retried=false` at depth=0 AND `retried=true` at depth=1..):
        // must trigger the MSD skew fallback guard at depth <= 2 when unsalted (`seed_salt=0`),
        // whereas a fresh default `MaterializeSortScratch` (non-zero `seed_salt`) defeats it with
        // `guard_triggers == 0` (R20-06).
        let tiers_salt = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let cache_a = IncrementalAccountCache::new(
            AccountId(901),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers_salt.clone(),
        )
        .unwrap();
        let cache_b = IncrementalAccountCache::new(
            AccountId(902),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers_salt,
        )
        .unwrap();
        assert_ne!(cache_a.materialize_scratch.seed_salt, 0);
        assert_ne!(cache_b.materialize_scratch.seed_salt, 0);
        assert_ne!(
            cache_a.materialize_scratch.seed_salt, cache_b.materialize_scratch.seed_salt,
            "fresh caches must receive distinct per-cache seed_salt values"
        );

        let hashed_adv = build_hashed_adv_ranks_multi(n_adv, 1, mark_of_sparse);
        let hashed_adv_sparse: Vec<(u128, u128)> = hashed_adv
            .iter()
            .map(|&r| {
                let m = mark_of_sparse(r);
                (m, m)
            })
            .collect();
        {
            let mut scratch_a = MaterializeSortScratch::default();
            let mut scratch_b = MaterializeSortScratch::default();
            assert_ne!(scratch_a.seed_salt, 0);
            assert_ne!(scratch_b.seed_salt, 0);
            assert_ne!(scratch_a.seed_salt, scratch_b.seed_salt);
            let probe_arena: Vec<MarkPairNode> = hashed_adv_sparse
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let probe_buf: Vec<u32> =
                (0..u32::try_from(hashed_adv_sparse.len()).unwrap()).collect();
            let probe_range = SampleSortPendingRange {
                lo: 0,
                hi: probe_buf.len(),
                min_mark: mark_of_sparse(0),
                max_mark: mark_of_sparse(n_adv - 1),
                min_idx: mark_of_sparse(0),
                max_idx: mark_of_sparse(n_adv - 1),
                depth: 0,
                retried: false,
                force_msd: false,
            };
            IncrementalAccountCache::sample_sort_choose_splitters(
                &probe_arena,
                &probe_buf,
                &mut scratch_a,
                0,
                &probe_range,
            );
            IncrementalAccountCache::sample_sort_choose_splitters(
                &probe_arena,
                &probe_buf,
                &mut scratch_b,
                0,
                &probe_range,
            );
            assert_ne!(
                scratch_a.samples, scratch_b.samples,
                "distinct seed_salt must produce distinct sample sequences on equal inputs"
            );
            assert_ne!(
                scratch_a.sorted_splitters, scratch_b.sorted_splitters,
                "distinct seed_salt must produce distinct splitters on equal inputs"
            );
        }

        let hashed_stats = verify_pairs_sorted("hashed_adv_multi_70k", &hashed_adv_sparse, true);
        assert!(
            hashed_stats.guard_triggers >= 1 && hashed_stats.max_depth_seen <= 2,
            "expected MSD/depth guard to fire early on multi-level SplitMix64 adversary, got {hashed_stats:?}"
        );
        let salted_stats =
            verify_pairs_sorted("hashed_adv_multi_70k_salted", &hashed_adv_sparse, false);
        assert_eq!(
            salted_stats.guard_triggers, 0,
            "fresh default MaterializeSortScratch (non-zero seed_salt) must defeat salt-free adversary without guard fallback, got {salted_stats:?}"
        );

        // 1d. Release white-box timing: even with pinned seed_salt=0 & seed_counter=0, the MSD
        //     shift-bucket skew fallback keeps 100k `adv_hashed_multi` < 2.00x of `shuffled`.
        #[cfg(not(debug_assertions))]
        {
            let k_tim = 100_000_usize;
            let adv_multi_ranks = build_hashed_adv_ranks_multi(k_tim, 1, mark_of_sparse);
            let adv_pairs: Vec<(u128, u128)> = adv_multi_ranks
                .iter()
                .map(|&r| {
                    let m = mark_of_sparse(r);
                    (m, m)
                })
                .collect();
            let shuf_ranks = {
                let mut v: Vec<usize> = (0..k_tim).collect();
                for i in (1..k_tim).rev() {
                    let j = (IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x517C_C1B7_2722_0A95,
                    ) as usize)
                        % (i + 1);
                    v.swap(i, j);
                }
                v
            };
            let shuf_pairs: Vec<(u128, u128)> = shuf_ranks
                .iter()
                .map(|&r| {
                    let m = mark_of_sparse(r);
                    (m, m)
                })
                .collect();

            let mk_arena = |pairs: &[(u128, u128)]| -> Vec<MarkPairNode> {
                pairs
                    .iter()
                    .map(|&(mark, index)| MarkPairNode {
                        mark,
                        index,
                        count: 1,
                        line_idx_and_bf: 0,
                        avl_left: EMPTY_NODE,
                        avl_right: EMPTY_NODE,
                        avl_parent: EMPTY_NODE,
                        bucket_prev: EMPTY_NODE,
                        bucket_next: EMPTY_NODE,
                    })
                    .collect()
            };
            let mut adv_arena = mk_arena(&adv_pairs);
            let mut shuf_arena = mk_arena(&shuf_pairs);
            let min_m = mark_of_sparse(0);
            let max_m = mark_of_sparse(k_tim - 1);
            let init_buf: Vec<u32> = (0..u32::try_from(k_tim).unwrap()).collect();
            let mut buf = init_buf.clone();
            let mut scratch = MaterializeSortScratch::default();
            scratch.ensure_full_reserved();

            let _unit_perf_guard = unit_perf_write_guard();
            // 1 untimed warmup for both inputs.
            buf.copy_from_slice(&init_buf);
            scratch.seed_salt = 0;
            scratch.seed_counter = 0;
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut adv_arena,
                &mut buf,
                &mut scratch,
                min_m,
                max_m,
                min_m,
                max_m,
                true,
            );
            buf.copy_from_slice(&init_buf);
            scratch.seed_salt = 0;
            scratch.seed_counter = 0;
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut shuf_arena,
                &mut buf,
                &mut scratch,
                min_m,
                max_m,
                min_m,
                max_m,
                true,
            );

            let mut ratios = Vec::with_capacity(9);
            for iter in 0..9_usize {
                let (dt_adv, dt_shuf) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    scratch.seed_salt = 0;
                    scratch.seed_counter = 0;
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut adv_arena,
                        &mut buf,
                        &mut scratch,
                        min_m,
                        max_m,
                        min_m,
                        max_m,
                        true,
                    );
                    let a = t0.elapsed().as_nanos().max(1);

                    buf.copy_from_slice(&init_buf);
                    scratch.seed_salt = 0;
                    scratch.seed_counter = 0;
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut shuf_arena,
                        &mut buf,
                        &mut scratch,
                        min_m,
                        max_m,
                        min_m,
                        max_m,
                        true,
                    );
                    let s = t1.elapsed().as_nanos().max(1);
                    (a, s)
                } else {
                    buf.copy_from_slice(&init_buf);
                    scratch.seed_salt = 0;
                    scratch.seed_counter = 0;
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut shuf_arena,
                        &mut buf,
                        &mut scratch,
                        min_m,
                        max_m,
                        min_m,
                        max_m,
                        true,
                    );
                    let s = t1.elapsed().as_nanos().max(1);

                    buf.copy_from_slice(&init_buf);
                    scratch.seed_salt = 0;
                    scratch.seed_counter = 0;
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut adv_arena,
                        &mut buf,
                        &mut scratch,
                        min_m,
                        max_m,
                        min_m,
                        max_m,
                        true,
                    );
                    let a = t0.elapsed().as_nanos().max(1);
                    (a, s)
                };
                ratios.push((dt_adv * 1_000) / dt_shuf);
            }
            drop(_unit_perf_guard);
            ratios.sort_unstable();
            let med_ratio = ratios[4];
            assert!(
                med_ratio < 2_000,
                "R19-P03 MSD skew fallback failed: paired_med_ratio={:.3}x >= 2.00x",
                med_ratio as f64 / 1_000.0
            );
        }

        // 2. Periodic round-robin ladders P = 488 and P = 4_096 at n = 65_536.
        let n_per = 65_536_usize;
        for &p in &[488_usize, 4_096_usize] {
            let ladder_sparse: Vec<(u128, u128)> = (0..n_per)
                .map(|i| {
                    let rank = (i % p) * (n_per / p + 1) + i / p;
                    let m = 1_000 + (rank as u128) * 1_000_000;
                    (m, m)
                })
                .collect();
            verify_pairs_sorted(&format!("periodic_sparse_P{p}"), &ladder_sparse, false);

            let ladder_dense: Vec<(u128, u128)> = (0..n_per)
                .map(|i| {
                    let rank = (i % p) * (n_per / p + 1) + i / p;
                    let m = 1_000 + (rank as u128);
                    (m, m)
                })
                .collect();
            verify_pairs_sorted(&format!("periodic_dense_P{p}"), &ladder_dense, false);
        }

        // 3. Skewed duplicate/outlier inputs exercising k==1 and len > n/2 introsort/MSD fallbacks.
        let mut skew_min_heavy = vec![(10_u128, 10_u128); 12_000];
        for (i, slot) in skew_min_heavy.iter_mut().take(12).enumerate() {
            *slot = (10 + ((i as u128 + 1) << 70), i as u128);
        }
        verify_pairs_sorted("skew_min_heavy_12k", &skew_min_heavy, false);

        let mut skew_max_heavy = vec![(1_u128 << 90, 77_u128); 12_000];
        for (i, slot) in skew_max_heavy.iter_mut().take(12).enumerate() {
            *slot = (1 + (i as u128), 77);
        }
        verify_pairs_sorted("skew_max_heavy_12k", &skew_max_heavy, false);
    }

    #[test]
    fn issue172_r17_03_materialize_scratch_proportional_and_lazy_footprint() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let mk_ord = |mark: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        let run_unreserved_d = |d: usize, wide: bool| -> usize {
            let mut cache =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            let mut orders: Vec<RestingOrderExposure> = (0..d)
                .map(|i| {
                    let k = ((i * 7_919) % d) as u128;
                    let m = if wide {
                        (1_u128 << 80) + k * (1_u128 << 65)
                    } else {
                        100 + k
                    };
                    mk_ord(m)
                })
                .collect();
            let top_ord = mk_ord(if wide {
                (1_u128 << 80) + (d as u128) * (1_u128 << 65)
            } else {
                100 + (d as u128)
            });
            orders.push(top_ord);
            cache.rebuild(&[], &orders, 1);
            assert_eq!(cache.materialize_scratch.allocated_bytes(), 0);
            cache.remove_order(&top_ord).unwrap();
            let bytes_after_first = cache.materialize_scratch.allocated_bytes();
            cache.rebuild(&[], &orders, 2);
            assert_eq!(
                cache.materialize_scratch.allocated_bytes(),
                bytes_after_first
            );
            bytes_after_first
        };

        assert_eq!(run_unreserved_d(63, false), 0);
        assert!(run_unreserved_d(64, false) <= 2_048 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 65 pairs (64 + top): leaf_u64 cap 128 + kway_heap cap 65
        assert!(run_unreserved_d(199, false) <= 4_096 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 200 pairs
        assert!(run_unreserved_d(64, true) <= 2_048 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 65 wide pairs
        assert!(
            run_unreserved_d(4_999, false) <= 131_072 + 65 * core::mem::size_of::<KWayHeapEntry>()
        ); // D = 5,000 narrow
        assert!(
            run_unreserved_d(8_191, true) <= 131_072 + 65 * core::mem::size_of::<KWayHeapEntry>()
        ); // D = 8,192 wide
        const KWAY_HEAP_BYTES: usize =
            SAMPLE_SORT_KWAY_HEAP_CAP * core::mem::size_of::<KWayHeapEntry>();
        const FULL_SCRATCH_BYTES: usize = 371_712
            + SAMPLE_SORT_PENDING_CAP * core::mem::size_of::<SampleSortPendingRange>()
            + KWAY_HEAP_BYTES;
        assert_eq!(FULL_SCRATCH_BYTES, 380_976);
        assert_eq!(run_unreserved_d(8_999, false), FULL_SCRATCH_BYTES); // D = 9,000: full sample sort

        // Reserved tiered scratch footprints + incremental upgrades.
        let mut res_cache =
            IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
        res_cache.reserve_resting_capacity_with_mark_pairs(100, 64);
        assert_eq!(res_cache.materialize_scratch.allocated_bytes(), 0);
        res_cache.reserve_resting_capacity_with_mark_pairs(100, 65);
        assert_eq!(
            res_cache.materialize_scratch.allocated_bytes(),
            16 * 65 + KWAY_HEAP_BYTES
        );
        res_cache.reserve_resting_capacity_with_mark_pairs(100, 200);
        assert_eq!(
            res_cache.materialize_scratch.allocated_bytes(),
            16 * 200 + KWAY_HEAP_BYTES
        );
        res_cache.reserve_resting_capacity_with_mark_pairs(100, 8_192);
        assert_eq!(
            res_cache.materialize_scratch.allocated_bytes(),
            16 * 8_192 + KWAY_HEAP_BYTES
        );
        res_cache.reserve_resting_capacity_with_mark_pairs(100, 8_193);
        assert_eq!(
            res_cache.materialize_scratch.allocated_bytes(),
            FULL_SCRATCH_BYTES
        );

        let mut res_1m_bounded =
            IncrementalAccountCache::new(AccountId(3), sem, ft, tiers.clone()).unwrap();
        res_1m_bounded.reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024);
        assert_eq!(
            res_1m_bounded.materialize_scratch.allocated_bytes(),
            16 * 1_024 + KWAY_HEAP_BYTES
        );

        let mut res_1m_full = IncrementalAccountCache::new(AccountId(4), sem, ft, tiers).unwrap();
        res_1m_full.reserve_resting_capacity(1_000_000);
        assert_eq!(
            res_1m_full.materialize_scratch.allocated_bytes(),
            FULL_SCRATCH_BYTES
        );
    }

    #[test]
    fn issue159_r17_02_dense_shift_bucket_fast_path_and_duplicates() {
        let _read_guard = unit_perf_read_guard();
        let mut scratch = MaterializeSortScratch::default();
        let verify_dense = |label: &str,
                            pairs: &[(u128, u128)],
                            scratch: &mut MaterializeSortScratch| {
            let mut arena: Vec<MarkPairNode> = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
            let (mut mm, mut xm, mut mi, mut xi) = (pairs[0].0, pairs[0].0, pairs[0].1, pairs[0].1);
            for &(m, i) in pairs.iter().skip(1) {
                mm = mm.min(m);
                xm = xm.max(m);
                mi = mi.min(i);
                xi = xi.max(i);
            }
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                scratch,
                mm,
                xm,
                mi,
                xi,
                pairs.iter().all(|&(m, i)| m == i),
            );
            for w in buf.windows(2) {
                let a = &arena[w[0] as usize];
                let b = &arena[w[1] as usize];
                assert!(
                    (a.mark, a.index) <= (b.mark, b.index),
                    "{label}: out of order"
                );
            }
        };

        // 1. Duplicate marks with all_index_eq_mark == true (mark_span <= 2*n).
        let dup_eq: Vec<(u128, u128)> = (0..20_000_usize)
            .map(|i| {
                let m = 1_000 + (((i * 7_919) % 10_000) as u128) * 3;
                (m, m)
            })
            .collect();
        verify_dense("dense_dup_eq_20k", &dup_eq, &mut scratch);

        // 2. Duplicate marks with min_idx == max_idx (index != mark).
        let dup_const_idx: Vec<(u128, u128)> = (0..20_000_usize)
            .map(|i| {
                let m = 500 + (((i * 7_919) % 5_000) as u128) * 7;
                (m, 42)
            })
            .collect();
        verify_dense("dense_dup_const_idx_20k", &dup_const_idx, &mut scratch);

        // 3. mark_span == 1 with 20k elements (triggers shift=0, num_buckets=2, len > n/2 fallback).
        let two_marks: Vec<(u128, u128)> = (0..20_000_usize)
            .map(|i| if i % 4 == 0 { (101, 7) } else { (100, 7) })
            .collect();
        verify_dense("dense_span_1_20k", &two_marks, &mut scratch);

        // 4. End-to-end materialize_line_mark_heap on 20k dense scrambled orders with duplicates.
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let orders: Vec<RestingOrderExposure> = (0..20_000_usize)
            .map(|i| {
                let m = 100 + (((i * 7_919) % 10_000) as u128) * 2;
                RestingOrderExposure {
                    instrument_id: InstrumentId(0),
                    kind: InstrumentKind::Spot,
                    side: Side::Buy,
                    qty_lots: 1,
                    limit_price_ticks: 50 + ((i % 7) as u128),
                    mark_price_ticks: m,
                    index_price_ticks: m,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                    frag_loss_quanta: 0,
                    raw_loss_quanta: 0,
                    res_excluded: false,
                    res_quanta: 0,
                }
            })
            .collect();
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for o in &orders {
            *oracle
                .entry((o.mark_price_ticks, o.index_price_ticks))
                .or_insert(0) += 1;
        }
        let mut cache = IncrementalAccountCache::new(
            AccountId(9),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        cache.rebuild(&[], &orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
    }

    #[test]
    fn issue175_r17_p02_presorted_rw55_sawtooth_ladder2048_and_dense_4x_span_parity() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let mk_ord = |mark: u128, idx: u128, qty: u64| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: qty,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: idx,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let splitmix = |mut x: u64| -> u64 {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };

        // 1. rw55 random walk (+1 w.p. 0.55, -1 w.p. 0.45) most-recent-first (`ascents` <= limit).
        let rw55_orders: Vec<RestingOrderExposure> = {
            let mut m = 1_000_000_u128;
            (0..20_000_usize)
                .map(|i| {
                    if splitmix(i as u64 ^ 0xA5A5_5A5A) % 100 < 55 {
                        m += 1;
                    } else {
                        m -= 1;
                    }
                    mk_ord(m, m, 1 + (i as u64))
                })
                .collect()
        };

        // 2. Near-sorted ascending (`descents <= near_sorted_limit`) & near-sorted descending (`ascents <= near_sorted_limit`).
        let near_asc_orders: Vec<RestingOrderExposure> = (0..12_000_usize)
            .rev()
            .map(|i| {
                let m = if i % 4_000 == 0 {
                    100
                } else {
                    200 + (i as u128)
                };
                mk_ord(m, m, 1 + (i as u64))
            })
            .collect();
        let near_desc_orders: Vec<RestingOrderExposure> = (0..12_000_usize)
            .map(|i| {
                let m = if i % 4_000 == 0 {
                    100
                } else {
                    200 + (i as u128)
                };
                mk_ord(m, m, 1 + (i as u64))
            })
            .collect();

        // 3. Sawtooth (batches ascending).
        let sawtooth_orders: Vec<RestingOrderExposure> = (0..20_000_usize)
            .map(|i| {
                let batch = 10_usize;
                let b_idx = i / batch;
                let in_b = i % batch;
                let m = 100 + ((b_idx * 3 + in_b * 2_048) as u128);
                mk_ord(m, m, 1 + (i as u64))
            })
            .collect();

        // 4. Ladder2048 (2048 rounds x W levels).
        let ladder_orders: Vec<RestingOrderExposure> = (0..20_000_usize)
            .map(|i| {
                let rounds = 2_048_usize;
                let w = 20_000 / rounds + 1;
                let round = i / w;
                let level = i % w;
                let m = 100 + ((level * rounds + round) as u128);
                mk_ord(m, m, 1 + (i as u64))
            })
            .collect();

        // 5. Dense span == 4 * D (both `all_index_eq_mark` and constant `index`).
        let dense_4x_eq: Vec<RestingOrderExposure> = (0..12_000_usize)
            .map(|i| {
                let m = 100 + (((i * 7_919) % 12_000) as u128) * 4;
                mk_ord(m, m, 1)
            })
            .collect();
        let dense_4x_const_idx: Vec<RestingOrderExposure> = (0..12_000_usize)
            .map(|i| {
                let m = 100 + (((i * 7_919) % 12_000) as u128) * 4;
                mk_ord(m, 42, 1 + (i as u64))
            })
            .collect();

        for (label, orders) in [
            ("rw55", &rw55_orders),
            ("near_asc", &near_asc_orders),
            ("near_desc", &near_desc_orders),
            ("sawtooth", &sawtooth_orders),
            ("ladder2048", &ladder_orders),
            ("dense_4x_eq", &dense_4x_eq),
            ("dense_4x_const_idx", &dense_4x_const_idx),
        ] {
            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for o in orders {
                *oracle
                    .entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            let mut cache =
                IncrementalAccountCache::new(AccountId(11), sem, ft, tiers.clone()).unwrap();
            cache.rebuild(&[], orders, 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            cache.materialize_line_mark_heap(line_idx);
            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );
            let top = *oracle.keys().next_back().unwrap();
            assert_eq!(cache.lines.posless_top_pair[line_idx], top, "{label}");
        }
    }

    #[test]
    fn issue179_r18_04_dense_u128_max_no_overflow() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        for d in [10_000_usize, 20_000_usize] {
            for index_eq_mark in [true, false] {
                let mut orders: Vec<RestingOrderExposure> = (0..d)
                    .map(|i| {
                        let k = ((i * 7_919) % d) as u128;
                        let m = u128::MAX - (d as u128) + k;
                        let idx = if index_eq_mark { m } else { 7 };
                        mk_ord(m, idx)
                    })
                    .collect();
                let top_ord = mk_ord(u128::MAX, if index_eq_mark { u128::MAX } else { 7 });
                orders.push(top_ord);

                let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
                for o in &orders[..d] {
                    *oracle
                        .entry((o.mark_price_ticks, o.index_price_ticks))
                        .or_insert(0) += 1;
                }

                let mut cache =
                    IncrementalAccountCache::new(AccountId(179), sem, ft, tiers.clone()).unwrap();
                cache.rebuild(&[], &orders, 1);
                cache.remove_order(&top_ord).unwrap();

                let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
                validate_line_avl_state(&cache, line_idx, &oracle);
                assert_freshly_materialized_bf_only_neg1_or_0(
                    &cache,
                    cache.lines.posless_heap_root[line_idx],
                );

                // 200 descending cancels: exact AVL & fresh rebuild parity.
                for step in 1..=200_u128 {
                    let m = u128::MAX - step;
                    let idx = if index_eq_mark { m } else { 7 };
                    let rm = mk_ord(m, idx);
                    cache.remove_order(&rm).unwrap();
                    let cnt = oracle.get_mut(&(m, idx)).unwrap();
                    *cnt -= 1;
                    if *cnt == 0 {
                        oracle.remove(&(m, idx));
                    }
                }
                validate_line_avl_state(&cache, line_idx, &oracle);
            }
        }
    }

    #[test]
    fn issue180_r18_05_displaced_merge_and_teeth_fallbacks() {
        let _read_guard = unit_perf_read_guard();
        let make_arena_and_buf = |pairs: &[(u128, u128)]| -> (Vec<MarkPairNode>, Vec<u32>) {
            let arena = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
            (arena, buf)
        };

        // 1. Streaming AVL builders (`link_2way_merge_into_avl` and `link_kway_merge_into_avl`)
        //    must produce the exact same node-by-node AVL tree shape & bf as `link_sorted_mark_pair_avl`
        //    across edge sizes n = 2..=65.
        for n in [2_usize, 3, 4, 5, 6, 7, 8, 15, 16, 17, 63, 64, 65] {
            let pairs_sorted: Vec<(u128, u128)> = (0..n)
                .map(|i| (100 + (i as u128), 100 + (i as u128)))
                .collect();
            let (mut ref_arena, ref_buf) = make_arena_and_buf(&pairs_sorted);
            let ref_root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                &mut ref_arena,
                &ref_buf,
                0,
                n,
                EMPTY_NODE,
            );

            // 2-way merge: even then odd keys.
            let mut pairs_2way: Vec<(u128, u128)> = (0..n)
                .filter(|i| i % 2 == 0)
                .map(|i| (100 + (i as u128), 100 + (i as u128)))
                .collect();
            let split = pairs_2way.len();
            if split > 0 && split < n {
                pairs_2way.extend(
                    (0..n)
                        .filter(|i| i % 2 == 1)
                        .map(|i| (100 + (i as u128), 100 + (i as u128))),
                );
                let (mut a2, b2) = make_arena_and_buf(&pairs_2way);
                let (r2, top2) = IncrementalAccountCache::link_2way_merge_into_avl(
                    &mut a2,
                    &b2,
                    split,
                    &mut StreamAvlBuilder::empty(),
                );
                assert_eq!(
                    (a2[top2 as usize].mark, a2[top2 as usize].index),
                    pairs_sorted[n - 1]
                );
                assert_eq!(a2[r2 as usize].mark, ref_arena[ref_root as usize].mark);
                let mut q_ref = vec![ref_root];
                let mut q_2 = vec![r2];
                while let (Some(nr), Some(n2)) = (q_ref.pop(), q_2.pop()) {
                    assert_eq!(ref_arena[nr as usize].mark, a2[n2 as usize].mark, "n={n}");
                    assert_eq!(ref_arena[nr as usize].bf(), a2[n2 as usize].bf(), "n={n}");
                    assert_eq!(
                        ref_arena[nr as usize].avl_left != EMPTY_NODE,
                        a2[n2 as usize].avl_left != EMPTY_NODE
                    );
                    assert_eq!(
                        ref_arena[nr as usize].avl_right != EMPTY_NODE,
                        a2[n2 as usize].avl_right != EMPTY_NODE
                    );
                    if ref_arena[nr as usize].avl_left != EMPTY_NODE {
                        q_ref.push(ref_arena[nr as usize].avl_left);
                        q_2.push(a2[n2 as usize].avl_left);
                    }
                    if ref_arena[nr as usize].avl_right != EMPTY_NODE {
                        q_ref.push(ref_arena[nr as usize].avl_right);
                        q_2.push(a2[n2 as usize].avl_right);
                    }
                }
            }

            // 3-way merge when n >= 3.
            if n >= 3 {
                let mut pairs_3way = Vec::with_capacity(n);
                let mut splits = [0_u32; 2];
                for rem in 0..3_usize {
                    if rem > 0 {
                        splits[rem - 1] = pairs_3way.len() as u32;
                    }
                    for i in (rem..n).step_by(3) {
                        pairs_3way.push((100 + (i as u128), 100 + (i as u128)));
                    }
                }
                let (mut a3, mut b3) = make_arena_and_buf(&pairs_3way);
                let (r3, top3) =
                    IncrementalAccountCache::link_kway_merge_into_avl(&mut a3, &mut b3, &splits);
                assert_eq!(
                    (a3[top3 as usize].mark, a3[top3 as usize].index),
                    pairs_sorted[n - 1]
                );
                let mut q_ref = vec![ref_root];
                let mut q_3 = vec![r3];
                while let (Some(nr), Some(n3)) = (q_ref.pop(), q_3.pop()) {
                    assert_eq!(
                        ref_arena[nr as usize].mark, a3[n3 as usize].mark,
                        "3way n={n}"
                    );
                    assert_eq!(
                        ref_arena[nr as usize].bf(),
                        a3[n3 as usize].bf(),
                        "3way n={n}"
                    );
                    if ref_arena[nr as usize].avl_left != EMPTY_NODE {
                        q_ref.push(ref_arena[nr as usize].avl_left);
                        q_3.push(a3[n3 as usize].avl_left);
                    }
                    if ref_arena[nr as usize].avl_right != EMPTY_NODE {
                        q_ref.push(ref_arena[nr as usize].avl_right);
                        q_3.push(a3[n3 as usize].avl_right);
                    }
                }
            }
        }

        // 2. End-to-end materialize_line_mark_heap parity + bf ∈ {-1, 0} on all #183 shapes:
        //    near_asc_tail, blocks2, teeth2, teeth3, teeth16, teeth33, teeth65,
        //    lowtail64 (random & reversed), lowtail65 (random & reversed),
        //    highhead64 (random & reversed), highhead65 (random & reversed), and rw55.
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let mk_ord = |mark: u128, qty: u64| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: qty,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let splitmix = |mut x: u64| -> u64 {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        let d_n = 20_000_usize;
        let mut cases: Vec<(String, Vec<RestingOrderExposure>)> = Vec::new();

        // rw55
        let rw55_orders: Vec<RestingOrderExposure> = {
            let mut m = 1_000_000_u128;
            (0..d_n)
                .map(|i| {
                    if splitmix(i as u64 ^ 0xA5A5_5A5A) % 100 < 55 {
                        m += 1;
                    } else {
                        m -= 1;
                    }
                    mk_ord(m, 1 + (i as u64))
                })
                .collect()
        };
        cases.push(("rw55".into(), rw55_orders));

        // near_asc_tail
        let mut near_asc_tail: Vec<RestingOrderExposure> =
            (0..d_n - 1).map(|i| mk_ord(100 + (i as u128), 1)).collect();
        near_asc_tail.push(mk_ord(50, 1));
        cases.push(("near_asc_tail".into(), near_asc_tail));

        // blocks2 (two non-overlapping sorted blocks)
        let mut blocks2: Vec<RestingOrderExposure> = (0..d_n / 2)
            .map(|i| mk_ord(100_000 + (i as u128), 1))
            .collect();
        blocks2.extend((0..d_n / 2).map(|i| mk_ord(100 + (i as u128), 1)));
        cases.push(("blocks2".into(), blocks2));

        // blocks8 (8 permuted disjoint blocks)
        let mut blocks8: Vec<RestingOrderExposure> = Vec::with_capacity(d_n);
        let per_blk = d_n / 8;
        for blk in (0..8_usize).rev() {
            let base = 100 + (blk as u128) * 10_000;
            for i in 0..per_blk {
                blocks8.push(mk_ord(base + (i as u128), 1));
            }
        }
        cases.push(("blocks8".into(), blocks8));

        // teeth 2, 3, 4, 8, 16, 33, 65
        for &t_runs in &[2_usize, 3, 4, 8, 16, 33, 65] {
            let per_run = d_n / t_runs;
            let mut orders = Vec::with_capacity(per_run * t_runs);
            for r in 0..t_runs {
                for lvl in 0..per_run {
                    let m = 100 + ((lvl * t_runs + r) as u128);
                    orders.push(mk_ord(m, 1 + (orders.len() as u64)));
                }
            }
            cases.push((format!("teeth_t{t_runs}"), orders));
        }

        // long16short48: 16 interleaved long runs + 48 overlapping short runs of 64 keys.
        let mut long16short48: Vec<RestingOrderExposure> = Vec::with_capacity(d_n);
        let short_runs = 48_usize;
        let short_len = 64_usize;
        let long_total = d_n - short_runs * short_len;
        let long_per = long_total / 16;
        for r in 0..16_usize {
            for lvl in 0..long_per {
                let m = 100 + ((lvl * 16 + r) as u128) * 2;
                long16short48.push(mk_ord(m, 1 + (long16short48.len() as u64)));
            }
        }
        for s_run in 0..short_runs {
            for j in 0..short_len {
                let m = 100 + ((j * short_runs + s_run) as u128) * 2 + 1;
                long16short48.push(mk_ord(m, 1 + (long16short48.len() as u64)));
            }
        }
        cases.push(("long16short48".into(), long16short48));

        // lowtail64 & lowtail65 (random & reversed)
        for &k_tail in &[64_usize, 65] {
            let mut tail_vals: Vec<u128> = (1..=k_tail as u128).collect();
            let mut rev_orders: Vec<RestingOrderExposure> = (0..d_n - k_tail)
                .map(|i| mk_ord(1_000 + (i as u128), 1))
                .collect();
            for &v in tail_vals.iter().rev() {
                rev_orders.push(mk_ord(v, 1));
            }
            cases.push((format!("lowtail{k_tail}_reversed"), rev_orders));

            for i in (1..k_tail).rev() {
                let j = (splitmix(i as u64 ^ 0xCAFE) as usize) % (i + 1);
                tail_vals.swap(i, j);
            }
            let mut rand_orders: Vec<RestingOrderExposure> = (0..d_n - k_tail)
                .map(|i| mk_ord(1_000 + (i as u128), 1))
                .collect();
            for v in tail_vals {
                rand_orders.push(mk_ord(v, 1));
            }
            cases.push((format!("lowtail{k_tail}_random"), rand_orders));
        }

        // highhead64 & highhead65 (random & reversed)
        for &k_head in &[64_usize, 65] {
            let mut head_vals: Vec<u128> = (0..k_head).map(|i| 1_000_000 + (i as u128)).collect();
            let mut rev_orders: Vec<RestingOrderExposure> =
                head_vals.iter().rev().map(|&v| mk_ord(v, 1)).collect();
            rev_orders.extend((0..d_n - k_head).map(|i| mk_ord(100 + (i as u128), 1)));
            cases.push((format!("highhead{k_head}_reversed"), rev_orders));

            for i in (1..k_head).rev() {
                let j = (splitmix(i as u64 ^ 0xBEEF) as usize) % (i + 1);
                head_vals.swap(i, j);
            }
            let mut rand_orders: Vec<RestingOrderExposure> =
                head_vals.into_iter().map(|v| mk_ord(v, 1)).collect();
            rand_orders.extend((0..d_n - k_head).map(|i| mk_ord(100 + (i as u128), 1)));
            cases.push((format!("highhead{k_head}_random"), rand_orders));
        }

        for (label, orders) in &cases {
            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for o in orders {
                *oracle
                    .entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            let mut cache =
                IncrementalAccountCache::new(AccountId(180), sem, ft, tiers.clone()).unwrap();
            cache.rebuild(&[], orders, 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            cache.materialize_line_mark_heap(line_idx);
            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );
            let top = *oracle.keys().next_back().unwrap();
            assert_eq!(cache.lines.posless_top_pair[line_idx], top, "{label}");
            match &**label {
                "blocks2" => {
                    assert_eq!(
                        cache.materialize_scratch.rotate_fast_path_hits, 1,
                        "R20-07: blocks2 must hit rotate_left fast path"
                    );
                    assert_eq!(cache.materialize_scratch.disjoint_runs_fast_path_hits, 0);
                }
                "blocks8" => {
                    assert_eq!(cache.materialize_scratch.rotate_fast_path_hits, 0);
                    assert_eq!(
                        cache.materialize_scratch.disjoint_runs_fast_path_hits, 1,
                        "R20-04/R20-07: blocks8 must hit disjoint_runs fast path"
                    );
                }
                "teeth_t2" => {
                    assert_eq!(
                        cache.materialize_scratch.rotate_fast_path_hits, 0,
                        "{label} must not hit rotate fast path"
                    );
                    assert_eq!(
                        cache.materialize_scratch.disjoint_runs_fast_path_hits, 0,
                        "{label} must not hit disjoint_runs fast path"
                    );
                    assert_eq!(cache.materialize_scratch.kway_merge_hits, 0);
                    assert_eq!(cache.materialize_scratch.kway_merge_aborts, 0);
                }
                "teeth_t4" => {
                    assert_eq!(cache.materialize_scratch.rotate_fast_path_hits, 0);
                    assert_eq!(cache.materialize_scratch.disjoint_runs_fast_path_hits, 0);
                    assert_eq!(
                        cache.materialize_scratch.kway_merge_hits, 1,
                        "teeth_t4 must complete via k-way merge"
                    );
                    assert_eq!(cache.materialize_scratch.kway_merge_aborts, 0);
                }
                "teeth_t8" | "teeth_t16" | "long16short48" => {
                    assert_eq!(
                        cache.materialize_scratch.rotate_fast_path_hits, 0,
                        "{label} must not hit rotate fast path"
                    );
                    assert_eq!(
                        cache.materialize_scratch.disjoint_runs_fast_path_hits, 0,
                        "{label} must not hit disjoint_runs fast path"
                    );
                    assert_eq!(
                        cache.materialize_scratch.kway_merge_hits, 0,
                        "{label} must abort k-way merge"
                    );
                    assert_eq!(
                        cache.materialize_scratch.kway_merge_aborts, 1,
                        "{label} must record 1 k-way merge abort"
                    );
                }
                _ => {}
            }
        }
    }

    #[test]
    fn issue184_r19_07_wide_u128_leaf_and_250k_parity() {
        let make_arena_and_buf = |pairs: &[(u128, u128)]| -> (Vec<MarkPairNode>, Vec<u32>) {
            let arena = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
            (arena, buf)
        };
        let assert_sorted = |label: &str, arena: &[MarkPairNode], buf: &[u32]| {
            let mut seen = vec![false; buf.len()];
            for &idx in buf {
                assert!(!seen[idx as usize], "{label}: duplicate idx {idx}");
                seen[idx as usize] = true;
            }
            for w in buf.windows(2) {
                let a = &arena[w[0] as usize];
                let b = &arena[w[1] as usize];
                assert!(
                    (a.mark, a.index) <= (b.mark, b.index),
                    "{label}: out of order ({}, {}) > ({}, {})",
                    a.mark,
                    a.index,
                    b.mark,
                    b.index
                );
            }
        };

        // 1. Direct `sort_leaf_u64` on wide u128 spans (> u64::MAX) including top-64-bit ties.
        for &n in &[500_usize, 4_096, 8_192] {
            let wide_eq: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let hi = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xA1B2_C3D4)
                            & ((1_u64 << 36) - 1),
                    );
                    let m = (1_u128 << 100) + (hi << 64) + ((i as u128) & 0xFF);
                    (m, m)
                })
                .collect();
            let (arena, mut buf) = make_arena_and_buf(&wide_eq);
            let mut leaf = Vec::new();
            let mm = wide_eq.iter().map(|p| p.0).min().unwrap();
            let xm = wide_eq.iter().map(|p| p.0).max().unwrap();
            IncrementalAccountCache::sort_leaf_u64(
                &arena, &mut buf, &mut leaf, mm, xm, mm, xm, true,
            );
            assert_sorted(&format!("wide_eq_{n}"), &arena, &buf);

            // Top-64-bit ties with varying low 64 bits and varying index.
            let wide_ties: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let hi = u128::from((i % 16) as u64);
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(i as u64));
                    let m = (hi << 90) + lo;
                    let idx = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x5555,
                    ));
                    (m, idx)
                })
                .collect();
            let (arena_t, mut buf_t) = make_arena_and_buf(&wide_ties);
            let mm_t = wide_ties.iter().map(|p| p.0).min().unwrap();
            let xm_t = wide_ties.iter().map(|p| p.0).max().unwrap();
            let mi_t = wide_ties.iter().map(|p| p.1).min().unwrap();
            let xi_t = wide_ties.iter().map(|p| p.1).max().unwrap();
            IncrementalAccountCache::sort_leaf_u64(
                &arena_t, &mut buf_t, &mut leaf, mm_t, xm_t, mi_t, xi_t, false,
            );
            assert_sorted(&format!("wide_ties_{n}"), &arena_t, &buf_t);

            // Equal mark (`mark_span == 0`), `idx_span > u64::MAX` with top-64-bit ties.
            let idx_wide: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let hi = u128::from((i % 8) as u64);
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x7777,
                    ));
                    (42_u128, (hi << 96) + lo)
                })
                .collect();
            let (arena_i, mut buf_i) = make_arena_and_buf(&idx_wide);
            let mi_i = idx_wide.iter().map(|p| p.1).min().unwrap();
            let xi_i = idx_wide.iter().map(|p| p.1).max().unwrap();
            IncrementalAccountCache::sort_leaf_u64(
                &arena_i, &mut buf_i, &mut leaf, 42, 42, mi_i, xi_i, false,
            );
            assert_sorted(&format!("idx_wide_{n}"), &arena_i, &buf_i);
        }

        // 2. 250,000 random 100-bit `wide_u128` (`x == m`, shuffled): exact parity vs indirect sort,
        //    plus release timing proving `sample_sort_mark_pairs` beats `sort_small_mark_pairs_slice`.
        let n_wide = 250_000_usize;
        let wide_250k: Vec<(u128, u128)> = (0..n_wide)
            .map(|i| {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                        & ((1_u64 << 36) - 1),
                );
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x3333_4444,
                ));
                let m = 1_000 + ((hi << 64) | lo);
                (m, m)
            })
            .collect();
        let (mut arena_ss, mut buf_ss) = make_arena_and_buf(&wide_250k);
        let init_buf = buf_ss.clone();
        let mm = wide_250k.iter().map(|p| p.0).min().unwrap();
        let xm = wide_250k.iter().map(|p| p.0).max().unwrap();
        let mut scratch = MaterializeSortScratch::default();
        IncrementalAccountCache::sample_sort_mark_pairs(
            &mut arena_ss,
            &mut buf_ss,
            &mut scratch,
            mm,
            xm,
            mm,
            xm,
            true,
        );
        let mut buf_ind = init_buf.clone();
        IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_ss, &mut buf_ind);
        assert_eq!(buf_ss, buf_ind, "250k wide_u128 parity mismatch");

        #[cfg(not(debug_assertions))]
        {
            let _unit_perf_guard = unit_perf_write_guard();
            let mut ss_min = u128::MAX;
            let mut ind_min = u128::MAX;
            for _ in 0..5_usize {
                buf_ss.copy_from_slice(&init_buf);
                let t0 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena_ss,
                    &mut buf_ss,
                    &mut scratch,
                    mm,
                    xm,
                    mm,
                    xm,
                    true,
                );
                ss_min = ss_min.min(t0.elapsed().as_nanos());

                buf_ind.copy_from_slice(&init_buf);
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_ss, &mut buf_ind);
                ind_min = ind_min.min(t1.elapsed().as_nanos());
            }
            drop(_unit_perf_guard);
            assert!(
                ss_min < ind_min,
                "R19-07 wide_u128 250k: sample_sort ({ss_min} ns) must beat indirect_sort ({ind_min} ns)"
            );

            // R20-08: 1,000,000 random 100-bit `wide_u128` (`x == m`, shuffled): `ss_min < 0.95 * ind_min`.
            let n_wide_1m = 1_000_000_usize;
            let wide_1m: Vec<(u128, u128)> = (0..n_wide_1m)
                .map(|i| {
                    let hi = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x2222_3333)
                            & ((1_u64 << 36) - 1),
                    );
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x4444_5555,
                    ));
                    let m = 1_000 + ((hi << 64) | lo);
                    (m, m)
                })
                .collect();
            let (mut arena_1m, mut buf_1m_ss) = make_arena_and_buf(&wide_1m);
            let init_1m = buf_1m_ss.clone();
            let mm_1m = wide_1m.iter().map(|p| p.0).min().unwrap();
            let xm_1m = wide_1m.iter().map(|p| p.0).max().unwrap();
            let mut buf_1m_ind = init_1m.clone();
            let mut ss_1m_min = u128::MAX;
            let mut ind_1m_min = u128::MAX;
            let _unit_perf_guard = unit_perf_write_guard();
            for _ in 0..3_usize {
                buf_1m_ss.copy_from_slice(&init_1m);
                let t0 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena_1m,
                    &mut buf_1m_ss,
                    &mut scratch,
                    mm_1m,
                    xm_1m,
                    mm_1m,
                    xm_1m,
                    true,
                );
                ss_1m_min = ss_1m_min.min(t0.elapsed().as_nanos());

                buf_1m_ind.copy_from_slice(&init_1m);
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_1m, &mut buf_1m_ind);
                ind_1m_min = ind_1m_min.min(t1.elapsed().as_nanos());
            }
            drop(_unit_perf_guard);
            assert_eq!(buf_1m_ss, buf_1m_ind, "1M wide_u128 parity mismatch");
            assert!(
                ss_1m_min.saturating_mul(100) < ind_1m_min.saturating_mul(95),
                "R20-08 wide_u128 1M: sample_sort ({ss_1m_min} ns) must beat 0.95x indirect_sort ({ind_1m_min} ns)"
            );
        }
    }

    #[test]
    fn issue181_n18_p03_target_buckets_boundary_wide_u128_parity() {
        let _read_guard = unit_perf_read_guard();
        // R20-02/R21-01: uniform 2,048-key bucket ramp across all spans (top-40-bit leaf radix
        // + recursive tie-break handles > 40-bit buckets without shrinking bucket sizes).
        for &(n, expected_u64, expected_wide) in &[
            (8_193_usize, 2_usize, 2_usize),
            (12_288, 2, 2),
            (12_289, 4, 4),
            (16_384, 4, 4),
            (16_385, 16, 16),
            (32_768, 16, 16),
            (32_769, 24, 24),
            (65_536, 32, 32),
            (65_537, 40, 40),
            (131_072, 64, 64),
            (131_073, 72, 72),
            (262_144, 128, 128),
            (262_145, 136, 136),
        ] {
            assert_eq!(
                IncrementalAccountCache::sample_sort_target_buckets(n, 1_u128 << 40, 1_u128 << 40),
                expected_u64,
                "u64-radix bucket count mismatch at n={n}"
            );
            assert_eq!(
                IncrementalAccountCache::sample_sort_target_buckets(n, 0, 1_u128 << 40),
                expected_u64,
                "idx-only u64-radix bucket count mismatch at n={n}"
            );
            assert_eq!(
                IncrementalAccountCache::sample_sort_target_buckets(
                    n,
                    1_u128 << 100,
                    1_u128 << 100
                ),
                expected_wide,
                "wide u128 bucket count mismatch at n={n}"
            );
        }

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let den = 1_000_000_000_000_000_000_000_000_000_000_000_u128;
        let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: den,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };

        for &d in &[
            8_192_usize,
            8_193,
            16_384,
            16_385,
            32_768,
            32_769,
            65_536,
            65_537,
        ] {
            let orders: Vec<RestingOrderExposure> = (0..d)
                .map(|i| {
                    let hi = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                            & ((1_u64 << 36) - 1),
                    );
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x3333_4444,
                    ));
                    let m = 1_000 + ((hi << 64) | lo);
                    mk_ord(m, m ^ 0xDEAD_BEEF)
                })
                .collect();

            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for o in &orders {
                *oracle
                    .entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            let mut cache =
                IncrementalAccountCache::new(AccountId(181), sem, ft, tiers.clone()).unwrap();
            cache.reserve_resting_capacity(d + 8);
            cache.rebuild(&[], &orders, 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            cache.materialize_line_mark_heap(line_idx);
            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );
        }
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_randruns(k: usize, n: usize, seed: u64) -> Vec<(u128, u128)> {
        let mut runs = vec![Vec::new(); k];
        for i in 0..n {
            let r = (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ seed) as usize) % k;
            let m = 100 + (i as u128);
            runs[r].push((m, m));
        }
        let mut v = Vec::with_capacity(n);
        for run in runs {
            v.extend(run);
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_teethalt_64(n: usize) -> Vec<(u128, u128)> {
        let t = 64_usize;
        let per = n / t;
        let mut v = Vec::with_capacity(per * t);
        for r in 0..t {
            for lvl in 0..per {
                let phase = if (lvl & 1) == 0 { r } else { (t - 1) - r };
                let m = 100 + (lvl * t + phase) as u128;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_lateabort(pct: usize, t: usize, n: usize) -> Vec<(u128, u128)> {
        let raw_prefix = (n * pct) / 100;
        let rem = n - raw_prefix;
        let per = rem / t;
        let tail_len = per * t;
        let prefix_len = n - tail_len;
        let mut v = Vec::with_capacity(n);
        for i in 0..prefix_len {
            let m = 100 + (i as u128);
            v.push((m, m));
        }
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (prefix_len + lvl * t + r) as u128;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_teeth(t: usize, n: usize) -> Vec<(u128, u128)> {
        let per = n / t;
        let mut v = Vec::with_capacity(per * t);
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (lvl * t + r) as u128;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_teeth_exact(t: usize, n: usize, step: u128) -> Vec<(u128, u128)> {
        let mut v = Vec::with_capacity(n);
        let base_per = n / t;
        let extra = n % t;
        for r in 0..t {
            let cnt = base_per + usize::from(r < extra);
            for lvl in 0..cnt {
                let m = 100 + ((lvl * t + r) as u128) * step;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_long16short48(n: usize) -> Vec<(u128, u128)> {
        let short_runs = 48_usize;
        let short_len = 64_usize.min((n / 2) / short_runs);
        let short_total = short_runs * short_len;
        let long_per = (n - short_total) / 16;
        let mut v = Vec::with_capacity(n);
        for r in 0..16_usize {
            for lvl in 0..long_per {
                let m = 100 + ((lvl * 16 + r) * 2) as u128;
                v.push((m, m));
            }
        }
        for sr in 0..short_runs {
            for j in 0..short_len {
                let m = 100 + ((j * short_runs + sr) * 2 + 1) as u128;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_long1_short63x64(n: usize) -> Vec<(u128, u128)> {
        let short_runs = 63_usize;
        let short_len = 64_usize.min((n / 2) / short_runs);
        let long_len = n - short_runs * short_len;
        let mut v = Vec::with_capacity(n);
        for i in 0..long_len {
            let m = 100 + (i as u128) * 2;
            v.push((m, m));
        }
        for sr in 0..short_runs {
            for j in 0..short_len {
                let m = 100 + ((j * short_runs + sr) * 2 + 1) as u128;
                v.push((m, m));
            }
        }
        v
    }

    #[cfg(not(debug_assertions))]
    fn kway_test_burst64_f660(n: usize) -> Vec<(u128, u128)> {
        let t = 64_usize;
        let raw_prefix = (n * 660) / 1000;
        let rem = n - raw_prefix;
        let per = rem / t;
        let tail_len = per * t;
        let prefix_len = n - tail_len;
        let mut v = Vec::with_capacity(n);
        for i in 0..prefix_len {
            let m = 100 + (i as u128);
            v.push((m, m));
        }
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (prefix_len + lvl * t + r) as u128;
                v.push((m, m));
            }
        }
        v
    }

    fn kway_test_burst_sparse(t: usize, burst_len: usize, n: usize) -> Vec<(u128, u128)> {
        let total_burst = t * burst_len;
        let prefix_len = n - total_burst;
        let mut v = Vec::with_capacity(n);
        for i in 0..prefix_len {
            let m = 100 + (i as u128) * 10;
            v.push((m, m));
        }
        for r in 0..t {
            for lvl in 0..burst_len {
                let m = 100 + ((prefix_len + lvl * t + r) as u128) * 10;
                v.push((m, m));
            }
        }
        v
    }

    #[test]
    fn issue193_r21_kway_budget_counters_and_parity() {
        let _read_guard = unit_perf_read_guard();
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::Adr0014;
        let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 90,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let d_kway = if cfg!(debug_assertions) {
            20_000_usize
        } else {
            100_000_usize
        };
        let check_case = |label: &str, pairs: &[(u128, u128)], exp_hits: u64, exp_aborts: u64| {
            let orders: Vec<RestingOrderExposure> =
                pairs.iter().rev().map(|&(m, i)| mk_ord(m, i)).collect();
            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for &(m, i) in pairs {
                *oracle.entry((m, i)).or_insert(0) += 1;
            }
            let mut cache =
                IncrementalAccountCache::new(AccountId(193), sem, ft, tiers.clone()).unwrap();
            cache.reserve_resting_capacity(orders.len() + 8);
            cache.rebuild(&[], &orders, 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            cache.materialize_line_mark_heap(line_idx);
            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );
            assert_eq!(
                cache.materialize_scratch.kway_merge_hits, exp_hits,
                "{label}: kway_merge_hits mismatch"
            );
            assert_eq!(
                cache.materialize_scratch.kway_merge_aborts, exp_aborts,
                "{label}: kway_merge_aborts mismatch"
            );
        };

        // lowtail65 (random 1..=65 followed by ascending 1_000..) -> kway_merge_hits == 1
        {
            let mut tail: Vec<u128> = (1..=65_u128).collect();
            for i in (1..65_usize).rev() {
                let j = (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_BABE)
                    as usize)
                    % (i + 1);
                tail.swap(i, j);
            }
            let mut v: Vec<(u128, u128)> = tail.into_iter().map(|m| (m, m)).collect();
            v.extend((0..(d_kway - 65)).map(|i| (1_000 + (i as u128), 1_000 + (i as u128))));
            check_case("lowtail65", &v, 1, 0);
        }

        // teeth T=4 -> completes via k-way (hits == 1, aborts == 0)
        {
            let t = 4_usize;
            let per = d_kway / t;
            let mut v = Vec::with_capacity(per * t);
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + (lvl * t + r) as u128;
                    v.push((m, m));
                }
            }
            check_case("teeth_t4", &v, 1, 0);
        }

        // displaced_s4 -> complete via k-way (hits == 1, aborts == 0)
        {
            let mut v: Vec<(u128, u128)> = (0..d_kway)
                .map(|i| (100 + (i as u128), 100 + (i as u128)))
                .collect();
            for j in 0..4_usize {
                let pos = (j + 1) * (d_kway / 5);
                let tmp = v.remove(pos);
                v.insert(pos - 4, tmp);
            }
            check_case("displaced_s4", &v, 1, 0);
        }

        // blocks8_ov1key -> complete via k-way (hits == 1, aborts == 0)
        {
            let per = d_kway / 8;
            let mut v = Vec::with_capacity(d_kway);
            for blk in 0..8_usize {
                let base = blk * per;
                for j in 0..per {
                    let m = if blk + 1 < 8 && j == per - 1 {
                        100 + ((base + per) * 2 + 1) as u128
                    } else {
                        100 + ((base + j) * 2) as u128
                    };
                    v.push((m, m));
                }
            }
            check_case("blocks8_ov1key", &v, 1, 0);
        }

        // batches5x64 (long1 + 5x64 short overlapping runs) -> complete via k-way (hits == 1, aborts == 0)
        {
            let long_len = d_kway - 5 * 64;
            let mut v: Vec<(u128, u128)> = (0..long_len)
                .map(|i| {
                    let m = 100 + (i as u128) * 2;
                    (m, m)
                })
                .collect();
            for r in 0..5_usize {
                for j in 0..64_usize {
                    let m = 100 + ((j * 5 + r) * 2 + 1) as u128;
                    v.push((m, m));
                }
            }
            check_case("batches5x64", &v, 1, 0);
        }

        // long2_short8x32 (packed) and long2_short48x64 (scattered) -> complete via k-way (hits == 1, aborts == 0)
        for &(sr, sl, scattered) in &[(8_usize, 32_usize, false), (48, 64, true)] {
            let long_len = (d_kway - sr * sl) / 2;
            let mut v = Vec::with_capacity(d_kway);
            for r in 0..2_usize {
                for lvl in 0..long_len {
                    let m = 100 + ((lvl * 2 + r) * 2) as u128;
                    v.push((m, m));
                }
            }
            if scattered {
                let span_per_short = (long_len * 4) / sr;
                for r in 0..sr {
                    let base = r * span_per_short;
                    for j in 0..sl {
                        let m = 100 + ((base + j * 2) + 1) as u128;
                        v.push((m, m));
                    }
                }
            } else {
                for r in 0..sr {
                    for j in 0..sl {
                        let m = 100 + ((j * sr + r) * 2 + 1) as u128;
                        v.push((m, m));
                    }
                }
            }
            check_case(&format!("long2_short{sr}x{sl}"), &v, 1, 0);
        }

        // teeth_t5, teeth_t8, teeth_t16, long16short48 -> abort early to sample_sort (hits == 0, aborts == 1)
        for &t in &[5_usize, 8, 16] {
            let per = d_kway / t;
            let mut v = Vec::with_capacity(per * t);
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + (lvl * t + r) as u128;
                    v.push((m, m));
                }
            }
            check_case(&format!("teeth_t{t}"), &v, 0, 1);
        }
        {
            let short_total = 48 * 64;
            let long_per = (d_kway - short_total) / 16;
            let mut v = Vec::with_capacity(d_kway);
            for r in 0..16_usize {
                for lvl in 0..long_per {
                    let m = 100 + ((lvl * 16 + r) * 2) as u128;
                    v.push((m, m));
                }
            }
            for sr in 0..48_usize {
                for j in 0..64_usize {
                    let m = 100 + ((j * 48 + sr) * 2 + 1) as u128;
                    v.push((m, m));
                }
            }
            check_case("long16short48", &v, 0, 1);
        }

        let gen_burst_sparse = kway_test_burst_sparse;
        // R23-05/06/09: sparse teeth_8_2/16_2/burst_16_400/lateteeth_70_8/blocks_64_100 +
        // earlyteeth_70_16/70_64 complete via k-way merge (hits == 1, aborts == 0).
        {
            let gen_teeth_sparse = |t: usize, run_stride: usize, n: usize| -> Vec<(u128, u128)> {
                let per = n / t;
                let mut v = Vec::with_capacity(per * t);
                for r in 0..t {
                    for lvl in 0..per {
                        let grp = lvl / run_stride;
                        let off = lvl % run_stride;
                        let idx = (grp * t + r) * run_stride + off;
                        let m = 100 + (idx as u128) * 10;
                        v.push((m, m));
                    }
                }
                v
            };
            let gen_earlyteeth = |pct: usize, t: usize, n: usize| -> Vec<(u128, u128)> {
                let teeth_total = (n * (100 - pct)) / 100;
                let per = teeth_total / t;
                let mut v = Vec::with_capacity(n);
                for r in 0..t {
                    for lvl in 0..per {
                        let m = 100 + (lvl * t + r) as u128;
                        v.push((m, m));
                    }
                }
                for i in (per * t)..n {
                    let m = 100 + (i as u128);
                    v.push((m, m));
                }
                v
            };
            let gen_lateteeth_sparse = |pct: usize, t: usize, n: usize| -> Vec<(u128, u128)> {
                let prefix_len = (n * pct) / 100;
                let per = (n - prefix_len) / t;
                let mut v = Vec::with_capacity(n);
                for i in 0..prefix_len {
                    let m = 100 + (i as u128) * 10;
                    v.push((m, m));
                }
                for r in 0..t {
                    for lvl in 0..per {
                        let m = 100 + ((prefix_len + lvl * t + r) as u128) * 10;
                        v.push((m, m));
                    }
                }
                v
            };
            let gen_blocks_sparse = |k: usize, ov: usize, n: usize| -> Vec<(u128, u128)> {
                let per = n / k;
                let mut v = Vec::with_capacity(per * k);
                for blk in 0..k {
                    let base = blk * (per - ov);
                    for j in 0..per {
                        let m = 100 + (((base + j) * k + blk) as u128) * 10;
                        v.push((m, m));
                    }
                }
                v
            };
            check_case("teeth_8_2_sparse", &gen_teeth_sparse(8, 2, d_kway), 1, 0);
            check_case("teeth_16_2_sparse", &gen_teeth_sparse(16, 2, d_kway), 1, 0);
            {
                let (exp_burst_hits, exp_burst_aborts) = if cfg!(debug_assertions) {
                    (0_u64, 1_u64)
                } else {
                    (1_u64, 0_u64)
                };
                check_case(
                    "burst_16_400_sparse",
                    &gen_burst_sparse(16, 400, d_kway),
                    exp_burst_hits,
                    exp_burst_aborts,
                );
            }
            check_case(
                "lateteeth_70_8_sparse",
                &gen_lateteeth_sparse(70, 8, d_kway),
                1,
                0,
            );
            check_case(
                "blocks_64_100_sparse",
                &gen_blocks_sparse(64, 100, d_kway),
                1,
                0,
            );
            check_case("earlyteeth_70_16", &gen_earlyteeth(70, 16, d_kway), 1, 0);
            check_case("earlyteeth_70_64", &gen_earlyteeth(70, 64, d_kway), 1, 0);

            // R24-02 / R25 (#208): disp16 and disp64 across shifts (4, 16, half-run) at
            // d = 1,500, 3,000, 5,120, 8,192 (dense & sparse) must complete via k-way merge.
            let gen_disp =
                |runs_k: usize, n: usize, shift: usize, step: u128| -> Vec<(u128, u128)> {
                    let mut pairs: Vec<(u128, u128)> = (0..n)
                        .map(|i| {
                            let s = 100 + (i as u128) * step;
                            (s, s)
                        })
                        .collect();
                    for j in 0..(runs_k - 1) {
                        let pos = (j + 1) * (n / runs_k);
                        let tmp = pairs.remove(pos);
                        pairs.insert(pos.saturating_sub(shift), tmp);
                    }
                    pairs
                };
            for &d_disp in &[1_500_usize, 3_000, 5_120, 8_192] {
                for runs_k in [16_usize, 64] {
                    let half_run = (d_disp / runs_k) / 2;
                    for shift in [4_usize, 16, half_run] {
                        for &(kind, step) in &[("dense", 1_u128), ("sparse", 10_u128)] {
                            check_case(
                                &format!("disp{runs_k}_s{shift}_{kind}_d{d_disp}"),
                                &gen_disp(runs_k, d_disp, shift, step),
                                1,
                                0,
                            );
                        }
                    }
                }
            }
        }

        // #202 (R26-04): sparse teeth_5_1 and teeth_9_1 must complete via k-way across small/mid d.
        {
            let gen_teeth_sparse = |t: usize, n: usize, step: u128| -> Vec<(u128, u128)> {
                let mut v = Vec::with_capacity(n);
                let base_per = n / t;
                let extra = n % t;
                for r in 0..t {
                    let cnt = base_per + usize::from(r < extra);
                    for lvl in 0..cnt {
                        let m = 100 + ((lvl * t + r) as u128) * step;
                        v.push((m, m));
                    }
                }
                v
            };
            check_case(
                "teeth_5_sparse_dkway",
                &gen_teeth_sparse(5, d_kway, 10),
                1,
                0,
            );
            check_case(
                "teeth_9_sparse_dkway",
                &gen_teeth_sparse(9, d_kway, 10),
                1,
                0,
            );
        }

        #[cfg(not(debug_assertions))]
        {
            let gen_randruns = kway_test_randruns;
            let gen_teeth = kway_test_teeth;
            let gen_burst64_f660 = kway_test_burst64_f660;
            let gen_teeth_exact = |t: usize, n: usize, step: u128| -> Vec<(u128, u128)> {
                let mut v = Vec::with_capacity(n);
                let base_per = n / t;
                let extra = n % t;
                for r in 0..t {
                    let cnt = base_per + usize::from(r < extra);
                    for lvl in 0..cnt {
                        let m = 100 + ((lvl * t + r) as u128) * step;
                        v.push((m, m));
                    }
                }
                v
            };
            // #202 (R26-04): sparse teeth_5_1 & teeth_9_1 complete at d = 131_073 & 200_000,
            // while dense teeth_5..9 and dense teethc8c2 / teethc16c2 abort <= 200_000.
            for &d_mid in &[131_073_usize, 200_000] {
                for &t in &[5_usize, 9] {
                    check_case(
                        &format!("teeth_{t}_sparse_d{d_mid}"),
                        &gen_teeth_exact(t, d_mid, 10),
                        1,
                        0,
                    );
                }
                for &t in &[5_usize, 7, 8, 9] {
                    check_case(
                        &format!("teeth_{t}_dense_d{d_mid}"),
                        &gen_teeth_exact(t, d_mid, 1),
                        0,
                        1,
                    );
                }
            }
            for &d_tc in &[100_000_usize, 200_000] {
                for &t in &[8_usize, 16] {
                    let base_per = d_tc / t;
                    let extra = d_tc % t;
                    let mut v = Vec::with_capacity(d_tc);
                    for r in 0..t {
                        let cnt = base_per + usize::from(r < extra);
                        for lvl in 0..cnt {
                            let raw = lvl * t + r;
                            let m = 100 + (raw / 2) as u128;
                            let x = 1_000 + u128::from((r * base_per + lvl) as u64);
                            v.push((m, x));
                        }
                    }
                    check_case(&format!("teethc{t}c2_d{d_tc}"), &v, 0, 1);
                }
            }
            // #202 (R26-04): proportional burst_16_400 (6.4% tail) also completes across 131k..1M.
            for &d_bp in &[131_072_usize, 262_144, 500_000, 1_000_000] {
                let burst_len = (d_bp * 400) / 100_000;
                let burst_sparse = gen_burst_sparse(16, burst_len, d_bp);
                let burst_dense: Vec<(u128, u128)> = burst_sparse
                    .iter()
                    .map(|&(m, _)| {
                        let v = 100 + (m - 100) / 10;
                        (v, v)
                    })
                    .collect();
                check_case(
                    &format!("burst_16_400_prop_dense_d{d_bp}"),
                    &burst_dense,
                    1,
                    0,
                );
                check_case(
                    &format!("burst_16_400_prop_sparse_d{d_bp}"),
                    &burst_sparse,
                    1,
                    0,
                );
            }

            // Large-d (262,144 / 499,999 / 524,288 / 1,000,000) k-way counter pins (R24-05 / R25-04):
            // teeth_t5..t9 & burst_16_400 complete (dense & sparse), while teeth_t16 & burst64_f660 abort.
            for &d_large in &[262_144_usize, 499_999, 524_288, 1_000_000] {
                for &t in &[5_usize, 7, 8, 9] {
                    let dense = gen_teeth(t, d_large);
                    check_case(&format!("teeth_t{t}_dense_d{d_large}"), &dense, 1, 0);
                    let sparse: Vec<(u128, u128)> =
                        dense.into_iter().map(|(m, _)| (m * 10, m * 10)).collect();
                    check_case(&format!("teeth_t{t}_sparse_d{d_large}"), &sparse, 1, 0);
                }
                let burst_sparse = gen_burst_sparse(16, 400, d_large);
                let burst_dense: Vec<(u128, u128)> = burst_sparse
                    .iter()
                    .map(|&(m, _)| {
                        let v = 100 + (m - 100) / 10;
                        (v, v)
                    })
                    .collect();
                check_case(
                    &format!("burst_16_400_dense_d{d_large}"),
                    &burst_dense,
                    1,
                    0,
                );
                check_case(
                    &format!("burst_16_400_sparse_d{d_large}"),
                    &burst_sparse,
                    1,
                    0,
                );
                check_case(
                    &format!("teeth_t16_d{d_large}"),
                    &gen_teeth(16, d_large),
                    0,
                    1,
                );
                check_case(
                    &format!("burst64_f660_d{d_large}"),
                    &gen_burst64_f660(d_large),
                    0,
                    1,
                );
            }
            // R24-07: sparse randruns_8/12/16 and teeth_16_1 must abort across d=1,500..100,000.
            for &d_sparse in &[1_500_usize, 3_000, 10_000, 100_000] {
                for &k in &[8_usize, 12, 16] {
                    let sparse_rr: Vec<(u128, u128)> =
                        gen_randruns(k, d_sparse, 0x5241_4E44_u64 ^ (k as u64))
                            .into_iter()
                            .map(|(m, _)| (m * 10, m * 10))
                            .collect();
                    check_case(
                        &format!("randruns_{k}_sparse_d{d_sparse}"),
                        &sparse_rr,
                        0,
                        1,
                    );
                }
                let sparse_t16: Vec<(u128, u128)> = gen_teeth(16, d_sparse)
                    .into_iter()
                    .map(|(m, _)| (m * 10, m * 10))
                    .collect();
                check_case(&format!("teeth_16_1_sparse_d{d_sparse}"), &sparse_t16, 0, 1);
            }
        }
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn issue193_r21_kway_budget_perf_guards() {
        let gen_teeth = kway_test_teeth;
        let gen_teeth_exact = kway_test_teeth_exact;
        let gen_long16short48 = kway_test_long16short48;
        let gen_long1_short63x64 = kway_test_long1_short63x64;
        let gen_burst64_f660 = kway_test_burst64_f660;
        let gen_randruns = kway_test_randruns;
        let gen_teethalt_64 = kway_test_teethalt_64;
        let gen_lateabort = kway_test_lateabort;
        let gen_burst_sparse = kway_test_burst_sparse;

        let _unit_perf_guard = unit_perf_write_guard();
        let d_perf = 100_000_usize;
        let mut scratch = MaterializeSortScratch::default();
        scratch.ensure_full_reserved();

        let prep_kway = |pairs: &[(u128, u128)]| {
            let n = pairs.len();
            let arena: Vec<MarkPairNode> = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let buf: Vec<u32> = (0..u32::try_from(n).unwrap()).collect();
            let mut splits = Vec::new();
            let mut mm = u128::MAX;
            let mut xm = 0_u128;
            let mut mi = u128::MAX;
            let mut xi = 0_u128;
            let mut all_eq = true;
            for i in 0..n {
                let (m, idx) = pairs[i];
                mm = mm.min(m);
                xm = xm.max(m);
                mi = mi.min(idx);
                xi = xi.max(idx);
                all_eq &= m == idx;
                if i > 0 && pairs[i - 1] > pairs[i] {
                    splits.push(i as u32);
                }
            }
            (arena, buf, splits, mm, xm, mi, xi, all_eq)
        };

        let run_budgeted = |arena: &mut Vec<MarkPairNode>,
                            buf: &mut Vec<u32>,
                            splits: &[u32],
                            scratch: &mut MaterializeSortScratch,
                            mm: u128,
                            xm: u128,
                            mi: u128,
                            xi: u128,
                            all_eq: bool| {
            let n = buf.len();
            let is_sparse = xm.saturating_sub(mm) > (n as u128).saturating_mul(4);
            match IncrementalAccountCache::try_link_kway_merge_into_avl(
                arena,
                buf,
                splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                true,
                is_sparse,
            ) {
                KWayMergeOutcome::Completed { root, top } => {
                    std::hint::black_box((root, top));
                }
                KWayMergeOutcome::EarlyAbort => {
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        arena, buf, scratch, mm, xm, mi, xi, all_eq,
                    );
                    let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                        arena, buf, 0, n, EMPTY_NODE,
                    );
                    std::hint::black_box((root, buf[n - 1]));
                }
                KWayMergeOutcome::SuffixAbort { rem, sub_min_mark } => {
                    let (sub_min_i, sub_max_i) = if all_eq { (sub_min_mark, xm) } else { (mi, xi) };
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        arena,
                        &mut buf[..rem],
                        scratch,
                        sub_min_mark,
                        xm,
                        sub_min_i,
                        sub_max_i,
                        all_eq,
                    );
                    let res = scratch.kway_avl.finish_slice_raw(arena, &buf[..rem]);
                    std::hint::black_box(res);
                }
            }
        };

        // R22-P01/P02 (#193 / #250): paired alternating median with 1 untimed warmup
        // (`<= 1.150x` forced sample sort). Post-#250 (`active > 16 && !is_sparse` transition
        // window abort + `StreamAvlBuilder::finish_slice_raw` local stack on `SuffixAbort`),
        // measured arm64 ratios: `burst64_f660 d=2000 ~0.957x`, `d=3000 ~0.832x`, `d=10000 ~0.591x`,
        // `teeth_t65 d=2000 ~1.082x`, `long16short48 d=2000 ~1.086x`, `long1_short63x64 d=2000 ~1.062x`.
        for &d_small in &[2_000_usize, 3_000, 10_000] {
            let small_cases = [
                ("teeth_t65", gen_teeth(65, d_small)),
                ("long16short48", gen_long16short48(d_small)),
                ("burst64_f660", gen_burst64_f660(d_small)),
                ("long1_short63x64", gen_long1_short63x64(d_small)),
            ];
            for (label, pairs) in small_cases {
                let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
                let n = init_buf.len();
                let mut buf = init_buf.clone();
                // 1 untimed warmup before 11 alternating paired (budgeted, sample_sort) /
                // (sample_sort, budgeted) iterations.
                buf.copy_from_slice(&init_buf);
                run_budgeted(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                let warm_root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                    &mut arena, &buf, 0, n, EMPTY_NODE,
                );
                std::hint::black_box(warm_root);

                let mut ratios = Vec::with_capacity(11);
                for iter in 0..11_usize {
                    let (t_b, t_s) = if (iter & 1) == 0 {
                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        run_budgeted(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_b = t0.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                            &mut arena, &buf, 0, n, EMPTY_NODE,
                        );
                        std::hint::black_box(root);
                        let dt_s = t1.elapsed().as_nanos();
                        (dt_b, dt_s)
                    } else {
                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                            &mut arena, &buf, 0, n, EMPTY_NODE,
                        );
                        std::hint::black_box(root);
                        let dt_s = t1.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        run_budgeted(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_b = t0.elapsed().as_nanos();
                        (dt_b, dt_s)
                    };
                    ratios.push((t_b * 1_000) / t_s.max(1));
                }
                ratios.sort_unstable();
                let med_ratio = ratios[5];
                eprintln!(
                    "R22-P01/P02 {label} d={d_small}: paired_med={:.3}x",
                    med_ratio as f64 / 1_000.0
                );
                assert!(
                    med_ratio <= 1_150,
                    "R22-P01/P02 {label} d={d_small}: paired median ratio ({:.3}x) > 1.150x forced sample sort",
                    med_ratio as f64 / 1_000.0
                );
            }
        }

        let cases = [
            (
                "randruns_8",
                gen_randruns(8, d_perf, 0x5241_4E44_u64 ^ 8),
                false,
            ),
            (
                "randruns_16",
                gen_randruns(16, d_perf, 0x5241_4E44_u64 ^ 16),
                false,
            ),
            ("teethalt_64", gen_teethalt_64(d_perf), false),
            ("lateabort_74_16", gen_lateabort(74, 16, d_perf), true),
        ];
        for (label, pairs, check_unbudgeted) in cases {
            let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
            let n = init_buf.len();
            let mut buf = init_buf.clone();
            let mut budgeted_min = u128::MAX;
            let mut ss_link_min = u128::MAX;
            let mut unbudgeted_min = u128::MAX;

            for _ in 0..7_usize {
                buf.copy_from_slice(&init_buf);
                let t0 = std::time::Instant::now();
                run_budgeted(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                budgeted_min = budgeted_min.min(t0.elapsed().as_nanos());

                buf.copy_from_slice(&init_buf);
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                    &mut arena, &buf, 0, n, EMPTY_NODE,
                );
                std::hint::black_box(root);
                ss_link_min = ss_link_min.min(t1.elapsed().as_nanos());

                if check_unbudgeted {
                    buf.copy_from_slice(&init_buf);
                    let t2 = std::time::Instant::now();
                    let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    if let KWayMergeOutcome::Completed { root, top } = res {
                        std::hint::black_box((root, top));
                    }
                    unbudgeted_min = unbudgeted_min.min(t2.elapsed().as_nanos());
                }
            }
            eprintln!(
                "R22-01/02 {label} d={d_perf}: budgeted={budgeted_min} ns, ss_link={ss_link_min} ns, unbudgeted={unbudgeted_min} ns, ratio={:.3}x",
                (budgeted_min as f64) / (ss_link_min.max(1) as f64)
            );
            if check_unbudgeted {
                let best_ref = ss_link_min.min(unbudgeted_min);
                assert!(
                    budgeted_min.saturating_mul(100) <= best_ref.saturating_mul(110),
                    "R22-02 {label}: budgeted ({budgeted_min} ns) > 1.10x min(ss_link={ss_link_min}, unbudgeted={unbudgeted_min})"
                );
            } else {
                assert!(
                    budgeted_min.saturating_mul(100) < ss_link_min.saturating_mul(115),
                    "R22-01 {label}: budgeted ({budgeted_min} ns) >= 1.15x ss_link ({ss_link_min} ns)"
                );
            }
        }

        // R24-06: completed budgeted k-way merge vs unbudgeted merge on displaced_16 (<= 1.120x).
        for &(d_kway_perf, iters) in &[(10_000_usize, 15_usize), (1_000_000_usize, 7_usize)] {
            let mut pairs: Vec<(u128, u128)> = (0..d_kway_perf)
                .map(|i| {
                    let s = 100 + (i as u128) * 10;
                    (s, s)
                })
                .collect();
            for j in 0..15_usize {
                let pos = (j + 1) * (d_kway_perf / 16);
                let tmp = pairs.remove(pos);
                pairs.insert(pos - 4, tmp);
            }
            let (mut arena, init_buf, splits, _, _, _, _, _) = prep_kway(&pairs);
            let mut buf = init_buf.clone();
            // 1 untimed warmup before alternating (on, off) / (off, on) iterations.
            buf.copy_from_slice(&init_buf);
            let res_warm = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                true,
                true,
            );
            assert!(
                matches!(res_warm, KWayMergeOutcome::Completed { .. }),
                "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
            );
            buf.copy_from_slice(&init_buf);
            let res_warm_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                false,
                false,
            );
            if let KWayMergeOutcome::Completed { root, top } = res_warm_off {
                std::hint::black_box((root, top));
            }
            let mut ratios = Vec::with_capacity(iters);
            for iter in 0..iters {
                let (dt_on, dt_off) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t_on = std::time::Instant::now();
                    let res_on = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        true,
                        true,
                    );
                    let dt_on = t_on.elapsed().as_nanos();
                    assert!(
                        matches!(res_on, KWayMergeOutcome::Completed { .. }),
                        "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
                    );

                    buf.copy_from_slice(&init_buf);
                    let t_off = std::time::Instant::now();
                    let res_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    let dt_off = t_off.elapsed().as_nanos();
                    if let KWayMergeOutcome::Completed { root, top } = res_off {
                        std::hint::black_box((root, top));
                    }
                    (dt_on, dt_off)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t_off = std::time::Instant::now();
                    let res_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    let dt_off = t_off.elapsed().as_nanos();
                    if let KWayMergeOutcome::Completed { root, top } = res_off {
                        std::hint::black_box((root, top));
                    }

                    buf.copy_from_slice(&init_buf);
                    let t_on = std::time::Instant::now();
                    let res_on = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        true,
                        true,
                    );
                    let dt_on = t_on.elapsed().as_nanos();
                    assert!(
                        matches!(res_on, KWayMergeOutcome::Completed { .. }),
                        "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
                    );
                    (dt_on, dt_off)
                };
                ratios.push((dt_on * 1_000) / dt_off.max(1));
            }
            ratios.sort_unstable();
            let med_ratio = ratios[iters / 2];
            eprintln!(
                "R24-06 displaced_16 d={d_kway_perf}: on/off paired_med={:.3}x",
                med_ratio as f64 / 1_000.0
            );
            assert!(
                med_ratio <= 1_120,
                "R24-06 displaced_16 d={d_kway_perf}: completed budgeted k-way on/off paired_med={:.3}x > 1.120x",
                med_ratio as f64 / 1_000.0
            );
        }

        // R24-02 (#208): disp16, disp64 (shifts 4, 16, half-run), and lateteeth64x74 at d = 3,000 and 8,192
        // must stay <= 1.150x forced k-way.
        let gen_disp_sparse = |runs_k: usize, n: usize, shift: usize| -> Vec<(u128, u128)> {
            let mut pairs: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let s = 100 + (i as u128) * 10;
                    (s, s)
                })
                .collect();
            for j in 0..(runs_k - 1) {
                let pos = (j + 1) * (n / runs_k);
                let tmp = pairs.remove(pos);
                pairs.insert(pos.saturating_sub(shift), tmp);
            }
            pairs
        };
        for &d_pre in &[3_000_usize, 8_192] {
            let h16 = (d_pre / 16) / 2;
            let h64 = (d_pre / 64) / 2;
            let mut r24_02_cases: Vec<(String, Vec<(u128, u128)>)> = Vec::new();
            for &(runs_k, half) in &[(16_usize, h16), (64_usize, h64)] {
                for &shift in &[4_usize, 16, half] {
                    r24_02_cases.push((
                        format!("disp{runs_k}_s{shift}"),
                        gen_disp_sparse(runs_k, d_pre, shift),
                    ));
                }
            }
            r24_02_cases.push(("lateteeth64x74".to_string(), gen_lateabort(74, 64, d_pre)));
            for (label, pairs) in r24_02_cases {
                let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
                let mut buf = init_buf.clone();
                // 1 untimed warmup before alternating iterations.
                buf.copy_from_slice(&init_buf);
                run_budgeted(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                buf.copy_from_slice(&init_buf);
                let res_warm = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                if let KWayMergeOutcome::Completed { root, top } = res_warm {
                    std::hint::black_box((root, top));
                }
                let mut ratios = Vec::with_capacity(11);
                for iter in 0..11_usize {
                    let (dt_on, dt_off) = if (iter & 1) == 0 {
                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        run_budgeted(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_on = t0.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch.kway_heap,
                            &mut scratch.kway_avl,
                            false,
                            false,
                        );
                        if let KWayMergeOutcome::Completed { root, top } = res {
                            std::hint::black_box((root, top));
                        }
                        let dt_off = t1.elapsed().as_nanos();
                        (dt_on, dt_off)
                    } else {
                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch.kway_heap,
                            &mut scratch.kway_avl,
                            false,
                            false,
                        );
                        if let KWayMergeOutcome::Completed { root, top } = res {
                            std::hint::black_box((root, top));
                        }
                        let dt_off = t1.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        run_budgeted(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_on = t0.elapsed().as_nanos();
                        (dt_on, dt_off)
                    };
                    ratios.push((dt_on * 1_000) / dt_off.max(1));
                }
                ratios.sort_unstable();
                let med_ratio = ratios[5];
                eprintln!(
                    "R24-02 {label} d={d_pre}: budgeted/kway paired_med={:.3}x",
                    med_ratio as f64 / 1_000.0
                );
                assert!(
                    med_ratio <= 1_150,
                    "R24-02 {label} d={d_pre}: budgeted/kway paired_med={:.3}x > 1.150x",
                    med_ratio as f64 / 1_000.0
                );
            }
        }

        // R25-13 / R26-02 (#233): public multi-run dispatch (link_multi_runs_into_avl) vs
        // forced k-way merge on the exact same input using paired alternating median (>= 9
        // pairs, 11 pairs after warmup, <= 1.100x).
        // Measured release distributions (pub/kway):
        // - arm64: blocks8ov0 dense 0.88x..0.96x, sparse 0.93x..0.99x;
        //          blocks64ov0 dense 0.88x..0.95x, sparse 0.88x..0.97x;
        //          blocks8ov2 dense/sparse (d >= 8,192) 0.99x..1.03x.
        // - x86_64 (R26-02, prior kway_avl.push memory stack): 1.13x..1.53x; switching
        //   try_link_disjoint_runs_into_avl to init_raw + push_raw local stack with O(k)
        //   overlap exit keeps public dispatch faster/within <= 1.100x across d = 2,730..100,000.
        let gen_blocks_ov = |k_blk: usize, ov: usize, d: usize, step: u128| -> Vec<(u128, u128)> {
            let mut pairs = Vec::with_capacity(d);
            let base_per = d / k_blk;
            let extra = d % k_blk;
            let stride = base_per.saturating_sub(ov).max(1);
            for b in 0..k_blk {
                let len = base_per + usize::from(b < extra);
                let rev_blk = k_blk - 1 - b;
                for i in 0..len {
                    let m = if ov > 0 {
                        100 + (((rev_blk * stride + i) * 2 + (b & 1)) as u128) * step
                    } else {
                        100 + ((rev_blk * (base_per + 2) + i) as u128) * step
                    };
                    pairs.push((m, m));
                }
            }
            pairs
        };
        let mut pin_disjoint_dispatch_vs_kway =
            |label: &str, pairs: &[(u128, u128)], max_ratio: u128| {
                let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(pairs);
                let d = init_buf.len();
                let is_sparse = xm.saturating_sub(mm) > (d as u128).saturating_mul(4);
                let mut buf = init_buf.clone();
                // 1 untimed warmup of both paths.
                let _ = IncrementalAccountCache::link_multi_runs_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                buf.copy_from_slice(&init_buf);
                let warm_kw = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    is_sparse,
                );
                assert!(matches!(warm_kw, KWayMergeOutcome::Completed { .. }));

                const PAIRS_233: usize = 11;
                let mut ratios = Vec::with_capacity(PAIRS_233);
                for iter in 0..PAIRS_233 {
                    let (dt_pub, dt_kw) = if (iter & 1) == 0 {
                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        std::hint::black_box(r0);

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        let r1 = IncrementalAccountCache::try_link_kway_merge_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch.kway_heap,
                            &mut scratch.kway_avl,
                            false,
                            is_sparse,
                        );
                        let d1 = t1.elapsed().as_nanos().max(1);
                        assert!(matches!(r1, KWayMergeOutcome::Completed { .. }));
                        (d0, d1)
                    } else {
                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        let r1 = IncrementalAccountCache::try_link_kway_merge_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch.kway_heap,
                            &mut scratch.kway_avl,
                            false,
                            is_sparse,
                        );
                        let d1 = t1.elapsed().as_nanos().max(1);
                        assert!(matches!(r1, KWayMergeOutcome::Completed { .. }));

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                            &mut arena,
                            &mut buf,
                            &splits,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        std::hint::black_box(r0);
                        (d0, d1)
                    };
                    ratios.push((dt_pub * 1_000) / dt_kw);
                }
                ratios.sort_unstable();
                let med = ratios[PAIRS_233 / 2];
                eprintln!(
                    "R25-13/R26-02 (#233) {label}: dispatch/kway paired_med={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= max_ratio,
                    "R25-13/R26-02 (#233) {label}: dispatch/kway paired_med={:.3}x > {:.3}x",
                    med as f64 / 1_000.0,
                    max_ratio as f64 / 1_000.0
                );
            };

        for &(k_blk, ov, shape_name) in &[
            (8_usize, 0_usize, "blocks8ov0"),
            (64_usize, 0_usize, "blocks64ov0"),
            (8_usize, 2_usize, "blocks8ov2"),
        ] {
            for &(kind, step) in &[("dense", 1_u128), ("sparse", 10_u128)] {
                let ds: &[usize] = if ov == 0 {
                    &[2_730, 5_120, 8_192, 10_000, 32_768, 32_769, 100_000]
                } else {
                    &[8_192, 10_000, 32_768, 32_769, 100_000]
                };
                for &d_disj in ds {
                    let pairs = gen_blocks_ov(k_blk, ov, d_disj, step);
                    pin_disjoint_dispatch_vs_kway(
                        &format!("{shape_name}_{kind}_d{d_disj}"),
                        &pairs,
                        1_100,
                    );
                }
            }
        }
        for &(ov, label) in &[(0_usize, "blocks8ov0"), (2_usize, "blocks8ov2")] {
            let pairs_lo = gen_blocks_ov(8, ov, 32_768, 10);
            let pairs_hi = gen_blocks_ov(8, ov, 32_769, 10);
            let (mut a_lo, b_lo_init, sp_lo, mm_lo, xm_lo, mi_lo, xi_lo, eq_lo) =
                prep_kway(&pairs_lo);
            let (mut a_hi, b_hi_init, sp_hi, mm_hi, xm_hi, mi_hi, xi_hi, eq_hi) =
                prep_kway(&pairs_hi);
            let mut b_lo = b_lo_init.clone();
            let mut b_hi = b_hi_init.clone();
            let _ = IncrementalAccountCache::link_multi_runs_into_avl(
                &mut a_lo,
                &mut b_lo,
                &sp_lo,
                &mut scratch,
                mm_lo,
                xm_lo,
                mi_lo,
                xi_lo,
                eq_lo,
            );
            let _ = IncrementalAccountCache::link_multi_runs_into_avl(
                &mut a_hi,
                &mut b_hi,
                &sp_hi,
                &mut scratch,
                mm_hi,
                xm_hi,
                mi_hi,
                xi_hi,
                eq_hi,
            );
            let mut ratios = Vec::with_capacity(11);
            for iter in 0..11_usize {
                let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                    b_lo.copy_from_slice(&b_lo_init);
                    let t0 = std::time::Instant::now();
                    let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut a_lo,
                        &mut b_lo,
                        &sp_lo,
                        &mut scratch,
                        mm_lo,
                        xm_lo,
                        mi_lo,
                        xi_lo,
                        eq_lo,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    std::hint::black_box(r0);

                    b_hi.copy_from_slice(&b_hi_init);
                    let t1 = std::time::Instant::now();
                    let r1 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut a_hi,
                        &mut b_hi,
                        &sp_hi,
                        &mut scratch,
                        mm_hi,
                        xm_hi,
                        mi_hi,
                        xi_hi,
                        eq_hi,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    std::hint::black_box(r1);
                    (d0, d1)
                } else {
                    b_hi.copy_from_slice(&b_hi_init);
                    let t1 = std::time::Instant::now();
                    let r1 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut a_hi,
                        &mut b_hi,
                        &sp_hi,
                        &mut scratch,
                        mm_hi,
                        xm_hi,
                        mi_hi,
                        xi_hi,
                        eq_hi,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    std::hint::black_box(r1);

                    b_lo.copy_from_slice(&b_lo_init);
                    let t0 = std::time::Instant::now();
                    let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut a_lo,
                        &mut b_lo,
                        &sp_lo,
                        &mut scratch,
                        mm_lo,
                        xm_lo,
                        mi_lo,
                        xi_lo,
                        eq_lo,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    std::hint::black_box(r0);
                    (d0, d1)
                };
                ratios.push((dt_hi * 32_768 * 1_000) / (dt_lo * 32_769));
            }
            ratios.sort_unstable();
            let med = ratios[5];
            eprintln!(
                "R25-13 (#233) {label} 32768->32769 per_key={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_150,
                "R25-13 (#233) {label} 32768->32769 per_key={:.3}x > 1.150x",
                med as f64 / 1_000.0
            );
        }

        // #202 (R26-04): release paired-median pins vs forced k-way (<= 1.150x) for:
        // - sparse teeth_5_1 & teeth_9_1 at d = 131_073 & 200_000,
        // - burst_16_400 (sparse & dense, fixed 400 & proportional 6.4%) at d = 262_144 & 500_000.
        let mut pin_vs_forced_kway = |label: &str, pairs: &[(u128, u128)]| {
            let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(pairs);
            let mut buf = init_buf.clone();
            buf.copy_from_slice(&init_buf);
            run_budgeted(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            buf.copy_from_slice(&init_buf);
            let warm_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                false,
                false,
            );
            assert!(matches!(warm_off, KWayMergeOutcome::Completed { .. }));

            let mut ratios = Vec::with_capacity(11);
            for iter in 0..11_usize {
                let (dt_on, dt_off) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    if let KWayMergeOutcome::Completed { root, top } = res {
                        std::hint::black_box((root, top));
                    }
                    (d0, d1)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    if let KWayMergeOutcome::Completed { root, top } = res {
                        std::hint::black_box((root, top));
                    }

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos();
                    (d0, d1)
                };
                ratios.push((dt_on * 1_000) / dt_off);
            }
            ratios.sort_unstable();
            let med = ratios[5];
            eprintln!(
                "#202 (R26-04) {label}: budgeted/kway paired_med={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_150,
                "#202 (R26-04) {label}: budgeted/kway paired_med={:.3}x > 1.150x",
                med as f64 / 1_000.0
            );
        };

        for &d_mid in &[131_073_usize, 200_000] {
            for &t in &[5_usize, 9] {
                let sparse = gen_teeth_exact(t, d_mid, 10);
                pin_vs_forced_kway(&format!("teeth_{t}_1_sparse_d{d_mid}"), &sparse);
            }
        }
        for &d_burst in &[262_144_usize, 500_000] {
            let burst_fix_sparse = gen_burst_sparse(16, 400, d_burst);
            let burst_fix_dense: Vec<(u128, u128)> = burst_fix_sparse
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) / 10;
                    (v, v)
                })
                .collect();
            pin_vs_forced_kway(
                &format!("burst_16_400_fix_dense_d{d_burst}"),
                &burst_fix_dense,
            );
            pin_vs_forced_kway(
                &format!("burst_16_400_fix_sparse_d{d_burst}"),
                &burst_fix_sparse,
            );

            let prop_len = (d_burst * 400) / 100_000;
            let burst_prop_sparse = gen_burst_sparse(16, prop_len, d_burst);
            let burst_prop_dense: Vec<(u128, u128)> = burst_prop_sparse
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) / 10;
                    (v, v)
                })
                .collect();
            pin_vs_forced_kway(
                &format!("burst_16_400_prop_dense_d{d_burst}"),
                &burst_prop_dense,
            );
            pin_vs_forced_kway(
                &format!("burst_16_400_prop_sparse_d{d_burst}"),
                &burst_prop_sparse,
            );
        }
    }

    fn sort_test_make_arena_and_buf(pairs: &[(u128, u128)]) -> (Vec<MarkPairNode>, Vec<u32>) {
        let arena = pairs
            .iter()
            .map(|&(mark, index)| MarkPairNode {
                mark,
                index,
                count: 1,
                line_idx_and_bf: 0,
                avl_left: EMPTY_NODE,
                avl_right: EMPTY_NODE,
                avl_parent: EMPTY_NODE,
                bucket_prev: EMPTY_NODE,
                bucket_next: EMPTY_NODE,
            })
            .collect();
        let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
        (arena, buf)
    }

    fn sort_test_gen_shape(shape: &str, n: usize) -> Vec<(u128, u128)> {
        (0..n)
            .map(|i| match shape {
                "u40" => {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64(i as u64)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, m)
                }
                "u44" => {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64(i as u64)
                                & ((1_u64 << 44) - 1),
                        );
                    (m, m)
                }
                "u46" => {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64(i as u64)
                                & ((1_u64 << 46) - 1),
                        );
                    (m, m)
                }
                "u48" => {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64(i as u64)
                                & ((1_u64 << 48) - 1),
                        );
                    (m, m)
                }
                "u128wide" => {
                    let hi = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                            & ((1_u64 << 36) - 1),
                    );
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x3333_4444,
                    ));
                    let m = 1_000 + ((hi << 64) | lo);
                    (m, m)
                }
                "clustered_top40" => {
                    let cluster = u128::from((i as u64) & 3);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x7777_8888)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 80) + lo;
                    (m, m)
                }
                "clustered_idx64" => {
                    let m = 100 + u128::from((i as u64) & 3);
                    let x = 1_000
                        + u128::from(IncrementalAccountCache::sample_sort_mix64(
                            (i as u64) ^ 0x9999_AAAA,
                        ));
                    (m, x)
                }
                "clustered_idx40" => {
                    let m = 100 + u128::from((i as u64) & 3);
                    let x = 1_000
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x9999_AAAA)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
                "clu48" => {
                    let cluster = u128::from((i as u64) & 3);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 44) + lo;
                    (m, m)
                }
                "clu48_shl8" => {
                    let cluster = u128::from((i as u64) & 3);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                            & ((1_u64 << 32) - 1),
                    );
                    let m = 1_000 + (cluster << 44) + (lo << 8);
                    (m, m)
                }
                "clu65" => {
                    let cluster = u128::from((i as u64) & 3);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_2222)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 63) + lo;
                    (m, m)
                }
                "pairg65" => {
                    let cluster = u128::from((i as u64) & 3);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_3333)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 63) + lo;
                    let x = 1_000
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_4444)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
                "clu48p" => {
                    let cluster = u128::from((i as u64) / 65);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 44) + lo;
                    (m, m)
                }
                "clu65p" => {
                    let cluster = u128::from((i as u64) / 65);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_2222)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 90) + lo;
                    (m, m)
                }
                "pairg65p" => {
                    let cluster = u128::from((i as u64) / 65);
                    let lo = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_3333)
                            & ((1_u64 << 40) - 1),
                    );
                    let m = 1_000 + (cluster << 90) + lo;
                    let x = 1_000
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_4444)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
                "pair64w" => {
                    let c = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xABCD_1234) & 63,
                    );
                    let m = 100 + (c << 94) + 7 * c;
                    let x = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
                "outl20" => {
                    if i + 1 == n {
                        let m = 100 + (1_u128 << 100);
                        (m, m)
                    } else {
                        let m = 100
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0xCAFE_2020,
                                ) & ((1_u64 << 20) - 1),
                            );
                        (m, m)
                    }
                }
                "outl30" => {
                    if i + 1 == n {
                        let m = 100 + (1_u128 << 100);
                        (m, m)
                    } else {
                        let m = 100
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0xCAFE_3030,
                                ) & ((1_u64 << 30) - 1),
                            );
                        (m, m)
                    }
                }
                "outlier" => {
                    if i + 1 == n {
                        let m = 100 + (1_u128 << 100);
                        (m, m)
                    } else {
                        let m = 100
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0xCAFE_5555,
                                ) & ((1_u64 << 40) - 1),
                            );
                        (m, m)
                    }
                }
                "outlier60" => {
                    if i + 1 == n {
                        let m = 100 + (1_u128 << 60);
                        (m, m)
                    } else {
                        let m = 100
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0xCAFE_6666,
                                ) & ((1_u64 << 40) - 1),
                            );
                        (m, m)
                    }
                }
                "pair65" => {
                    let m = 100 + u128::from((i as u64) & 63);
                    let x = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_BBBB)
                                & ((1_u64 << 59) - 1),
                        );
                    (m, x)
                }
                "m1e6_u24" => {
                    let q = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0024)
                            & ((1_u64 << 24) - 1),
                    );
                    let m = 100 + q * 1_000_000;
                    (m, m)
                }
                "m1e6_u22" => {
                    let q = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0022)
                            & ((1_u64 << 22) - 1),
                    );
                    let m = 100 + q * 1_000_000;
                    (m, m)
                }
                "rf_5pass" => {
                    let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xAF00_0005);
                    let m = 100 + u128::from((h & 31).wrapping_mul(0x0001_0101_0101_u64));
                    (m, m)
                }
                "rf_hit" => {
                    let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xAF00_0001);
                    let lo = u128::from(h & 31);
                    let hi = u128::from((h >> 8) & ((1_u64 << 24) - 1));
                    let m = 1_000 + (hi << 8) + lo;
                    (m, m)
                }
                "scl_hit" => {
                    let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5C10_0001);
                    let lo = u128::from(h % 80);
                    let clu = u128::from((h >> 8) & 3);
                    let m = 1_000 + (clu << 16) + lo;
                    (m, m)
                }
                "cc_reject" => {
                    let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCC00_0001);
                    let lo = u128::from(h % 160);
                    let clu = u128::from((h >> 8) & 3);
                    let m = 1_000 + (clu << 16) + lo;
                    (m, m)
                }
                "pair_skew30" => {
                    let m = if (i & 1) == 0 {
                        100_u128
                    } else {
                        100 + u128::from(
                            1 + (IncrementalAccountCache::sample_sort_mix64(
                                (i as u64) ^ 0x5555_1111,
                            ) % 29),
                        ) * 1_000_000
                    };
                    let x = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
                _ => {
                    // pair64: 64 distinct marks x 40-bit index
                    let m = 100 + u128::from((i as u64) & 63);
                    let x = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                }
            })
            .collect()
    }

    fn sort_test_run_sample_sort(pairs: &[(u128, u128)]) -> SampleSortTestStats {
        let (mut arena, mut buf) = sort_test_make_arena_and_buf(pairs);
        let init_buf = buf.clone();
        let mm = pairs.iter().map(|p| p.0).min().unwrap();
        let xm = pairs.iter().map(|p| p.0).max().unwrap();
        let mi = pairs.iter().map(|p| p.1).min().unwrap();
        let xi = pairs.iter().map(|p| p.1).max().unwrap();
        let all_eq = pairs.iter().all(|&(m, i)| m == i);
        let mut scratch = MaterializeSortScratch::default();
        scratch.ensure_full_reserved();
        let stats = IncrementalAccountCache::sample_sort_mark_pairs_with_stats(
            &mut arena,
            &mut buf,
            &mut scratch,
            mm,
            xm,
            mi,
            xi,
            all_eq,
        );
        let mut expected = init_buf;
        IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut expected);
        let actual_keys: Vec<(u128, u128)> = buf
            .iter()
            .map(|&idx| {
                let node = &arena[idx as usize];
                (node.mark, node.index)
            })
            .collect();
        let expected_keys: Vec<(u128, u128)> = expected
            .iter()
            .map(|&idx| {
                let node = &arena[idx as usize];
                (node.mark, node.index)
            })
            .collect();
        assert_eq!(actual_keys, expected_keys, "sample_sort parity mismatch");
        buf.sort_unstable();
        expected.sort_unstable();
        assert_eq!(buf, expected, "sample_sort permutation mismatch");
        stats
    }

    #[test]
    fn issue181_r21_structural_pins_and_feature_counters() {
        let _read_guard = unit_perf_read_guard();
        let gen_shape = sort_test_gen_shape;
        let run_sample_sort = sort_test_run_sample_sort;

        // 1. Pin medium 3-way leaf on 8,193..=12,288 and first_pass_buckets at n = 8,193 / 12,289 / 100,000.
        for &(shape, n) in &[
            ("u40", 8_193_usize),
            ("u48", 8_193),
            ("u128wide", 8_193),
            ("pair64w", 8_193),
            ("clu48", 8_193),
            ("u40", 12_288),
            ("clu48", 12_288),
        ] {
            let pairs = gen_shape(shape, n);
            let stats = run_sample_sort(&pairs);
            assert!(
                stats.medium_3way_leaf_hits > 0,
                "R24-04 (#210) {shape} n={n} must hit medium_3way_leaf"
            );
            assert_eq!(
                stats.guard_triggers, 0,
                "R24-04 (#210) {shape} n={n} triggered guard path"
            );
        }
        for &(shape, n, expected_buckets) in &[
            ("u40", 12_289_usize, 4_usize),
            ("u48", 12_289, 4),
            ("u128wide", 12_289, 4),
            ("pair64w", 100_000, 56),
            ("pair64", 8_193, 64),
            ("pair64", 12_289, 64),
            ("pair64", 100_000, 64),
            ("pair65", 8_193, 64),
            ("pair65", 12_289, 64),
            ("pair65", 100_000, 64),
        ] {
            let pairs = gen_shape(shape, n);
            let stats = run_sample_sort(&pairs);
            assert_eq!(
                stats.first_pass_buckets, expected_buckets,
                "first_pass_buckets mismatch for {shape} n={n}"
            );
            assert_eq!(
                stats.guard_triggers, 0,
                "guard_triggers mismatch for {shape} n={n}"
            );
            if shape == "pair64w" {
                assert!(
                    stats.eytzinger_u128_pair_hits > 0,
                    "R23-07 pair64w n={n} must hit eytzinger_u128_pair"
                );
            }
        }
        for shape in ["clustered_top40", "clustered_idx64", "clustered_idx40"] {
            for &n in &[8_192_usize, 40_000] {
                let pairs = gen_shape(shape, n);
                let stats = run_sample_sort(&pairs);
                if shape == "clustered_idx64" && n == 8_192 {
                    assert!(
                        stats.tie_break_index_u64_hits > 0,
                        "R23-07 clustered_idx64 n=8192 must hit tie_break_index_u64"
                    );
                }
                if n == 40_000 {
                    match shape {
                        "clustered_top40" => assert!(
                            stats.tie_break_full_u64_hits > 0,
                            "R23-07 clustered_top40 n=40000 must hit tie_break_full_u64"
                        ),
                        "clustered_idx64" => {
                            assert_eq!(
                                stats.first_pass_buckets, 4,
                                "R24-04 clustered_idx64 n=40000 must hit 4-bucket dense_shift_pass"
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        {
            let wide_mark_idx64: Vec<(u128, u128)> = (0..40_000_usize)
                .map(|i| {
                    let m = 100 + u128::from((i as u64) & 3) * 100;
                    let x = 1_000
                        + u128::from(IncrementalAccountCache::sample_sort_mix64(
                            (i as u64) ^ 0x9999_AAAA,
                        ));
                    (m, x)
                })
                .collect();
            let stats = run_sample_sort(&wide_mark_idx64);
            assert!(
                stats.tie_break_index_u64_hits > 0,
                "R23-07 wide_mark_idx64 n=40000 must hit tie_break_index_u64"
            );
        }
        // #226: outlier key sets (outl20, outl30, outlier) at 8,193..=12,288 exact sortedness,
        // and dense teeth16/32/64 at d = 10,000 route via sample_sort_dense_shift_pass.
        for shape in ["outl20", "outl30", "outlier"] {
            for &n in &[8_193_usize, 10_000, 12_288] {
                let pairs = gen_shape(shape, n);
                let stats = run_sample_sort(&pairs);
                assert_eq!(
                    stats.guard_triggers, 0,
                    "#226 {shape} n={n} triggered guard path"
                );
            }
        }
        // #226 edge parity: bottom outlier, two-sided outliers, and varying index with outlier.
        for &n in &[8_193_usize, 10_000, 12_288] {
            let bottom_outl: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let m = if i == 0 {
                        1_u128
                    } else {
                        (1_u128 << 100)
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xB077)
                                    & ((1_u64 << 30) - 1),
                            )
                    };
                    (m, m)
                })
                .collect();
            let st_bot = run_sample_sort(&bottom_outl);
            assert_eq!(st_bot.guard_triggers, 0);

            let two_sided: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let m = if i == 0 {
                        1_u128
                    } else if i + 1 == n {
                        1_u128 << 101
                    } else {
                        (1_u128 << 60)
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x7705)
                                    & ((1_u64 << 30) - 1),
                            )
                    };
                    (m, m)
                })
                .collect();
            let st_two = run_sample_sort(&two_sided);
            assert_eq!(st_two.guard_triggers, 0);

            let var_idx_outl: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let m = if i + 1 == n {
                        100 + (1_u128 << 100)
                    } else {
                        100 + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x41D7)
                                & ((1_u64 << 20) - 1),
                        )
                    };
                    let x = 1_000
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x9999)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, x)
                })
                .collect();
            let st_var = run_sample_sort(&var_idx_outl);
            assert_eq!(st_var.guard_triggers, 0);
        }
        for t in [16_usize, 32, 64] {
            let n = 10_000_usize;
            let per = n / t;
            let mut teeth = Vec::with_capacity(n);
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + (lvl * t + r) as u128;
                    teeth.push((m, m));
                }
            }
            for i in (per * t)..n {
                let m = 100 + (i as u128);
                teeth.push((m, m));
            }
            let stats = run_sample_sort(&teeth);
            assert!(
                stats.first_pass_buckets > 0,
                "#226 dense teeth{t} d={n} must hit sample_sort_dense_shift_pass"
            );
            assert_eq!(
                stats.medium_3way_leaf_hits, 0,
                "#226 dense teeth{t} d={n} must skip sort_medium_3way_leaf"
            );
            assert_eq!(
                stats.guard_triggers, 0,
                "#226 dense teeth{t} d={n} triggered guard path"
            );
        }
        // #231 (R25-10): dense teethc64c2 (clustered 64 runs x 2 cycles, both eq-index and varying
        // index) at 9,000..=12,288 must also bypass sort_medium_3way_leaf cleanly.
        for index_varies in [false, true] {
            for &n in &[9_000_usize, 10_000, 12_288] {
                let t = 64_usize;
                let per = n / t;
                let mut teeth_c2 = Vec::with_capacity(n);
                for r in 0..t {
                    for lvl in 0..per {
                        let m = 100 + ((lvl * t + r) / 2) as u128;
                        let x = if index_varies {
                            1_000 + u128::from((r * per + lvl) as u64)
                        } else {
                            m
                        };
                        teeth_c2.push((m, x));
                    }
                }
                for i in (per * t)..n {
                    let m = 100 + (i as u128);
                    let x = if index_varies { 1_000 + (i as u128) } else { m };
                    teeth_c2.push((m, x));
                }
                let stats = run_sample_sort(&teeth_c2);
                assert!(
                    stats.first_pass_buckets > 0,
                    "#231 dense teethc64c2 index_varies={index_varies} d={n} must hit dense_shift_pass"
                );
                assert_eq!(
                    stats.medium_3way_leaf_hits, 0,
                    "#231 dense teethc64c2 index_varies={index_varies} d={n} must skip medium_3way_leaf"
                );
                assert_eq!(
                    stats.guard_triggers, 0,
                    "#231 dense teethc64c2 index_varies={index_varies} d={n} triggered guard path"
                );
            }
        }
        // R24-09: k == 1 (two target buckets, n <= 12,288) must not classify by mark only
        // when index varies; dominant-mark shapes must complete without guard triggers.
        {
            for &dom_n in &[10_000_usize, 14_000] {
                let dom90: Vec<(u128, u128)> = (0..dom_n)
                    .map(|i| {
                        let m = if i % 10 == 0 { 200_u128 } else { 100_u128 };
                        let x = 1_000
                            + u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0xA1B2_C3D4,
                                ) & ((1_u64 << 60) - 1),
                            );
                        (m, x)
                    })
                    .collect();
                let st_dom = run_sample_sort(&dom90);
                assert_eq!(
                    st_dom.guard_triggers, 0,
                    "R24-09 twomark_dom90_idx60 n={dom_n} triggered guard path"
                );
            }

            let onemark: Vec<(u128, u128)> = (0..8_193_usize)
                .map(|i| {
                    let hi = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xDEAD_1001)
                            & ((1_u64 << 36) - 1),
                    );
                    let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0xDEAD_1002,
                    ));
                    (100_u128, 1_000 + ((hi << 64) | lo))
                })
                .collect();
            let st_one = run_sample_sort(&onemark);
            assert_eq!(
                st_one.guard_triggers, 0,
                "R24-09 onemark_idx100 triggered guard path"
            );
        }
        // R22-P03/R23-03 parity for clu48, clu65, pairg65, clu48p, clu65p, pairg65p, outlier, outlier60.
        for shape in [
            "clu48",
            "clu65",
            "pairg65",
            "clu48p",
            "clu65p",
            "pairg65p",
            "outlier",
            "outlier60",
        ] {
            for &n in &[4_097_usize, 8_192, 100_000] {
                let pairs = gen_shape(shape, n);
                let _ = run_sample_sort(&pairs);
            }
        }

        // #232: Structural feature-counter pins (strictly isolated from timing assertions so
        // timing flakes can never mask mutant detection).
        // 1) mutLB (low_bits_zero fast return)
        for &(shape, n) in &[
            ("m1e6_u24", 8_000_usize),
            ("m1e6_u22", 24_000),
            ("clu48_shl8", 40_804),
        ] {
            let stats = run_sample_sort(&gen_shape(shape, n));
            assert!(
                stats.low_bits_zero_hits > 0,
                "#232 mutLB: {shape} n={n} must hit low_bits_zero"
            );
        }
        // 2) mutRF (sparse_first fallback)
        for &(shape, n) in &[("rf_5pass", 5_202_usize), ("rf_hit", 5_000)] {
            let stats = run_sample_sort(&gen_shape(shape, n));
            assert!(
                stats.sparse_first_hits > 0,
                "#232 mutRF: {shape} n={n} must hit sparse_first"
            );
        }
        // 3) mutSCL / mutCC removal verification: clustered shapes must stay on radix (no fallback)
        for &(shape, n) in &[("scl_hit", 2_000_usize), ("cc_reject", 4_000)] {
            let stats = run_sample_sort(&gen_shape(shape, n));
            assert_eq!(
                stats.sparse_first_hits, 0,
                "#232 mutSCL/CC: {shape} n={n} must stay on radix sort"
            );
        }
        // 4) mutEY (eytzinger_u64, eytzinger_u128, eytzinger_u128_pair)
        for &(shape, n) in &[("u40", 100_000_usize), ("m1e6_u24", 50_000)] {
            let stats = run_sample_sort(&gen_shape(shape, n));
            assert!(
                stats.eytzinger_u64_hits > 0,
                "#232 mutEY: {shape} n={n} must hit eytzinger_u64"
            );
        }
        for &(shape, n) in &[
            ("clu65", 41_212_usize),
            ("clu65", 100_000),
            ("outlier", 41_212),
            ("pairg65", 41_212),
        ] {
            let stats = run_sample_sort(&gen_shape(shape, n));
            assert!(
                stats.eytzinger_u128_hits > 0,
                "#232 mutEY: {shape} n={n} must hit eytzinger_u128"
            );
        }
        {
            let stats = run_sample_sort(&gen_shape("pair64w", 100_000));
            assert!(
                stats.eytzinger_u128_pair_hits > 0,
                "#232 mutEY: pair64w n=100000 must hit eytzinger_u128_pair"
            );
        }
        // 5) mutNG (splitter mark-tie nudge)
        {
            let stats = run_sample_sort(&gen_shape("pair_skew30", 24_000));
            assert!(
                stats.mark_tie_nudge_hits > 0,
                "#232 mutNG: pair_skew30 n=24000 must hit mark_tie_nudge"
            );
        }
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn issue181_r21_bucket_pins_and_sort_guards() {
        let make_arena_and_buf = sort_test_make_arena_and_buf;
        let gen_shape = sort_test_gen_shape;
        let run_sample_sort = sort_test_run_sample_sort;

        // Release-mode sort-level guards using paired alternating medians (R22-T01, R22-P03, R23-01, #232).
        {
            const ITERS: usize = 15;
            const MED: usize = ITERS / 2;
            let _unit_perf_guard = unit_perf_write_guard();
            let prep_shape = |shape: &str, n: usize| {
                let pairs = gen_shape(shape, n);
                let (arena, buf) = make_arena_and_buf(&pairs);
                let mm = pairs.iter().map(|p| p.0).min().unwrap();
                let xm = pairs.iter().map(|p| p.0).max().unwrap();
                let mi = pairs.iter().map(|p| p.1).min().unwrap();
                let xi = pairs.iter().map(|p| p.1).max().unwrap();
                let all_eq = pairs.iter().all(|&(m, i)| m == i);
                (arena, buf, mm, xm, mi, xi, all_eq)
            };

            let mut scratch = MaterializeSortScratch::default();
            scratch.ensure_full_reserved();

            for &n in &[12_000_usize, 40_000] {
                let mut entries = [
                    prep_shape("u40", n),
                    prep_shape("u44", n),
                    prep_shape("u46", n),
                    prep_shape("u48", n),
                ];
                let mut bufs: [Vec<u32>; 4] = [
                    entries[0].1.clone(),
                    entries[1].1.clone(),
                    entries[2].1.clone(),
                    entries[3].1.clone(),
                ];
                let mut ratios = [
                    Vec::with_capacity(ITERS),
                    Vec::with_capacity(ITERS),
                    Vec::with_capacity(ITERS),
                ];
                for _ in 0..ITERS {
                    let mut times = [0_u128; 4];
                    for (idx, (arena, init_buf, mm, xm, mi, xi, all_eq)) in
                        entries.iter_mut().enumerate()
                    {
                        bufs[idx].copy_from_slice(init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            arena,
                            &mut bufs[idx],
                            &mut scratch,
                            *mm,
                            *xm,
                            *mi,
                            *xi,
                            *all_eq,
                        );
                        times[idx] = t0.elapsed().as_nanos();
                    }
                    let t_base = times[0].max(1);
                    ratios[0].push((times[1] * 1_000) / t_base);
                    ratios[1].push((times[2] * 1_000) / t_base);
                    ratios[2].push((times[3] * 1_000) / t_base);
                }
                for (r_idx, label) in [(0_usize, "u44"), (1, "u46"), (2, "u48")] {
                    ratios[r_idx].sort_unstable();
                    let med = ratios[r_idx][MED];
                    assert!(
                        med < 1_350,
                        "R21-01/R22-T01 sort guard: {label} n={n} paired_med={:.3}x >= 1.350x u40",
                        med as f64 / 1_000.0
                    );
                }
            }

            {
                let mut b_entries = [
                    prep_shape("u40", 8_193),
                    prep_shape("u48", 8_192),
                    prep_shape("u48", 8_193),
                    prep_shape("u128wide", 8_192),
                    prep_shape("u128wide", 8_193),
                ];
                let mut b_bufs: [Vec<u32>; 5] = [
                    b_entries[0].1.clone(),
                    b_entries[1].1.clone(),
                    b_entries[2].1.clone(),
                    b_entries[3].1.clone(),
                    b_entries[4].1.clone(),
                ];
                let mut r_u48_u40 = Vec::with_capacity(ITERS);
                let mut r_u48_iso = Vec::with_capacity(ITERS);
                let mut r_128_u40 = Vec::with_capacity(ITERS);
                let mut r_128_iso = Vec::with_capacity(ITERS);
                for _ in 0..ITERS {
                    let mut times = [0_u128; 5];
                    for (idx, (arena, init_buf, mm, xm, mi, xi, all_eq)) in
                        b_entries.iter_mut().enumerate()
                    {
                        b_bufs[idx].copy_from_slice(init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            arena,
                            &mut b_bufs[idx],
                            &mut scratch,
                            *mm,
                            *xm,
                            *mi,
                            *xi,
                            *all_eq,
                        );
                        times[idx] = t0.elapsed().as_nanos();
                    }
                    r_u48_u40.push((times[2] * 1_000) / times[0].max(1));
                    r_u48_iso.push((times[2] * 1_000) / times[1].max(1));
                    r_128_u40.push((times[4] * 1_000) / times[0].max(1));
                    r_128_iso.push((times[4] * 1_000) / times[3].max(1));
                }
                for (shape, max_u40, mut r_u40, mut r_iso) in [
                    ("u48", 1_350_u128, r_u48_u40, r_u48_iso),
                    ("u128wide", 1_500_u128, r_128_u40, r_128_iso),
                ] {
                    r_u40.sort_unstable();
                    r_iso.sort_unstable();
                    let med_u40 = r_u40[MED];
                    let med_iso = r_iso[MED];
                    eprintln!(
                        "R24-04 (#210) {shape} 8192->8193 iso={:.3}x, u40_rel={:.3}x",
                        med_iso as f64 / 1_000.0,
                        med_u40 as f64 / 1_000.0
                    );
                    assert!(
                        med_u40 < max_u40,
                        "R21-P02/R22-T01/R23-01 sort parity {shape} n=8193 paired_med={:.3}x >= {:.3}x u40",
                        med_u40 as f64 / 1_000.0,
                        max_u40 as f64 / 1_000.0
                    );
                    assert!(
                        med_iso < 1_350,
                        "R21-P02/R22-T01/R24-04 isolated sort boundary {shape} 8192->8193 paired_med={:.3}x >= 1.350x",
                        med_iso as f64 / 1_000.0
                    );
                }

                // R24-04 (#210): 8,192 -> 8,193 per-key step must stay <= 1.200x for pair64/pair65
                // and <= 1.350x for pair64w/clu48; also log 12,288 -> 12,289 for pair64/pair65.
                let mut r24_04_results: Vec<(&'static str, u128, u128)> = Vec::new();
                for &(shape, max_iso) in &[
                    ("pair64", 1_200_u128),
                    ("pair65", 1_200_u128),
                    ("pair64w", 1_350_u128),
                    ("clu48", 1_350_u128),
                ] {
                    let mut lo_ent = prep_shape(shape, 8_192);
                    let mut hi_ent = prep_shape(shape, 8_193);
                    let mut b_lo = lo_ent.1.clone();
                    let mut b_hi = hi_ent.1.clone();
                    b_lo.copy_from_slice(&lo_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut lo_ent.0,
                        &mut b_lo,
                        &mut scratch,
                        lo_ent.2,
                        lo_ent.3,
                        lo_ent.4,
                        lo_ent.5,
                        lo_ent.6,
                    );
                    b_hi.copy_from_slice(&hi_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut hi_ent.0,
                        &mut b_hi,
                        &mut scratch,
                        hi_ent.2,
                        hi_ent.3,
                        hi_ent.4,
                        hi_ent.5,
                        hi_ent.6,
                    );
                    let mut ratios = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);

                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();
                            (d0, d1)
                        } else {
                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();

                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            (d0, d1)
                        };
                        let per_key_ratio = (dt_hi * 8_192 * 1_000) / (dt_lo * 8_193);
                        ratios.push(per_key_ratio);
                    }
                    ratios.sort_unstable();
                    let med = ratios[MED];
                    eprintln!(
                        "R24-04 (#210) {shape} 8192->8193 per_key={:.3}x",
                        med as f64 / 1_000.0
                    );
                    r24_04_results.push((shape, med, max_iso));
                }

                // R24-04 (#210, #236): 12,288 -> 12,289 per-key step must stay <= 1.200x for every
                // shape. Measured release distribution (paired alternating 15x):
                // pair64 0.985x, pair65 0.979x, pair64w 0.864x, u40 0.962x, u48 0.959x,
                // u128wide 1.109x, clu48 0.945x.
                let mut step_12288_results = Vec::new();
                for shape in [
                    "pair64", "pair65", "pair64w", "u40", "u48", "u128wide", "clu48",
                ] {
                    let mut lo_ent = prep_shape(shape, 12_288);
                    let mut hi_ent = prep_shape(shape, 12_289);
                    let mut b_lo = lo_ent.1.clone();
                    let mut b_hi = hi_ent.1.clone();
                    b_lo.copy_from_slice(&lo_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut lo_ent.0,
                        &mut b_lo,
                        &mut scratch,
                        lo_ent.2,
                        lo_ent.3,
                        lo_ent.4,
                        lo_ent.5,
                        lo_ent.6,
                    );
                    b_hi.copy_from_slice(&hi_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut hi_ent.0,
                        &mut b_hi,
                        &mut scratch,
                        hi_ent.2,
                        hi_ent.3,
                        hi_ent.4,
                        hi_ent.5,
                        hi_ent.6,
                    );
                    let mut ratios = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();
                            (d0, d1)
                        } else {
                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();
                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            (d0, d1)
                        };
                        ratios.push((dt_hi * 12_288 * 1_000) / (dt_lo * 12_289));
                    }
                    ratios.sort_unstable();
                    let med = ratios[MED];
                    eprintln!(
                        "R24-04 (#210) {shape} 12288->12289 per_key={:.3}x",
                        med as f64 / 1_000.0
                    );
                    step_12288_results.push((shape, med));
                }
                for (shape, med) in step_12288_results {
                    assert!(
                        med <= 1_200,
                        "R24-04 (#210) {shape} 12288->12289 per_key={:.3}x > 1.200x",
                        med as f64 / 1_000.0
                    );
                }

                // #210 / #236 / #250: pair64w 12,289 vs 8,192 per-key ratio must stay <= 1.350x
                // (matching `pair64w 8,192 -> 8,193`, because `8,192` uses `sort_leaf_radix_wide_mark`
                // while `12,289` enters multibucket Eytzinger `u128_u64` + 64 leaf passes).
                // Measured release medians: arm64 ~0.806x..0.810x; x86_64 (swarmer03, R27-02) 1.214x..1.259x.
                {
                    let mut lo_ent = prep_shape("pair64w", 8_192);
                    let mut hi_ent = prep_shape("pair64w", 12_289);
                    let mut b_lo = lo_ent.1.clone();
                    let mut b_hi = hi_ent.1.clone();
                    b_lo.copy_from_slice(&lo_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut lo_ent.0,
                        &mut b_lo,
                        &mut scratch,
                        lo_ent.2,
                        lo_ent.3,
                        lo_ent.4,
                        lo_ent.5,
                        lo_ent.6,
                    );
                    b_hi.copy_from_slice(&hi_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut hi_ent.0,
                        &mut b_hi,
                        &mut scratch,
                        hi_ent.2,
                        hi_ent.3,
                        hi_ent.4,
                        hi_ent.5,
                        hi_ent.6,
                    );
                    let mut ratios = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();
                            (d0, d1)
                        } else {
                            b_hi.copy_from_slice(&hi_ent.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut hi_ent.0,
                                &mut b_hi,
                                &mut scratch,
                                hi_ent.2,
                                hi_ent.3,
                                hi_ent.4,
                                hi_ent.5,
                                hi_ent.6,
                            );
                            let d1 = t1.elapsed().as_nanos();
                            b_lo.copy_from_slice(&lo_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut lo_ent.0,
                                &mut b_lo,
                                &mut scratch,
                                lo_ent.2,
                                lo_ent.3,
                                lo_ent.4,
                                lo_ent.5,
                                lo_ent.6,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            (d0, d1)
                        };
                        ratios.push((dt_hi * 8_192 * 1_000) / (dt_lo * 12_289));
                    }
                    ratios.sort_unstable();
                    let med = ratios[MED];
                    eprintln!(
                        "R24-04 (#210) pair64w 8192->12289 per_key={:.3}x",
                        med as f64 / 1_000.0
                    );
                    assert!(
                        med <= 1_350,
                        "R24-04 (#210) pair64w 8192->12289 per_key={:.3}x > 1.350x",
                        med as f64 / 1_000.0
                    );
                }

                // #226: outl20, outl30, outlier at n = 8,193, 10,000, 12,288 vs n = 8,192 and 12,289
                // (<= 1.350x per key; measured release distributions vs_8192 / vs_12289:
                // - arm64: outl20 0.982x..1.232x / 0.810x..1.047x, outl30 1.035x..1.245x / 0.842x..1.013x,
                //   outlier 0.751x..0.950x / 0.860x..1.136x;
                // - x86_64: PR #245 outlier split fixes old 1.62x..1.85x R26-01 regression).
                for shape in ["outl20", "outl30", "outlier"] {
                    let mut base_lo = prep_shape(shape, 8_192);
                    let mut base_hi = prep_shape(shape, 12_289);
                    let mut b_base_lo = base_lo.1.clone();
                    let mut b_base_hi = base_hi.1.clone();
                    b_base_lo.copy_from_slice(&base_lo.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut base_lo.0,
                        &mut b_base_lo,
                        &mut scratch,
                        base_lo.2,
                        base_lo.3,
                        base_lo.4,
                        base_lo.5,
                        base_lo.6,
                    );
                    b_base_hi.copy_from_slice(&base_hi.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut base_hi.0,
                        &mut b_base_hi,
                        &mut scratch,
                        base_hi.2,
                        base_hi.3,
                        base_hi.4,
                        base_hi.5,
                        base_hi.6,
                    );
                    for &n_mid in &[8_193_usize, 10_000, 12_288] {
                        let mut mid_ent = prep_shape(shape, n_mid);
                        let mut b_mid = mid_ent.1.clone();
                        b_mid.copy_from_slice(&mid_ent.1);
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut mid_ent.0,
                            &mut b_mid,
                            &mut scratch,
                            mid_ent.2,
                            mid_ent.3,
                            mid_ent.4,
                            mid_ent.5,
                            mid_ent.6,
                        );
                        let mut r_vs_lo = Vec::with_capacity(ITERS);
                        let mut r_vs_hi = Vec::with_capacity(ITERS);
                        for iter in 0..ITERS {
                            let (dt_mid, dt_lo, dt_hi) = if (iter & 1) == 0 {
                                b_mid.copy_from_slice(&mid_ent.1);
                                let t0 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut mid_ent.0,
                                    &mut b_mid,
                                    &mut scratch,
                                    mid_ent.2,
                                    mid_ent.3,
                                    mid_ent.4,
                                    mid_ent.5,
                                    mid_ent.6,
                                );
                                let d_m = t0.elapsed().as_nanos();

                                b_base_lo.copy_from_slice(&base_lo.1);
                                let t1 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut base_lo.0,
                                    &mut b_base_lo,
                                    &mut scratch,
                                    base_lo.2,
                                    base_lo.3,
                                    base_lo.4,
                                    base_lo.5,
                                    base_lo.6,
                                );
                                let d_l = t1.elapsed().as_nanos().max(1);

                                b_base_hi.copy_from_slice(&base_hi.1);
                                let t2 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut base_hi.0,
                                    &mut b_base_hi,
                                    &mut scratch,
                                    base_hi.2,
                                    base_hi.3,
                                    base_hi.4,
                                    base_hi.5,
                                    base_hi.6,
                                );
                                let d_h = t2.elapsed().as_nanos().max(1);
                                (d_m, d_l, d_h)
                            } else {
                                b_base_hi.copy_from_slice(&base_hi.1);
                                let t2 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut base_hi.0,
                                    &mut b_base_hi,
                                    &mut scratch,
                                    base_hi.2,
                                    base_hi.3,
                                    base_hi.4,
                                    base_hi.5,
                                    base_hi.6,
                                );
                                let d_h = t2.elapsed().as_nanos().max(1);

                                b_base_lo.copy_from_slice(&base_lo.1);
                                let t1 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut base_lo.0,
                                    &mut b_base_lo,
                                    &mut scratch,
                                    base_lo.2,
                                    base_lo.3,
                                    base_lo.4,
                                    base_lo.5,
                                    base_lo.6,
                                );
                                let d_l = t1.elapsed().as_nanos().max(1);

                                b_mid.copy_from_slice(&mid_ent.1);
                                let t0 = std::time::Instant::now();
                                IncrementalAccountCache::sample_sort_mark_pairs(
                                    &mut mid_ent.0,
                                    &mut b_mid,
                                    &mut scratch,
                                    mid_ent.2,
                                    mid_ent.3,
                                    mid_ent.4,
                                    mid_ent.5,
                                    mid_ent.6,
                                );
                                let d_m = t0.elapsed().as_nanos();
                                (d_m, d_l, d_h)
                            };
                            r_vs_lo.push((dt_mid * 8_192 * 1_000) / (dt_lo * n_mid as u128));
                            r_vs_hi.push((dt_mid * 12_289 * 1_000) / (dt_hi * n_mid as u128));
                        }
                        r_vs_lo.sort_unstable();
                        r_vs_hi.sort_unstable();
                        let med_lo = r_vs_lo[MED];
                        let med_hi = r_vs_hi[MED];
                        eprintln!(
                            "#226 {shape} n={n_mid}: vs_8192={:.3}x, vs_12289={:.3}x",
                            med_lo as f64 / 1_000.0,
                            med_hi as f64 / 1_000.0
                        );
                        assert!(
                            med_lo <= 1_350,
                            "#226 {shape} n={n_mid}: per_key vs 8192 = {:.3}x > 1.350x",
                            med_lo as f64 / 1_000.0
                        );
                        assert!(
                            med_hi <= 1_350,
                            "#226 {shape} n={n_mid}: per_key vs 12289 = {:.3}x > 1.350x",
                            med_hi as f64 / 1_000.0
                        );
                    }
                }

                for (shape, med, max_iso) in r24_04_results {
                    assert!(
                        med <= max_iso,
                        "R24-04 (#210) {shape} 8192->8193 per_key={:.3}x > {:.3}x",
                        med as f64 / 1_000.0,
                        max_iso as f64 / 1_000.0
                    );
                }
            }

            for &n in &[16_385_usize, 65_537, 100_000] {
                const U128_ITERS: usize = 21;
                const U128_MED: usize = U128_ITERS / 2;
                let pairs = gen_shape("u128wide", n);
                let (mut arena, mut buf) = make_arena_and_buf(&pairs);
                let init_buf = buf.clone();
                let mm = pairs.iter().map(|p| p.0).min().unwrap();
                let xm = pairs.iter().map(|p| p.0).max().unwrap();
                let mut scratch = MaterializeSortScratch::default();
                scratch.ensure_full_reserved();
                let mut leaf_buf = vec![(0_u64, 0_u32); n];
                // 1 untimed warmup pass of all 3 routines before timing.
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mm,
                    xm,
                    true,
                );
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sort_leaf_u64(
                    &arena,
                    &mut buf,
                    &mut leaf_buf,
                    mm,
                    xm,
                    mm,
                    xm,
                    true,
                );
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);

                let mut r_leaf = Vec::with_capacity(U128_ITERS);
                let mut r_ind = Vec::with_capacity(U128_ITERS);
                for iter in 0..U128_ITERS {
                    let (t_ss, t_leaf, t_ind) = if (iter & 1) == 0 {
                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mm,
                            xm,
                            true,
                        );
                        let dt_ss = t0.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sort_leaf_u64(
                            &arena,
                            &mut buf,
                            &mut leaf_buf,
                            mm,
                            xm,
                            mm,
                            xm,
                            true,
                        );
                        let dt_leaf = t1.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t2 = std::time::Instant::now();
                        IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                        let dt_ind = t2.elapsed().as_nanos();

                        (dt_ss, dt_leaf, dt_ind)
                    } else {
                        buf.copy_from_slice(&init_buf);
                        let t2 = std::time::Instant::now();
                        IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                        let dt_ind = t2.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sort_leaf_u64(
                            &arena,
                            &mut buf,
                            &mut leaf_buf,
                            mm,
                            xm,
                            mm,
                            xm,
                            true,
                        );
                        let dt_leaf = t1.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mm,
                            xm,
                            true,
                        );
                        let dt_ss = t0.elapsed().as_nanos();

                        (dt_ss, dt_leaf, dt_ind)
                    };

                    r_leaf.push((t_ss * 1_000) / t_leaf.max(1));
                    r_ind.push((t_ss * 1_000) / t_ind.max(1));
                }
                r_leaf.sort_unstable();
                r_ind.sort_unstable();
                let med_leaf = r_leaf[U128_MED];
                let med_ind = r_ind[U128_MED];
                eprintln!(
                    "R21-P02/R22-T01/R23-01 u128wide n={n}: vs_leaf={:.3}x, vs_ind={:.3}x",
                    med_leaf as f64 / 1_000.0,
                    med_ind as f64 / 1_000.0
                );
                // Restored <= 1.150x limit (#236) stabilized via warmup + 21 alternating paired
                // rounds; measured release medians: n=16,385 0.863x, n=65,537 0.726x, n=100,000 0.718x.
                assert!(
                    med_leaf <= 1_150,
                    "R21-P02/R22-T01/R23-01 u128wide n={n}: paired_med vs sort_leaf_u64 = {:.3}x > 1.150x",
                    med_leaf as f64 / 1_000.0
                );
                assert!(
                    med_ind < 800,
                    "R21-P02/R22-T01 u128wide n={n}: paired_med vs indirect = {:.3}x >= 0.800x",
                    med_ind as f64 / 1_000.0
                );
            }

            // pair64 and pair64w at n = 100,000 must beat indirect sort (< 0.80x), and pair64w
            // 65,536 -> 65,537 must have no boundary cliff (< 1.25x).
            for shape in ["pair64", "pair64w"] {
                let pairs = gen_shape(shape, 100_000);
                let (mut arena, mut buf) = make_arena_and_buf(&pairs);
                let init_buf = buf.clone();
                let mm = pairs.iter().map(|p| p.0).min().unwrap();
                let xm = pairs.iter().map(|p| p.0).max().unwrap();
                let mi = pairs.iter().map(|p| p.1).min().unwrap();
                let xi = pairs.iter().map(|p| p.1).max().unwrap();
                let mut r_ind = Vec::with_capacity(ITERS);
                for _ in 0..ITERS {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        false,
                    );
                    let t_ss = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let t_ind = t1.elapsed().as_nanos();

                    r_ind.push((t_ss * 1_000) / t_ind.max(1));
                }
                r_ind.sort_unstable();
                let med_ind = r_ind[MED];
                assert!(
                    med_ind < 800,
                    "R21-N01/R23-12 {shape} 100k: paired_med vs indirect = {:.3}x >= 0.800x",
                    med_ind as f64 / 1_000.0
                );
            }
            {
                let mut pw_lo = prep_shape("pair64w", 65_536);
                let mut pw_hi = prep_shape("pair64w", 65_537);
                let mut buf_lo = pw_lo.1.clone();
                let mut buf_hi = pw_hi.1.clone();
                // 1 untimed warmup for both sizes before alternating order measurement.
                buf_lo.copy_from_slice(&pw_lo.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut pw_lo.0,
                    &mut buf_lo,
                    &mut scratch,
                    pw_lo.2,
                    pw_lo.3,
                    pw_lo.4,
                    pw_lo.5,
                    pw_lo.6,
                );
                buf_hi.copy_from_slice(&pw_hi.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut pw_hi.0,
                    &mut buf_hi,
                    &mut scratch,
                    pw_hi.2,
                    pw_hi.3,
                    pw_hi.4,
                    pw_hi.5,
                    pw_hi.6,
                );
                let mut r_fwd = Vec::with_capacity(ITERS);
                let mut r_rev = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                        buf_lo.copy_from_slice(&pw_lo.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut pw_lo.0,
                            &mut buf_lo,
                            &mut scratch,
                            pw_lo.2,
                            pw_lo.3,
                            pw_lo.4,
                            pw_lo.5,
                            pw_lo.6,
                        );
                        let dt_lo = t0.elapsed().as_nanos();

                        buf_hi.copy_from_slice(&pw_hi.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut pw_hi.0,
                            &mut buf_hi,
                            &mut scratch,
                            pw_hi.2,
                            pw_hi.3,
                            pw_hi.4,
                            pw_hi.5,
                            pw_hi.6,
                        );
                        let dt_hi = t1.elapsed().as_nanos();
                        (dt_lo, dt_hi)
                    } else {
                        buf_hi.copy_from_slice(&pw_hi.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut pw_hi.0,
                            &mut buf_hi,
                            &mut scratch,
                            pw_hi.2,
                            pw_hi.3,
                            pw_hi.4,
                            pw_hi.5,
                            pw_hi.6,
                        );
                        let dt_hi = t1.elapsed().as_nanos();

                        buf_lo.copy_from_slice(&pw_lo.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut pw_lo.0,
                            &mut buf_lo,
                            &mut scratch,
                            pw_lo.2,
                            pw_lo.3,
                            pw_lo.4,
                            pw_lo.5,
                            pw_lo.6,
                        );
                        let dt_lo = t0.elapsed().as_nanos();
                        (dt_lo, dt_hi)
                    };

                    r_fwd.push((dt_hi * 1_000) / dt_lo.max(1));
                    r_rev.push((dt_lo * 1_000) / dt_hi.max(1));
                }
                r_fwd.sort_unstable();
                r_rev.sort_unstable();
                let med_fwd = r_fwd[MED];
                let med_rev = r_rev[MED];
                eprintln!(
                    "R23-12 sort pair64w 65536->65537: fwd={:.3}x, inv={:.3}x",
                    med_fwd as f64 / 1_000.0,
                    med_rev as f64 / 1_000.0
                );
                assert!(
                    med_fwd < 1_250 && med_rev < 1_250,
                    "R23-12 sort pair64w 65536->65537 cliff: fwd={:.3}x, inv={:.3}x",
                    med_fwd as f64 / 1_000.0,
                    med_rev as f64 / 1_000.0
                );
            }

            // R22-05: clustered_top40 & clustered_idx64 at n = 8_192, clustered_top40 & clustered_idx40 at n = 40_000
            for &(n, ind_pct, shapes) in &[
                (
                    8_192_usize,
                    82_u128,
                    [("clustered_top40", 200_u128), ("clustered_idx64", 200_u128)],
                ),
                (
                    40_000_usize,
                    80_u128,
                    [("clustered_top40", 155_u128), ("clustered_idx40", 185_u128)],
                ),
            ] {
                let (mut u40_arena, u40_init, u40_mm, u40_xm, u40_mi, u40_xi, u40_eq) =
                    prep_shape("u40", n);
                let mut u40_buf = u40_init.clone();
                for (shape, u40_pct) in shapes {
                    let (mut arena, init_buf, mm, xm, mi, xi, all_eq) = prep_shape(shape, n);
                    let mut buf = init_buf.clone();
                    let mut r_u40 = Vec::with_capacity(ITERS);
                    let mut r_ind = Vec::with_capacity(ITERS);
                    for _ in 0..ITERS {
                        u40_buf.copy_from_slice(&u40_init);
                        let t_u = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut u40_arena,
                            &mut u40_buf,
                            &mut scratch,
                            u40_mm,
                            u40_xm,
                            u40_mi,
                            u40_xi,
                            u40_eq,
                        );
                        let dt_u40 = t_u.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_ss = t0.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                        let dt_ind = t1.elapsed().as_nanos();

                        r_u40.push((dt_ss * 1_000) / dt_u40.max(1));
                        r_ind.push((dt_ss * 1_000) / dt_ind.max(1));
                    }
                    r_u40.sort_unstable();
                    r_ind.sort_unstable();
                    let med_u40 = r_u40[MED];
                    let med_ind = r_ind[MED];
                    eprintln!(
                        "R22-05 {shape} n={n}: vs_u40={:.3}x, vs_ind={:.3}x",
                        med_u40 as f64 / 1_000.0,
                        med_ind as f64 / 1_000.0,
                    );
                    assert!(
                        med_u40 < u40_pct * 10,
                        "R22-05 {shape} n={n}: paired_med vs u40 = {:.3}x >= {}%",
                        med_u40 as f64 / 1_000.0,
                        u40_pct
                    );
                    assert!(
                        med_ind < ind_pct * 10,
                        "R22-05 {shape} n={n}: paired_med vs indirect = {:.3}x >= {}%",
                        med_ind as f64 / 1_000.0,
                        ind_pct
                    );
                }
            }

            // R22-P03/R23-03/R23-01: comparison-leaf guards (<= 1.400x at 4,097; <= 1.200x at 8,192 and 100,000)
            // using warmup + alternating paired medians.
            // Measured release distributions vs comparison leaf:
            // - arm64: n=4,097 0.819x..1.001x, n=8,192 0.813x..1.030x, n=100,000 0.715x..0.911x
            // - x86_64 (R26-03): clu48p n=4,097 reached 1.255x under parallel load against old 1.250x.
            for &n in &[4_097_usize, 8_192, 100_000] {
                let max_ratio = if n == 4_097 { 1_400 } else { 1_200 };
                let mut leaf_buf = vec![(0_u64, 0_u32); n];
                for shape in [
                    "clu48",
                    "clu65",
                    "pairg65",
                    "clu48p",
                    "clu65p",
                    "pairg65p",
                    "outlier",
                    "outlier60",
                ] {
                    let (mut arena, init_buf, mm, xm, mi, xi, all_eq) = prep_shape(shape, n);
                    let mut buf = init_buf.clone();
                    // 1 untimed warmup of both paths.
                    buf.copy_from_slice(&init_buf);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    buf.copy_from_slice(&init_buf);
                    IncrementalAccountCache::sort_leaf_u64(
                        &arena,
                        &mut buf,
                        &mut leaf_buf,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let mut r_leaf = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (t_ss, t_leaf) = if (iter & 1) == 0 {
                            buf.copy_from_slice(&init_buf);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut arena,
                                &mut buf,
                                &mut scratch,
                                mm,
                                xm,
                                mi,
                                xi,
                                all_eq,
                            );
                            let dt_ss = t0.elapsed().as_nanos();

                            buf.copy_from_slice(&init_buf);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sort_leaf_u64(
                                &arena,
                                &mut buf,
                                &mut leaf_buf,
                                mm,
                                xm,
                                mi,
                                xi,
                                all_eq,
                            );
                            let dt_leaf = t1.elapsed().as_nanos().max(1);
                            (dt_ss, dt_leaf)
                        } else {
                            buf.copy_from_slice(&init_buf);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sort_leaf_u64(
                                &arena,
                                &mut buf,
                                &mut leaf_buf,
                                mm,
                                xm,
                                mi,
                                xi,
                                all_eq,
                            );
                            let dt_leaf = t1.elapsed().as_nanos().max(1);

                            buf.copy_from_slice(&init_buf);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut arena,
                                &mut buf,
                                &mut scratch,
                                mm,
                                xm,
                                mi,
                                xi,
                                all_eq,
                            );
                            let dt_ss = t0.elapsed().as_nanos();
                            (dt_ss, dt_leaf)
                        };

                        r_leaf.push((t_ss * 1_000) / t_leaf);
                    }
                    r_leaf.sort_unstable();
                    let med_leaf = r_leaf[MED];
                    eprintln!(
                        "R22-P03 {shape} n={n}: vs_cmp_leaf={:.3}x",
                        med_leaf as f64 / 1_000.0
                    );
                    assert!(
                        med_leaf <= max_ratio,
                        "R22-P03 {shape} n={n}: paired_med vs comparison leaf = {:.3}x > {:.3}x",
                        med_leaf as f64 / 1_000.0,
                        max_ratio as f64 / 1_000.0
                    );
                }
            }

            // R24-05 (#217): keys << 6 and shuffled (0..n) * 1_000_000 must stay <= 1.100x of u40
            // and 40-bit * 1_000_000 (60-bit span) <= 1.150x at n = 10k and 100k.
            for &n in &[10_000_usize, 100_000] {
                let u40_pairs = gen_shape("u40", n);
                let shl6_pairs: Vec<(u128, u128)> = u40_pairs
                    .iter()
                    .map(|&(m, _)| {
                        let v = 100 + ((m - 100) << 6);
                        (v, v)
                    })
                    .collect();
                let scrambled_m1e6_pairs: Vec<(u128, u128)> = {
                    let mut perm: Vec<usize> = (0..n).collect();
                    for i in (1..n).rev() {
                        let j =
                            (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0001)
                                as usize)
                                % (i + 1);
                        perm.swap(i, j);
                    }
                    perm.into_iter()
                        .map(|idx| {
                            let v = 100 + (idx as u128) * 1_000_000;
                            (v, v)
                        })
                        .collect()
                };
                let m1e6_pairs: Vec<(u128, u128)> = u40_pairs
                    .iter()
                    .map(|&(m, _)| {
                        let v = 100 + (m - 100) * 1_000_000;
                        (v, v)
                    })
                    .collect();
                let m1e6_odd_pairs: Vec<(u128, u128)> = u40_pairs
                    .iter()
                    .map(|&(m, _)| {
                        let v = 100 + (m - 100) * 1_000_001;
                        (v, v)
                    })
                    .collect();
                let _ = run_sample_sort(&shl6_pairs);
                let _ = run_sample_sort(&scrambled_m1e6_pairs);
                let _ = run_sample_sort(&m1e6_pairs);
                let _ = run_sample_sort(&m1e6_odd_pairs);
                let (a0, i0) = make_arena_and_buf(&u40_pairs);
                let (a1, i1) = make_arena_and_buf(&shl6_pairs);
                let (a2, i2) = make_arena_and_buf(&scrambled_m1e6_pairs);
                let (a3, i3) = make_arena_and_buf(&m1e6_pairs);
                let (a4, i4) = make_arena_and_buf(&m1e6_odd_pairs);
                let b0 = i0.clone();
                let b1 = i1.clone();
                let b2 = i2.clone();
                let b3 = i3.clone();
                let b4 = i4.clone();
                let mm0 = u40_pairs.iter().map(|p| p.0).min().unwrap();
                let xm0 = u40_pairs.iter().map(|p| p.0).max().unwrap();
                let mm1 = shl6_pairs.iter().map(|p| p.0).min().unwrap();
                let xm1 = shl6_pairs.iter().map(|p| p.0).max().unwrap();
                let mm2 = scrambled_m1e6_pairs.iter().map(|p| p.0).min().unwrap();
                let xm2 = scrambled_m1e6_pairs.iter().map(|p| p.0).max().unwrap();
                let mm3 = m1e6_pairs.iter().map(|p| p.0).min().unwrap();
                let xm3 = m1e6_pairs.iter().map(|p| p.0).max().unwrap();
                let mm4 = m1e6_odd_pairs.iter().map(|p| p.0).min().unwrap();
                let xm4 = m1e6_odd_pairs.iter().map(|p| p.0).max().unwrap();
                let mut entries = [
                    (a0, &i0, b0, mm0, xm0),
                    (a1, &i1, b1, mm1, xm1),
                    (a2, &i2, b2, mm2, xm2),
                    (a3, &i3, b3, mm3, xm3),
                    (a4, &i4, b4, mm4, xm4),
                ];
                // 1 untimed warmup across all 5 buffers.
                for (a, init, b, mm, xm) in &mut entries {
                    b.copy_from_slice(init);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        a,
                        b,
                        &mut scratch,
                        *mm,
                        *xm,
                        *mm,
                        *xm,
                        true,
                    );
                }
                let mut r_shl6 = Vec::with_capacity(ITERS);
                let mut r_scr_m1e6 = Vec::with_capacity(ITERS);
                let mut r_m1e6 = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let mut dts = [0_u128; 5];
                    let order: [usize; 5] = if (iter & 1) == 0 {
                        [0, 1, 2, 3, 4]
                    } else {
                        [4, 3, 2, 1, 0]
                    };
                    for &idx in &order {
                        let (a, init, b, mm, xm) = &mut entries[idx];
                        b.copy_from_slice(init);
                        let t = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            a,
                            b,
                            &mut scratch,
                            *mm,
                            *xm,
                            *mm,
                            *xm,
                            true,
                        );
                        dts[idx] = t.elapsed().as_nanos().max(1);
                    }
                    r_shl6.push((dts[1] * 1_000) / dts[0]);
                    r_scr_m1e6.push((dts[2] * 1_000) / dts[0]);
                    r_m1e6.push((dts[3] * 1_000) / dts[4]);
                }
                r_shl6.sort_unstable();
                r_scr_m1e6.sort_unstable();
                r_m1e6.sort_unstable();
                let med_shl6 = r_shl6[MED];
                let med_scr_m1e6 = r_scr_m1e6[MED];
                let med_m1e6 = r_m1e6[MED];
                eprintln!(
                    "R24-05 (#217) n={n}: u40_shl6/u40={:.3}x, scrambled_m1e6/u40={:.3}x, u40_m1e6/m1e6_odd={:.3}x",
                    med_shl6 as f64 / 1_000.0,
                    med_scr_m1e6 as f64 / 1_000.0,
                    med_m1e6 as f64 / 1_000.0
                );
                assert!(
                    med_shl6 <= 1_100,
                    "R24-05 (#217) u40_shl6 n={n}: paired_med vs u40 = {:.3}x > 1.100x",
                    med_shl6 as f64 / 1_000.0
                );
                assert!(
                    med_scr_m1e6 <= 1_100,
                    "R24-05 (#217) scrambled_m1e6 n={n}: paired_med vs u40 = {:.3}x > 1.100x",
                    med_scr_m1e6 as f64 / 1_000.0
                );
                assert!(
                    med_m1e6 <= 1_150,
                    "R24-05 (#217) u40_m1e6 n={n}: paired_med vs u40_m1e6_odd = {:.3}x > 1.150x",
                    med_m1e6 as f64 / 1_000.0
                );
            }

            let make_m1e6_u24 = |n: usize| -> Vec<(u128, u128)> {
                (0..n)
                    .map(|i| {
                        let q = u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0024)
                                & ((1_u64 << 24) - 1),
                        );
                        let m = 100 + q * 1_000_000;
                        (m, m)
                    })
                    .collect()
            };
            let run_paired_vs_u40 = |pairs: &[(u128, u128)],
                                     u40_pairs: &[(u128, u128)],
                                     sc: &mut MaterializeSortScratch|
             -> u128 {
                let (mut a_u, i_u) = make_arena_and_buf(u40_pairs);
                let mut b_u = i_u.clone();
                let mm_u = u40_pairs.iter().map(|p| p.0).min().unwrap();
                let xm_u = u40_pairs.iter().map(|p| p.0).max().unwrap();

                let (mut a_x, i_x) = make_arena_and_buf(pairs);
                let mut b_x = i_x.clone();
                let mm_x = pairs.iter().map(|p| p.0).min().unwrap();
                let xm_x = pairs.iter().map(|p| p.0).max().unwrap();
                let mi_x = pairs.iter().map(|p| p.1).min().unwrap();
                let xi_x = pairs.iter().map(|p| p.1).max().unwrap();
                let all_eq = pairs.iter().all(|&(m, i)| m == i);

                let mut ratios = Vec::with_capacity(ITERS);
                for iter in 0..=ITERS {
                    let (dt_x, dt_u) = if (iter & 1) == 0 {
                        b_u.copy_from_slice(&i_u);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_u, &mut b_u, sc, mm_u, xm_u, mm_u, xm_u, true,
                        );
                        let du = t0.elapsed().as_nanos().max(1);

                        b_x.copy_from_slice(&i_x);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_x, &mut b_x, sc, mm_x, xm_x, mi_x, xi_x, all_eq,
                        );
                        let dx = t1.elapsed().as_nanos().max(1);
                        (dx, du)
                    } else {
                        b_x.copy_from_slice(&i_x);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_x, &mut b_x, sc, mm_x, xm_x, mi_x, xi_x, all_eq,
                        );
                        let dx = t1.elapsed().as_nanos().max(1);

                        b_u.copy_from_slice(&i_u);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_u, &mut b_u, sc, mm_u, xm_u, mm_u, xm_u, true,
                        );
                        let du = t0.elapsed().as_nanos().max(1);
                        (dx, du)
                    };
                    if iter > 0 {
                        ratios.push((dt_x * 1_000) / dt_u);
                    }
                }
                ratios.sort_unstable();
                ratios[MED]
            };

            // R25-06 / R25-11 (#230): random multiples of 1e6 below 2^44 and outl30 must not
            // misfire into pdqsort (pin vs u40 at n = 41_212, 50_000, 88_000).
            // Measured release distributions vs u40 for m1e6_u24:
            // - arm64: 0.988x..1.012x
            // - x86_64 (R26-03): 1.153x..1.184x (5 radix passes with tz=6 vs 4-5 on u40).
            // Bound <= 1.250x passes reliably on x86_64 while catching regressions.
            for &n in &[50_000_usize, 88_000] {
                let u40 = gen_shape("u40", n);
                let m1e6_u24 = make_m1e6_u24(n);
                let _ = run_sample_sort(&m1e6_u24);
                let med = run_paired_vs_u40(&m1e6_u24, &u40, &mut scratch);
                eprintln!(
                    "R25-06/11 (#230) m1e6_u24 n={n}: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 1_250,
                    "R25-06/11 (#230) m1e6_u24 n={n}: vs_u40={:.3}x > 1.250x",
                    med as f64 / 1_000.0
                );
            }
            for &n in &[41_212_usize, 88_000] {
                let u40 = gen_shape("u40", n);
                let outl30 = gen_shape("outl30", n);
                let med = run_paired_vs_u40(&outl30, &u40, &mut scratch);
                eprintln!(
                    "R25-11 (#230) outl30 n={n}: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 1_250,
                    "R25-11 (#230) outl30 n={n}: vs_u40={:.3}x > 1.250x",
                    med as f64 / 1_000.0
                );
            }

            // R25-10 (#231): dense teeth64 & teethc64c2 per-key n = 10_000 vs 8_192 (<= 1.150x).
            let gen_dense_teeth =
                |t: usize, n: usize, c2: bool, var_idx: bool| -> Vec<(u128, u128)> {
                    let per = n / t;
                    let mut pairs = Vec::with_capacity(n);
                    for r in 0..t {
                        for lvl in 0..per {
                            let raw = lvl * t + r;
                            let m = 100 + (if c2 { raw / 2 } else { raw }) as u128;
                            let x = if var_idx {
                                1_000 + u128::from((r * per + lvl) as u64)
                            } else {
                                m
                            };
                            pairs.push((m, x));
                        }
                    }
                    for i in (per * t)..n {
                        let m = 100 + (i as u128);
                        let x = if var_idx { 1_000 + (i as u128) } else { m };
                        pairs.push((m, x));
                    }
                    pairs
                };
            for &(label, c2, var_idx) in &[
                ("dense_teeth64", false, false),
                ("dense_teethc64c2_eq", true, false),
                ("dense_teethc64c2_var", true, true),
            ] {
                let lo_p = gen_dense_teeth(64, 8_192, c2, var_idx);
                let hi_p = gen_dense_teeth(64, 10_000, c2, var_idx);
                let (mut a_lo, i_lo) = make_arena_and_buf(&lo_p);
                let (mut a_hi, i_hi) = make_arena_and_buf(&hi_p);
                let mut b_lo = i_lo.clone();
                let mut b_hi = i_hi.clone();
                let mm_lo = lo_p.iter().map(|p| p.0).min().unwrap();
                let xm_lo = lo_p.iter().map(|p| p.0).max().unwrap();
                let mi_lo = lo_p.iter().map(|p| p.1).min().unwrap();
                let xi_lo = lo_p.iter().map(|p| p.1).max().unwrap();
                let mm_hi = hi_p.iter().map(|p| p.0).min().unwrap();
                let xm_hi = hi_p.iter().map(|p| p.0).max().unwrap();
                let mi_hi = hi_p.iter().map(|p| p.1).min().unwrap();
                let xi_hi = hi_p.iter().map(|p| p.1).max().unwrap();
                let mut ratios = Vec::with_capacity(ITERS);
                for iter in 0..=ITERS {
                    let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                        b_lo.copy_from_slice(&i_lo);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_lo,
                            &mut b_lo,
                            &mut scratch,
                            mm_lo,
                            xm_lo,
                            mi_lo,
                            xi_lo,
                            !var_idx,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);

                        b_hi.copy_from_slice(&i_hi);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_hi,
                            &mut b_hi,
                            &mut scratch,
                            mm_hi,
                            xm_hi,
                            mi_hi,
                            xi_hi,
                            !var_idx,
                        );
                        let d1 = t1.elapsed().as_nanos().max(1);
                        (d0, d1)
                    } else {
                        b_hi.copy_from_slice(&i_hi);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_hi,
                            &mut b_hi,
                            &mut scratch,
                            mm_hi,
                            xm_hi,
                            mi_hi,
                            xi_hi,
                            !var_idx,
                        );
                        let d1 = t1.elapsed().as_nanos().max(1);

                        b_lo.copy_from_slice(&i_lo);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut a_lo,
                            &mut b_lo,
                            &mut scratch,
                            mm_lo,
                            xm_lo,
                            mi_lo,
                            xi_lo,
                            !var_idx,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        (d0, d1)
                    };
                    if iter > 0 {
                        ratios.push((dt_hi * 8_192 * 1_000) / (dt_lo * 10_000));
                    }
                }
                ratios.sort_unstable();
                let med = ratios[MED];
                eprintln!(
                    "R25-10 (#231) {label} 8192->10000 per_key={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 1_150,
                    "R25-10 (#231) {label} 8192->10000 per_key={:.3}x > 1.150x",
                    med as f64 / 1_000.0
                );
            }

            // R25-12 (#232): calibrated release timing guards for nudge (mutNG), low-bits (mutLB),
            // sparse_first (mutRF), sparse_cluster_last/cluster_cap removal (mutSCL/mutCC), and Eytzinger (mutEY).
            // Measured release distributions vs u40:
            // - arm64:
            //   n=8,000:  m1e6_u24 1.012x, clu65 1.577x..1.600x, outlier 1.718x..1.735x, pair64 1.229x..1.235x, clu48 1.192x..1.225x
            //   n=24,000: m1e6_u24 0.998x, clu65 1.381x..1.383x, outlier 1.114x..1.122x, pair64 0.946x..0.979x, clu48 1.029x..1.051x
            //   n=60,000: m1e6_u24 0.991x, clu65 1.257x..1.272x, outlier 1.127x..1.129x, pair64 0.857x..0.877x, clu48 1.045x..1.050x
            //   n=5,000:  clu48 1.208x..1.231x, pairg65 1.547x..1.559x
            // - x86_64 (R26-03): m1e6_u24 1.153x..1.184x; pair64 n=8,000 1.20x..1.30x, n=24,000 1.201x..1.461x
            //   (while mutNG causes 2.80x on pair64).
            for &(n, clu65_lim, outl_lim, p64_lim, clu48_lim) in &[
                (8_000_usize, 1_950_u128, 2_050_u128, 1_550_u128, 1_450_u128),
                (24_000_usize, 1_500_u128, 1_350_u128, 1_650_u128, 1_300_u128),
                (60_000_usize, 1_400_u128, 1_350_u128, 1_450_u128, 1_250_u128),
            ] {
                let u40 = gen_shape("u40", n);
                let m1e6_u24 = make_m1e6_u24(n);
                let med_m1e6 = run_paired_vs_u40(&m1e6_u24, &u40, &mut scratch);
                eprintln!(
                    "R25-12 (#232) m1e6_u24 n={n}: vs_u40={:.3}x",
                    med_m1e6 as f64 / 1_000.0
                );
                assert!(
                    med_m1e6 <= 1_250,
                    "R25-12 (#232) m1e6_u24 n={n}: vs_u40={:.3}x > 1.250x",
                    med_m1e6 as f64 / 1_000.0
                );
                for &(shape, limit) in &[
                    ("clu65", clu65_lim),
                    ("outlier", outl_lim),
                    ("pair64", p64_lim),
                    ("clu48", clu48_lim),
                ] {
                    let pairs = gen_shape(shape, n);
                    let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                    eprintln!(
                        "R25-12 (#232) {shape} n={n}: vs_u40={:.3}x",
                        med as f64 / 1_000.0
                    );
                    assert!(
                        med <= limit,
                        "R25-12 (#232) {shape} n={n}: vs_u40={:.3}x > {:.3}x",
                        med as f64 / 1_000.0,
                        limit as f64 / 1_000.0
                    );
                }
            }
            {
                let u40 = gen_shape("u40", 5_000);
                for &(shape, limit) in &[("clu48", 1_450_u128), ("pairg65", 1_950_u128)] {
                    let pairs = gen_shape(shape, 5_000);
                    let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                    eprintln!(
                        "R25-12 (#232) {shape} n=5000: vs_u40={:.3}x",
                        med as f64 / 1_000.0
                    );
                    assert!(
                        med <= limit,
                        "R25-12 (#232) {shape} n=5000: vs_u40={:.3}x > {:.3}x",
                        med as f64 / 1_000.0,
                        limit as f64 / 1_000.0
                    );
                }
            }

            // #232 feature-specific paired alternating-median timing guards:
            let run_paired_vs_ind =
                |label: &str,
                 pairs: &[(u128, u128)],
                 max_ratio: u128,
                 sc: &mut MaterializeSortScratch| {
                    let (mut arena, init_buf) = make_arena_and_buf(pairs);
                    let mut buf = init_buf.clone();
                    let mm = pairs.iter().map(|p| p.0).min().unwrap();
                    let xm = pairs.iter().map(|p| p.0).max().unwrap();
                    let mi = pairs.iter().map(|p| p.1).min().unwrap();
                    let xi = pairs.iter().map(|p| p.1).max().unwrap();
                    let all_eq = pairs.iter().all(|&(m, i)| m == i);
                    // Warmup
                    buf.copy_from_slice(&init_buf);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
                    );
                    buf.copy_from_slice(&init_buf);
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let mut ratios = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (dt_ss, dt_ind) = if (iter & 1) == 0 {
                            buf.copy_from_slice(&init_buf);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            buf.copy_from_slice(&init_buf);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                            let d1 = t1.elapsed().as_nanos().max(1);
                            (d0, d1)
                        } else {
                            buf.copy_from_slice(&init_buf);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                            let d1 = t1.elapsed().as_nanos().max(1);
                            buf.copy_from_slice(&init_buf);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
                            );
                            let d0 = t0.elapsed().as_nanos().max(1);
                            (d0, d1)
                        };
                        ratios.push((dt_ss * 1_000) / dt_ind);
                    }
                    ratios.sort_unstable();
                    let med = ratios[MED];
                    eprintln!(
                        "#232 {label} n={}: ss/indirect paired_med={:.3}x",
                        pairs.len(),
                        med as f64 / 1_000.0
                    );
                    assert!(
                        med <= max_ratio,
                        "#232 {label} n={}: ss/indirect paired_med={:.3}x > {:.3}x",
                        pairs.len(),
                        med as f64 / 1_000.0,
                        max_ratio as f64 / 1_000.0
                    );
                };
            // mutLB: m1e6_u22 n=24,000 & clu48_shl8 n=40,804 vs u40 (<= 1.250x; mutLB costs 1.89x..3.14x).
            for &(shape, n) in &[("m1e6_u22", 24_000_usize), ("clu48_shl8", 40_804)] {
                let u40 = gen_shape("u40", n);
                let pairs = gen_shape(shape, n);
                let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                eprintln!(
                    "#232 mutLB {shape} n={n}: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 1_250,
                    "#232 mutLB {shape} n={n}: vs_u40={:.3}x > 1.250x",
                    med as f64 / 1_000.0
                );
            }
            // mutNG: pair_skew30 n=24,000 vs u40 (<= 2.000x; arm64 ~1.63x) and vs indirect (<= 0.900x).
            {
                let u40 = gen_shape("u40", 24_000);
                let pairs = gen_shape("pair_skew30", 24_000);
                let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                eprintln!(
                    "#232 mutNG pair_skew30 n=24000: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 2_000,
                    "#232 mutNG pair_skew30 n=24000: vs_u40={:.3}x > 2.000x",
                    med as f64 / 1_000.0
                );
                run_paired_vs_ind("mutNG pair_skew30", &pairs, 900, &mut scratch);
            }
            // mutRF: rf_5pass n=5,202 vs indirect (arm64 0.887x; without sparse_first it runs 5 radix passes ~2.24x slower).
            run_paired_vs_ind(
                "mutRF rf_5pass",
                &gen_shape("rf_5pass", 5_202),
                1_300,
                &mut scratch,
            );
            // mutSCL / mutCC removal guard: scl_hit n=2,000 & cc_reject n=4,000 stay fast on radix
            // (arm64 ss/indirect: scl_hit 0.418x, cc_reject 0.368x; sparse_cluster_last pdq misfire costs > 2x).
            run_paired_vs_ind(
                "mutSCL scl_hit",
                &gen_shape("scl_hit", 2_000),
                750,
                &mut scratch,
            );
            run_paired_vs_ind(
                "mutCC cc_reject",
                &gen_shape("cc_reject", 4_000),
                750,
                &mut scratch,
            );
            // mutEY: Eytzinger u64 (u40 n=100,000) & u128 (clu65 n=100,000) vs indirect (arm64 0.474x, 0.490x).
            run_paired_vs_ind("mutEY u40", &gen_shape("u40", 100_000), 800, &mut scratch);
            run_paired_vs_ind(
                "mutEY clu65",
                &gen_shape("clu65", 100_000),
                800,
                &mut scratch,
            );
        }
    }
}
