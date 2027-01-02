//! Progressive piecewise-linear margin tiers and per-order risk term calculation.

use super::rate::{RationalMarginTier, ScaledTier, scale_tiers};
use crate::traits::{FeeModel, quantize_fee_quanta};
use crate::types::{
    FeeTreatment, InstrumentId, InstrumentKind, RejectReason, RiskError, SellFeeBound, Side,
};

pub(super) const ABS_GUARD_LIMIT: u128 = 1_u128 << 126;
pub(super) const BPS_SCALE: u128 = 10_000;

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
///
/// Rates are exact fractions scaled to one common denominator when the table is built, so the
/// evaluation keeps a single division and a single rounding.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(into = "LinearTierTableWire", try_from = "LinearTierTableWire")
)]
pub struct LinearTierTable {
    /// Basis-point view; empty when a rate is not a whole number of basis points.
    bps_tiers: Vec<LinearMarginTier>,
    rational_tiers: Vec<RationalMarginTier>,
    scaled: Vec<ScaledTier>,
    /// Common denominator of every rate in `scaled`.
    rate_den: u128,
    pub(super) cash_quantum: u128,
}

/// Persisted form of [`LinearTierTable`]. Exactly one of the two tier lists is present, so a
/// reader that only knows basis points fails on an exact table instead of misreading it.
#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
struct LinearTierTableWire {
    tiers: Option<Vec<LinearMarginTier>>,
    cash_quantum: u128,
    #[serde(default)]
    rational_tiers: Option<Vec<RationalMarginTier>>,
}

#[cfg(feature = "serde")]
impl From<LinearTierTable> for LinearTierTableWire {
    fn from(table: LinearTierTable) -> Self {
        let exact = table.bps_tiers.is_empty();
        Self {
            tiers: (!exact).then_some(table.bps_tiers),
            cash_quantum: table.cash_quantum,
            rational_tiers: exact.then_some(table.rational_tiers),
        }
    }
}

#[cfg(feature = "serde")]
impl TryFrom<LinearTierTableWire> for LinearTierTable {
    type Error = RiskError;

    fn try_from(wire: LinearTierTableWire) -> Result<Self, RiskError> {
        match (wire.tiers, wire.rational_tiers) {
            (Some(tiers), None) => Self::new(tiers, wire.cash_quantum),
            (None, Some(tiers)) => Self::from_rational(tiers, wire.cash_quantum),
            _ => Err(RiskError::InvalidConfig(
                "linear margin table requires exactly one of tiers and rational_tiers",
            )),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct U256([u64; 4]);

impl U256 {
    const ZERO: Self = Self([0; 4]);

    #[inline]
    pub(super) fn from_u128(v: u128) -> Self {
        Self([v as u64, (v >> 64) as u64, 0, 0])
    }

    #[inline]
    pub(super) fn is_zero(self) -> bool {
        self.0 == [0; 4]
    }

    pub(super) fn mul_u128(a: u128, b: u128) -> Self {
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

    pub(super) fn checked_add(self, rhs: Self) -> Option<Self> {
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

    pub(super) fn div_ceil_to_u128(self, den: Self) -> Result<u128, RiskError> {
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
        let mut rational = Vec::with_capacity(tiers.len());
        for tier in &tiers {
            if tier.mm_bps == 0 || tier.mm_bps > tier.im_bps || tier.im_bps > 10_000 {
                return Err(RiskError::InvalidConfig(
                    "tier rates must satisfy 0 < mm_bps <= im_bps <= 10_000",
                ));
            }
            rational.push(RationalMarginTier::try_from(*tier)?);
        }
        Self::from_rational(rational, cash_quantum)
    }

    /// Builds a table from tiers with exact rates, such as `1/15` and `1/30`.
    ///
    /// Applies the same invariants as [`Self::new`], compared by exact cross multiplication.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if an invariant fails or if the common denominator
    /// of the rates exceeds [`MAX_COMMON_RATE_DENOMINATOR`](crate::MAX_COMMON_RATE_DENOMINATOR).
    #[inline(never)]
    pub fn from_rational(
        tiers: Vec<RationalMarginTier>,
        cash_quantum: u128,
    ) -> Result<Self, RiskError> {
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
        if tiers.iter().any(|t| t.maintenance_rate > t.initial_rate) {
            return Err(RiskError::InvalidConfig(
                "tier rates must satisfy maintenance_rate <= initial_rate",
            ));
        }
        for pair in tiers.windows(2) {
            let (prev, tier) = (&pair[0], &pair[1]);
            if tier.floor_notional <= prev.floor_notional {
                return Err(RiskError::InvalidConfig(
                    "tier floor_notional must be strictly ascending",
                ));
            }
            if tier.initial_rate < prev.initial_rate
                || tier.maintenance_rate < prev.maintenance_rate
            {
                return Err(RiskError::InvalidConfig(
                    "tier margin rates must be non-decreasing for convexity (WorstCaseFillSubset)",
                ));
            }
        }
        let (scaled, rate_den) = scale_tiers(&tiers)?;
        let bps_tiers = tiers
            .iter()
            .map(RationalMarginTier::to_bps)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        Ok(Self {
            bps_tiers,
            rational_tiers: tiers,
            scaled,
            rate_den: u128::from(rate_den),
            cash_quantum,
        })
    }

    /// Cash quantum unit configured for this table.
    #[must_use]
    pub const fn cash_quantum(&self) -> u128 {
        self.cash_quantum
    }

    /// Returns the tiers in basis points.
    ///
    /// The slice is **empty** when any rate of the table is not a whole number of basis points.
    /// [`Self::rational_tiers`] returns the exact tiers of every table.
    #[must_use]
    pub fn tiers(&self) -> &[LinearMarginTier] {
        &self.bps_tiers
    }

    /// Returns the validated tiers with their exact rates.
    #[must_use]
    pub fn rational_tiers(&self) -> &[RationalMarginTier] {
        &self.rational_tiers
    }

    /// Common denominator to which the rates are scaled (`10_000` for basis-point tables).
    #[must_use]
    pub const fn rate_denominator(&self) -> u128 {
        self.rate_den
    }

    #[inline]
    pub(super) fn quantize_split_quanta(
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

    pub(super) fn compute_margins_u256(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        let q_n = raw_num / contract_den;
        let r_n = raw_num % contract_den;
        let mut im_num = U256::ZERO;
        let mut mm_num = U256::ZERO;

        for (idx, tier) in self.scaled.iter().enumerate() {
            if q_n < tier.floor_notional || (q_n == tier.floor_notional && r_n == 0) {
                break;
            }
            let upper = self
                .scaled
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let slice_num = if q_n >= upper {
                (upper - tier.floor_notional) * contract_den
            } else {
                raw_num - tier.floor_notional * contract_den
            };
            im_num = im_num
                .checked_add(U256::mul_u128(slice_num, u128::from(tier.im_num)))
                .ok_or(RiskError::ArithmeticOverflow)?;
            if compute_mm {
                mm_num = mm_num
                    .checked_add(U256::mul_u128(slice_num, u128::from(tier.mm_num)))
                    .ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        let den_u256 = U256::mul_u128(
            contract_den
                .checked_mul(self.rate_den)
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
    pub(super) fn compute_margins_fast_u128(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Option<(u128, u128, u128)> {
        let den = contract_den.checked_mul(self.rate_den)?;
        den.checked_mul(self.cash_quantum)?;

        let mut im_num = 0_u128;
        let mut mm_num = 0_u128;
        if contract_den == 1 {
            for (idx, tier) in self.scaled.iter().enumerate() {
                if raw_num <= tier.floor_notional {
                    break;
                }
                let slice = match self.scaled.get(idx + 1) {
                    Some(next) if raw_num >= next.floor_notional => {
                        next.floor_notional - tier.floor_notional
                    }
                    _ => raw_num - tier.floor_notional,
                };
                im_num = im_num.checked_add(slice.checked_mul(u128::from(tier.im_num))?)?;
                if compute_mm {
                    mm_num = mm_num.checked_add(slice.checked_mul(u128::from(tier.mm_num))?)?;
                }
            }
        } else if self.scaled.len() == 1 {
            im_num = raw_num.checked_mul(u128::from(self.scaled[0].im_num))?;
            if compute_mm {
                mm_num = raw_num.checked_mul(u128::from(self.scaled[0].mm_num))?;
            }
        } else {
            let mut floor_num = 0_u128;
            for (idx, tier) in self.scaled.iter().enumerate() {
                if raw_num <= floor_num {
                    break;
                }
                let slice_num = if let Some(next) = self.scaled.get(idx + 1) {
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
                im_num = im_num.checked_add(slice_num.checked_mul(u128::from(tier.im_num))?)?;
                if compute_mm {
                    mm_num = mm_num.checked_add(slice_num.checked_mul(u128::from(tier.mm_num))?)?;
                }
            }
        }
        Some((im_num, mm_num, den))
    }

    pub(super) fn compute_margins_split(
        &self,
        raw_num: u128,
        contract_den: u128,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        let q_n = raw_num / contract_den;
        let r_n = raw_num % contract_den;

        let Some(d_scale) = self.rate_den.checked_mul(self.cash_quantum) else {
            return self.compute_margins_u256(raw_num, contract_den, compute_mm);
        };

        let mut a_im = 0_u128;
        let mut b_im = 0_u128;
        let mut a_mm = 0_u128;
        let mut b_mm = 0_u128;
        for (idx, tier) in self.scaled.iter().enumerate() {
            if q_n < tier.floor_notional || (q_n == tier.floor_notional && r_n == 0) {
                break;
            }
            let upper = self
                .scaled
                .get(idx + 1)
                .map_or(u128::MAX, |next| next.floor_notional);
            let (slice_q, slice_r) = if q_n >= upper {
                (upper - tier.floor_notional, 0)
            } else {
                (q_n - tier.floor_notional, r_n)
            };
            let Some(im_q_term) = slice_q.checked_mul(u128::from(tier.im_num)) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            let Some(next_a_im) = a_im.checked_add(im_q_term) else {
                return self.compute_margins_u256(raw_num, contract_den, compute_mm);
            };
            a_im = next_a_im;
            if slice_r > 0 {
                let Some(im_r_term) = slice_r.checked_mul(u128::from(tier.im_num)) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                b_im = im_r_term;
            }
            if compute_mm {
                let Some(mm_q_term) = slice_q.checked_mul(u128::from(tier.mm_num)) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                let Some(next_a_mm) = a_mm.checked_add(mm_q_term) else {
                    return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                };
                a_mm = next_a_mm;
                if slice_r > 0 {
                    let Some(mm_r_term) = slice_r.checked_mul(u128::from(tier.mm_num)) else {
                        return self.compute_margins_u256(raw_num, contract_den, compute_mm);
                    };
                    b_mm = mm_r_term;
                }
            }
        }

        if contract_den == 1 && self.cash_quantum == 1 {
            let im = quantize_fee_quanta(a_im, self.rate_den, 1, true)?;
            let mm = if compute_mm {
                quantize_fee_quanta(a_mm, self.rate_den, 1, true)?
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
    pub(super) fn compute_margins_inner(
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

/// Same view as [`LinearTierTable::tiers`]: empty when a rate does not fit in basis points.
impl AsRef<[LinearMarginTier]> for LinearTierTable {
    #[inline]
    fn as_ref(&self) -> &[LinearMarginTier] {
        &self.bps_tiers
    }
}

/// Telemetry counters matching Xynthex `M2Stats` (`answered`, `fallbacks`, `builds`, `deferred`,
/// plus `overlay_unmemoizable_misses`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CacheStats {
    /// Number of admission queries answered directly by the fast exact cache.
    pub answered: u64,
    /// Number of queries that fell back to [`MarginOracle`](crate::MarginOracle) (`ABS >= 2^126`, uncertified fee, etc.).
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
