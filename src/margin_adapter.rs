//! Adapter bridging `margin-rs 0.3` rules into [`MarginOracle`] for differential
//! oracle verification and out-of-domain fallback evaluation (`feature = "margin"`,
//! ADR 0002 §2 & ADR 0003 §4).

use std::sync::Mutex;

use margin_rs::Decimal;
use margin_rs::ids::Asset as MrAsset;
use margin_rs::initial_margin::RuleId;
use margin_rs::rules::{MarginTier, TieredLinearIm};

use crate::incremental::{IncrementalAccountCache, LinearMarginTier};
use crate::traits::{MarginOracle, MarginQuery, MarginResult};
use crate::types::{
    FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, RiskError, Side,
};

const MAX_DECIMAL_SCALE: u32 = 28;
const MAX_DECIMAL_MANTISSA: u128 = (1_u128 << 96) - 1;
const PREALLOC_INST_IDS: usize = 64;

const U768_LIMBS: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
struct U768([u64; U768_LIMBS]);

impl PartialOrd for U768 {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for U768 {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        for (a, b) in self.0.iter().zip(other.0.iter()).rev() {
            let ord = a.cmp(b);
            if ord != core::cmp::Ordering::Equal {
                return ord;
            }
        }
        core::cmp::Ordering::Equal
    }
}

impl U768 {
    const ZERO: Self = Self([0; U768_LIMBS]);

    #[inline]
    const fn from_u128(value: u128) -> Self {
        let mut limbs = [0_u64; U768_LIMBS];
        limbs[0] = (value & (u64::MAX as u128)) as u64;
        limbs[1] = (value >> 64) as u64;
        Self(limbs)
    }

    #[inline]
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

        let mut limbs = [0_u64; U768_LIMBS];
        limbs[0] = l0;
        limbs[1] = l1;
        limbs[2] = l2;
        limbs[3] = l3;
        Self(limbs)
    }

    #[inline]
    fn is_zero(&self) -> bool {
        self.0 == [0; U768_LIMBS]
    }

    #[inline]
    fn active_limbs(&self) -> usize {
        let mut n = U768_LIMBS;
        while n > 0 && self.0[n - 1] == 0 {
            n -= 1;
        }
        n
    }

    fn checked_add(&self, other: &Self) -> Option<Self> {
        let mut out = [0_u64; U768_LIMBS];
        let mut carry = 0_u128;
        for i in 0..U768_LIMBS {
            let sum = u128::from(self.0[i]) + u128::from(other.0[i]) + carry;
            out[i] = (sum & (u64::MAX as u128)) as u64;
            carry = sum >> 64;
        }
        (carry == 0).then_some(Self(out))
    }

    fn checked_sub(&self, other: &Self) -> Option<Self> {
        let mut out = [0_u64; U768_LIMBS];
        let mut borrow = false;
        for i in 0..U768_LIMBS {
            let (d1, b1) = self.0[i].overflowing_sub(other.0[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            out[i] = d2;
            borrow = b1 || b2;
        }
        (!borrow).then_some(Self(out))
    }

    fn checked_mul_u128(&self, rhs: u128) -> Option<Self> {
        let m = self.active_limbs();
        if m == 0 || rhs == 0 {
            return Some(Self::ZERO);
        }
        let r0 = u128::from(rhs as u64);
        let r1 = rhs >> 64;
        let mut out = [0_u64; U768_LIMBS];
        let mut carry = 0_u128;
        for (i, &limb) in self.0[..m].iter().enumerate() {
            let cur = u128::from(limb) * r0 + carry;
            out[i] = cur as u64;
            carry = cur >> 64;
        }
        if carry != 0 {
            if m >= U768_LIMBS {
                return None;
            }
            out[m] = carry as u64;
        }
        if r1 != 0 {
            let mut carry1 = 0_u128;
            for (i, &limb) in self.0[..m].iter().enumerate() {
                let idx = i + 1;
                if idx >= U768_LIMBS {
                    if limb != 0 {
                        return None;
                    }
                    continue;
                }
                let cur = u128::from(limb) * r1 + u128::from(out[idx]) + carry1;
                out[idx] = cur as u64;
                carry1 = cur >> 64;
            }
            if carry1 != 0 {
                if m + 1 >= U768_LIMBS {
                    return None;
                }
                out[m + 1] = carry1 as u64;
            }
        }
        Some(Self(out))
    }

    /// Limb-wise division returning `ceil(self / den)` as `u128`.
    ///
    /// Uses chunked `u128 / u64` division for single-limb divisors and normalized
    /// Knuth Algorithm D over the active non-zero limb prefix for multi-limb divisors.
    fn div_ceil_to_u128(&self, den: &Self) -> Result<u128, RiskError> {
        if den.is_zero() {
            return Err(RiskError::ArithmeticOverflow);
        }
        if self.is_zero() {
            return Ok(0);
        }
        let n = den.active_limbs();
        let m = self.active_limbs();
        if m < n {
            return Ok(1);
        }
        if n == 1 {
            let d = u128::from(den.0[0]);
            let mut rem = 0_u128;
            let mut q = [0_u64; U768_LIMBS];
            for i in (0..m).rev() {
                let cur = (rem << 64) | u128::from(self.0[i]);
                q[i] = (cur / d) as u64;
                rem = cur % d;
            }
            if rem != 0 {
                let mut c = 1_u64;
                for limb in &mut q[..m] {
                    let (next, ov) = limb.overflowing_add(c);
                    *limb = next;
                    c = u64::from(ov);
                    if c == 0 {
                        break;
                    }
                }
                if c != 0 {
                    if m >= U768_LIMBS {
                        return Err(RiskError::ArithmeticOverflow);
                    }
                    q[m] = 1;
                }
            }
            if q[2..].iter().any(|&l| l != 0) {
                return Err(RiskError::ArithmeticOverflow);
            }
            return Ok(u128::from(q[0]) | (u128::from(q[1]) << 64));
        }

        // Normalized 64-bit limb Knuth Algorithm D (n >= 2, m >= n).
        let shift = den.0[n - 1].leading_zeros();
        let mut v_norm = [0_u64; U768_LIMBS];
        let mut u_norm = [0_u64; U768_LIMBS + 1];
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
        let mut q = [0_u64; U768_LIMBS];
        let q_len = m - n + 1;

        for j in (0..q_len).rev() {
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
            for limb in &mut q[..q_len] {
                let (next, ov) = limb.overflowing_add(c);
                *limb = next;
                c = u64::from(ov);
                if c == 0 {
                    break;
                }
            }
            if c != 0 {
                if q_len >= U768_LIMBS {
                    return Err(RiskError::ArithmeticOverflow);
                }
                q[q_len] = 1;
            }
        }
        if q[2..].iter().any(|&l| l != 0) {
            return Err(RiskError::ArithmeticOverflow);
        }
        Ok(u128::from(q[0]) | (u128::from(q[1]) << 64))
    }
}

#[inline]
const fn fits_decimal(mut mag: u128, mut scale: u32) -> bool {
    if mag <= MAX_DECIMAL_MANTISSA && scale <= MAX_DECIMAL_SCALE {
        return true;
    }
    const LIMIT_1E8: u128 = MAX_DECIMAL_MANTISSA * 100_000_000;
    const LIMIT_1E4: u128 = MAX_DECIMAL_MANTISSA * 10_000;
    while (scale > MAX_DECIMAL_SCALE || mag > LIMIT_1E8) && scale >= 8 {
        if !mag.is_multiple_of(100_000_000) {
            return false;
        }
        mag /= 100_000_000;
        scale -= 8;
    }
    while (scale > MAX_DECIMAL_SCALE || mag > LIMIT_1E4) && scale >= 4 {
        if !mag.is_multiple_of(10_000) {
            return false;
        }
        mag /= 10_000;
        scale -= 4;
    }
    while scale > MAX_DECIMAL_SCALE || mag > MAX_DECIMAL_MANTISSA {
        if scale == 0 || !mag.is_multiple_of(10) {
            return false;
        }
        mag /= 10;
        scale -= 1;
    }
    true
}

#[derive(Debug, Clone, Copy)]
struct CompiledOracleTier {
    floor_quanta: u128,
    im_rate_scaled: u128,
    mm_rate_scaled: u128,
}

fn compile_oracle_tiers(
    tiers: &[MarginTier],
    cash_dp: u32,
) -> Result<(Vec<CompiledOracleTier>, u128, u128, u128), RiskError> {
    let mut max_floor_scale = cash_dp;
    let mut max_rate_scale = 0_u32;
    for t in tiers {
        if t.floor.is_sign_negative()
            || t.initial_rate.is_sign_negative()
            || t.maintenance_rate.is_sign_negative()
        {
            return Err(RiskError::MarginOracle(
                "negative tier floor or rate is not supported".to_string(),
            ));
        }
        max_floor_scale = max_floor_scale.max(t.floor.scale());
        max_rate_scale = max_rate_scale.max(t.initial_rate.scale().max(t.maintenance_rate.scale()));
    }

    let extra_floor_scale = max_floor_scale - cash_dp;
    let extra_floor_pow = 10_u128
        .checked_pow(extra_floor_scale)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let rate_scale_den = 10_u128
        .checked_pow(max_rate_scale)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let _den_scale = rate_scale_den
        .checked_mul(extra_floor_pow)
        .ok_or(RiskError::ArithmeticOverflow)?;

    let mut compiled = Vec::with_capacity(tiers.len());
    let mut prev_floor = 0_u128;
    let mut max_rate_scaled = 0_u128;
    for (idx, tier) in tiers.iter().enumerate() {
        let f_pow = 10_u128
            .checked_pow(max_floor_scale - tier.floor.scale())
            .ok_or(RiskError::ArithmeticOverflow)?;
        let floor_quanta = tier
            .floor
            .mantissa()
            .unsigned_abs()
            .checked_mul(f_pow)
            .ok_or(RiskError::ArithmeticOverflow)?;
        if idx > 0 && floor_quanta < prev_floor {
            return Err(RiskError::MarginOracle(
                "tier floors must be non-decreasing".to_string(),
            ));
        }
        prev_floor = floor_quanta;

        let im_r_pow = 10_u128
            .checked_pow(max_rate_scale - tier.initial_rate.scale())
            .ok_or(RiskError::ArithmeticOverflow)?;
        let im_rate_scaled = tier
            .initial_rate
            .mantissa()
            .unsigned_abs()
            .checked_mul(im_r_pow)
            .ok_or(RiskError::ArithmeticOverflow)?;

        let mm_r_pow = 10_u128
            .checked_pow(max_rate_scale - tier.maintenance_rate.scale())
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mm_rate_scaled = tier
            .maintenance_rate
            .mantissa()
            .unsigned_abs()
            .checked_mul(mm_r_pow)
            .ok_or(RiskError::ArithmeticOverflow)?;

        max_rate_scaled = max_rate_scaled.max(im_rate_scaled).max(mm_rate_scaled);
        compiled.push(CompiledOracleTier {
            floor_quanta,
            im_rate_scaled,
            mm_rate_scaled,
        });
    }

    Ok((compiled, rate_scale_den, extra_floor_pow, max_rate_scaled))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_compiled_u128(
    tiers: &[CompiledOracleTier],
    raw_num: u128,
    contract_den: u128,
    den_scale: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<Option<(i128, i128)>, RiskError> {
    if tiers.is_empty() {
        return Ok(Some((0, 0)));
    }
    let Some(common_den) = contract_den
        .checked_mul(den_scale)
        .and_then(|v| v.checked_mul(cash_quantum))
    else {
        return Ok(None);
    };

    let mut sum_im_num = 0_u128;
    let mut sum_mm_num = 0_u128;

    if contract_den == 1 {
        if tiers.len() == 1 && tiers[0].floor_quanta == 0 {
            let Some(im_term) = raw_num.checked_mul(tiers[0].im_rate_scaled) else {
                return Ok(None);
            };
            sum_im_num = im_term;
            if compute_mm {
                let Some(mm_term) = raw_num.checked_mul(tiers[0].mm_rate_scaled) else {
                    return Ok(None);
                };
                sum_mm_num = mm_term;
            }
        } else {
            for (idx, tier) in tiers.iter().enumerate() {
                if raw_num <= tier.floor_quanta {
                    break;
                }
                let slice_num = match tiers.get(idx + 1) {
                    Some(next) if raw_num >= next.floor_quanta => {
                        next.floor_quanta - tier.floor_quanta
                    }
                    _ => raw_num - tier.floor_quanta,
                };
                let Some(im_term) = slice_num.checked_mul(tier.im_rate_scaled) else {
                    return Ok(None);
                };
                let Some(next_im) = sum_im_num.checked_add(im_term) else {
                    return Ok(None);
                };
                sum_im_num = next_im;
                if compute_mm {
                    let Some(mm_term) = slice_num.checked_mul(tier.mm_rate_scaled) else {
                        return Ok(None);
                    };
                    let Some(next_mm) = sum_mm_num.checked_add(mm_term) else {
                        return Ok(None);
                    };
                    sum_mm_num = next_mm;
                }
            }
        }
    } else if tiers.len() == 1 && tiers[0].floor_quanta == 0 {
        let Some(im_term) = raw_num.checked_mul(tiers[0].im_rate_scaled) else {
            return Ok(None);
        };
        sum_im_num = im_term;
        if compute_mm {
            let Some(mm_term) = raw_num.checked_mul(tiers[0].mm_rate_scaled) else {
                return Ok(None);
            };
            sum_mm_num = mm_term;
        }
    } else {
        let Some(mut floor_scaled) = tiers[0].floor_quanta.checked_mul(contract_den) else {
            return Ok(None);
        };
        for (idx, tier) in tiers.iter().enumerate() {
            if raw_num <= floor_scaled {
                break;
            }
            let slice_num = if let Some(next) = tiers.get(idx + 1) {
                let Some(next_scaled) = next.floor_quanta.checked_mul(contract_den) else {
                    return Ok(None);
                };
                let slice = if raw_num >= next_scaled {
                    next_scaled - floor_scaled
                } else {
                    raw_num - floor_scaled
                };
                floor_scaled = next_scaled;
                slice
            } else {
                raw_num - floor_scaled
            };
            let Some(im_term) = slice_num.checked_mul(tier.im_rate_scaled) else {
                return Ok(None);
            };
            let Some(next_im) = sum_im_num.checked_add(im_term) else {
                return Ok(None);
            };
            sum_im_num = next_im;
            if compute_mm {
                let Some(mm_term) = slice_num.checked_mul(tier.mm_rate_scaled) else {
                    return Ok(None);
                };
                let Some(next_mm) = sum_mm_num.checked_add(mm_term) else {
                    return Ok(None);
                };
                sum_mm_num = next_mm;
            }
        }
    }

    let im_units = sum_im_num.div_ceil(common_den);
    let Some(im_quanta) = im_units.checked_mul(cash_quantum) else {
        return Ok(None);
    };
    let Ok(im_i128) = i128::try_from(im_quanta) else {
        return Ok(None);
    };
    if !fits_decimal(im_quanta, cash_dp) {
        return Err(RiskError::ArithmeticOverflow);
    }

    let mm_i128 = if compute_mm {
        let mm_units = sum_mm_num.div_ceil(common_den);
        let Some(mm_quanta) = mm_units.checked_mul(cash_quantum) else {
            return Ok(None);
        };
        let Ok(mm_val) = i128::try_from(mm_quanta) else {
            return Ok(None);
        };
        if !fits_decimal(mm_quanta, cash_dp) {
            return Err(RiskError::ArithmeticOverflow);
        }
        mm_val
    } else {
        0
    };

    Ok(Some((im_i128, mm_i128)))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn quantize_split_quanta(
    a_sum: u128,
    b_rem: u128,
    contract_den: u128,
    d_scale: u128,
    cash_dp: u32,
    cash_quantum: u128,
    rate_le_d_scale: bool,
) -> Result<i128, RiskError> {
    let q_a = a_sum / d_scale;
    let r_a = a_sum % d_scale;
    let extra = if r_a == 0 && b_rem == 0 {
        0_u128
    } else if contract_den == 1 {
        1_u128
    } else if rate_le_d_scale {
        if let (Some(d_den), Some(rem_num)) = (
            d_scale.checked_mul(contract_den),
            r_a.checked_mul(contract_den)
                .and_then(|v| v.checked_add(b_rem)),
        ) {
            if rem_num > d_den { 2 } else { 1 }
        } else {
            let d_den = U768::mul_u128(d_scale, contract_den);
            let rem_num = U768::mul_u128(r_a, contract_den)
                .checked_add(&U768::from_u128(b_rem))
                .ok_or(RiskError::ArithmeticOverflow)?;
            if rem_num > d_den { 2 } else { 1 }
        }
    } else {
        let d_den = U768::mul_u128(d_scale, contract_den);
        let rem_num = U768::mul_u128(r_a, contract_den)
            .checked_add(&U768::from_u128(b_rem))
            .ok_or(RiskError::ArithmeticOverflow)?;
        rem_num.div_ceil_to_u128(&d_den)?
    };
    let units = q_a
        .checked_add(extra)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let quanta = units
        .checked_mul(cash_quantum)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let val = i128::try_from(quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
    if !fits_decimal(quanta, cash_dp) {
        return Err(RiskError::ArithmeticOverflow);
    }
    Ok(val)
}

#[allow(clippy::too_many_arguments)]
fn eval_compiled_split(
    tiers: &[CompiledOracleTier],
    raw_num: u128,
    contract_den: u128,
    den_scale: u128,
    max_rate_scaled: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<Option<(i128, i128)>, RiskError> {
    if tiers.is_empty() {
        return Ok(Some((0, 0)));
    }
    let Some(d_scale) = den_scale.checked_mul(cash_quantum) else {
        return Ok(None);
    };

    let q_n = raw_num / contract_den;
    let r_n = raw_num % contract_den;

    let mut a_im = 0_u128;
    let mut b_im = 0_u128;
    let mut a_mm = 0_u128;
    let mut b_mm = 0_u128;

    for (idx, tier) in tiers.iter().enumerate() {
        if q_n < tier.floor_quanta || (q_n == tier.floor_quanta && r_n == 0) {
            break;
        }
        let upper = tiers
            .get(idx + 1)
            .map_or(u128::MAX, |next| next.floor_quanta);
        let (slice_q, slice_r) = if q_n >= upper {
            (upper - tier.floor_quanta, 0)
        } else {
            (q_n - tier.floor_quanta, r_n)
        };

        let Some(im_q_term) = slice_q.checked_mul(tier.im_rate_scaled) else {
            return Ok(None);
        };
        let Some(next_a_im) = a_im.checked_add(im_q_term) else {
            return Ok(None);
        };
        a_im = next_a_im;
        if slice_r > 0 {
            let Some(im_r_term) = slice_r.checked_mul(tier.im_rate_scaled) else {
                return Ok(None);
            };
            b_im = im_r_term;
        }

        if compute_mm {
            let Some(mm_q_term) = slice_q.checked_mul(tier.mm_rate_scaled) else {
                return Ok(None);
            };
            let Some(next_a_mm) = a_mm.checked_add(mm_q_term) else {
                return Ok(None);
            };
            a_mm = next_a_mm;
            if slice_r > 0 {
                let Some(mm_r_term) = slice_r.checked_mul(tier.mm_rate_scaled) else {
                    return Ok(None);
                };
                b_mm = mm_r_term;
            }
        }
    }

    let rate_le_d_scale = max_rate_scaled <= d_scale;
    let im = quantize_split_quanta(
        a_im,
        b_im,
        contract_den,
        d_scale,
        cash_dp,
        cash_quantum,
        rate_le_d_scale,
    )?;
    let mm = if compute_mm {
        quantize_split_quanta(
            a_mm,
            b_mm,
            contract_den,
            d_scale,
            cash_dp,
            cash_quantum,
            rate_le_d_scale,
        )?
    } else {
        0
    };
    Ok(Some((im, mm)))
}

#[allow(clippy::too_many_arguments)]
fn eval_compiled_wide(
    tiers: &[CompiledOracleTier],
    lots_abs: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    extra_floor_pow: u128,
    den_scale: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<(i128, i128), RiskError> {
    if tiers.is_empty() {
        return Ok((0, 0));
    }
    let mut raw_num = U768::mul_u128(lots_abs, mark_ticks)
        .checked_mul_u128(lot_size)
        .and_then(|v| v.checked_mul_u128(contract_num))
        .ok_or(RiskError::ArithmeticOverflow)?;
    if extra_floor_pow != 1 {
        raw_num = raw_num
            .checked_mul_u128(extra_floor_pow)
            .ok_or(RiskError::ArithmeticOverflow)?;
    }

    let mut sum_im_num = U768::ZERO;
    let mut sum_mm_num = U768::ZERO;
    let mut floor_scaled = if tiers[0].floor_quanta == 0 {
        U768::ZERO
    } else {
        U768::mul_u128(tiers[0].floor_quanta, contract_den)
    };

    for (idx, tier) in tiers.iter().enumerate() {
        if raw_num <= floor_scaled {
            break;
        }
        let slice_num = if let Some(next) = tiers.get(idx + 1) {
            let next_scaled = U768::mul_u128(next.floor_quanta, contract_den);
            let slice = if raw_num >= next_scaled {
                next_scaled
                    .checked_sub(&floor_scaled)
                    .ok_or(RiskError::ArithmeticOverflow)?
            } else {
                raw_num
                    .checked_sub(&floor_scaled)
                    .ok_or(RiskError::ArithmeticOverflow)?
            };
            floor_scaled = next_scaled;
            slice
        } else {
            raw_num
                .checked_sub(&floor_scaled)
                .ok_or(RiskError::ArithmeticOverflow)?
        };

        let im_term = slice_num
            .checked_mul_u128(tier.im_rate_scaled)
            .ok_or(RiskError::ArithmeticOverflow)?;
        sum_im_num = sum_im_num
            .checked_add(&im_term)
            .ok_or(RiskError::ArithmeticOverflow)?;

        if compute_mm {
            let mm_term = slice_num
                .checked_mul_u128(tier.mm_rate_scaled)
                .ok_or(RiskError::ArithmeticOverflow)?;
            sum_mm_num = sum_mm_num
                .checked_add(&mm_term)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
    }

    let common_den = U768::mul_u128(contract_den, den_scale)
        .checked_mul_u128(cash_quantum)
        .ok_or(RiskError::ArithmeticOverflow)?;

    let im_units = sum_im_num.div_ceil_to_u128(&common_den)?;
    let im_quanta = im_units
        .checked_mul(cash_quantum)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let im_i128 = i128::try_from(im_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
    if !fits_decimal(im_quanta, cash_dp) {
        return Err(RiskError::ArithmeticOverflow);
    }

    let mm_i128 = if compute_mm {
        let mm_units = sum_mm_num.div_ceil_to_u128(&common_den)?;
        let mm_quanta = mm_units
            .checked_mul(cash_quantum)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mm_val = i128::try_from(mm_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
        if !fits_decimal(mm_quanta, cash_dp) {
            return Err(RiskError::ArithmeticOverflow);
        }
        mm_val
    } else {
        0
    };

    Ok((im_i128, mm_i128))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_compiled_tiered(
    tiers: &[CompiledOracleTier],
    lots_abs: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    extra_floor_pow: u128,
    rate_scale_den: u128,
    max_rate_scaled: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<(i128, i128), RiskError> {
    let den_scale = if extra_floor_pow == 1 {
        rate_scale_den
    } else {
        rate_scale_den * extra_floor_pow
    };
    if let Some(raw_num_quanta) = lots_abs
        .checked_mul(mark_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        && let Some(raw_num) = if extra_floor_pow == 1 {
            Some(raw_num_quanta)
        } else {
            raw_num_quanta.checked_mul(extra_floor_pow)
        }
    {
        if let Some(res) = eval_compiled_u128(
            tiers,
            raw_num,
            contract_den,
            den_scale,
            cash_dp,
            cash_quantum,
            compute_mm,
        )? {
            return Ok(res);
        }
        if let Some(res) = eval_compiled_split(
            tiers,
            raw_num,
            contract_den,
            den_scale,
            max_rate_scaled,
            cash_dp,
            cash_quantum,
            compute_mm,
        )? {
            return Ok(res);
        }
    }

    eval_compiled_wide(
        tiers,
        lots_abs,
        mark_ticks,
        lot_size,
        contract_num,
        contract_den,
        extra_floor_pow,
        den_scale,
        cash_dp,
        cash_quantum,
        compute_mm,
    )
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

#[derive(Debug, Clone, Copy)]
struct OracleSlotEntry {
    generation: u64,
    key: u64,
    slot: usize,
}

#[derive(Debug, Clone)]
struct OracleSlotMap {
    entries: Vec<OracleSlotEntry>,
    len: usize,
    generation: u64,
}

impl OracleSlotMap {
    fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![
                OracleSlotEntry {
                    generation: 0,
                    key: 0,
                    slot: 0,
                };
                cap
            ],
            len: 0,
            generation: 1,
        }
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.len = 0;
            self.generation = self.generation.wrapping_add(1);
            if self.generation == 0 {
                self.entries.fill(OracleSlotEntry {
                    generation: 0,
                    key: 0,
                    slot: 0,
                });
                self.generation = 1;
            }
        }
    }

    #[inline]
    fn get(&self, key: u64) -> Option<usize> {
        let mask = self.entries.len() - 1;
        let gen_stamp = self.generation;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            let entry = self.entries[idx];
            if entry.generation != gen_stamp {
                return None;
            }
            if entry.key == key {
                return Some(entry.slot);
            }
            idx = (idx + 1) & mask;
        }
    }

    #[cold]
    fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        let mask = new_cap - 1;
        let gen_stamp = self.generation;
        let mut new_entries = vec![
            OracleSlotEntry {
                generation: 0,
                key: 0,
                slot: 0,
            };
            new_cap
        ];
        for entry in &self.entries {
            if entry.generation != gen_stamp {
                continue;
            }
            let mut idx = (splitmix64(entry.key) as usize) & mask;
            while new_entries[idx].generation == gen_stamp {
                idx = (idx + 1) & mask;
            }
            new_entries[idx] = *entry;
        }
        self.entries = new_entries;
    }

    #[inline]
    fn insert(&mut self, key: u64, slot: usize) {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let gen_stamp = self.generation;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            let entry = &mut self.entries[idx];
            if entry.generation != gen_stamp {
                *entry = OracleSlotEntry {
                    generation: gen_stamp,
                    key,
                    slot,
                };
                self.len += 1;
                return;
            }
            if entry.key == key {
                entry.slot = slot;
                return;
            }
            idx = (idx + 1) & mask;
        }
    }
}

#[derive(Debug)]
struct OracleScratch {
    lines: Vec<LineSpec>,
    slot_map: OracleSlotMap,
}

impl OracleScratch {
    fn new() -> Self {
        Self {
            lines: Vec::with_capacity(PREALLOC_INST_IDS),
            slot_map: OracleSlotMap::with_capacity(PREALLOC_INST_IDS),
        }
    }
}

#[derive(Clone, Copy)]
struct LineSpec {
    instrument_id: InstrumentId,
    kind: InstrumentKind,
    q: i64,
    mark: u128,
    has_pos: bool,
    lot_size: u128,
    num: u128,
    den: u128,
    buys: u64,
    sells: u64,
    loss_sum: i128,
    raw_cash_net: i128,
}

impl core::fmt::Debug for LineSpec {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LineSpec")
            .field("instrument_id", &self.instrument_id)
            .field("q", &self.q)
            .finish()
    }
}

/// Authoritative [`MarginOracle`] backed by `margin-rs 0.3` [`TieredLinearIm`].
///
/// Enforces exact equivalence with [`IncrementalAccountCache`]
/// under matching [`FillSubsetSemantics`] (**I5**).
#[derive(Debug)]
pub struct MarginRsOracle {
    rule: TieredLinearIm,
    compiled_tiers: Vec<CompiledOracleTier>,
    rate_scale_den: u128,
    extra_floor_pow: u128,
    max_rate_scaled: u128,
    cash_dp: u32,
    cash_quantum: u128,
    semantics: FillSubsetSemantics,
    scratch: Mutex<OracleScratch>,
}

impl Clone for MarginRsOracle {
    fn clone(&self) -> Self {
        Self {
            rule: self.rule.clone(),
            compiled_tiers: self.compiled_tiers.clone(),
            rate_scale_den: self.rate_scale_den,
            extra_floor_pow: self.extra_floor_pow,
            max_rate_scaled: self.max_rate_scaled,
            cash_dp: self.cash_dp,
            cash_quantum: self.cash_quantum,
            semantics: self.semantics,
            scratch: Mutex::new(OracleScratch::new()),
        }
    }
}

impl MarginRsOracle {
    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings
    /// with `cash_quantum = 1`.
    ///
    /// # Errors
    /// Returns [`RiskError`] if `cash_dp > 28`, tier conversions overflow `Decimal`, or
    /// `margin-rs` rejects tier rates or scale.
    pub fn new(
        tiers: &[LinearMarginTier],
        cash_dp: u32,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        Self::new_with_quantum(tiers, cash_dp, 1, semantics)
    }

    /// Builds a [`MarginRsOracle`] wrapping [`TieredLinearIm`] from integer tier settings
    /// and explicit `cash_quantum >= 1`.
    ///
    /// # Errors
    /// Returns [`RiskError`] if `cash_quantum == 0`, `cash_dp > 28`, tier conversions overflow
    /// `Decimal`, or `margin-rs` rejects tier rates or scale.
    pub fn new_with_quantum(
        tiers: impl AsRef<[LinearMarginTier]>,
        cash_dp: u32,
        cash_quantum: u128,
        semantics: FillSubsetSemantics,
    ) -> Result<Self, RiskError> {
        if cash_quantum == 0 {
            return Err(RiskError::InvalidConfig(
                "MarginRsOracle cash_quantum must be >= 1",
            ));
        }
        if cash_dp > MAX_DECIMAL_SCALE {
            return Err(RiskError::InvalidConfig(
                "MarginRsOracle cash_dp must be <= 28",
            ));
        }
        let currency = MrAsset::new("USDC").map_err(|e| RiskError::MarginOracle(e.to_string()))?;

        let tier_slice = tiers.as_ref();
        let mut mr_tiers = Vec::with_capacity(tier_slice.len());
        for t in tier_slice {
            let floor_i128 =
                i128::try_from(t.floor_notional).map_err(|_| RiskError::ArithmeticOverflow)?;
            let floor = Decimal::try_from_i128_with_scale(floor_i128, cash_dp)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let initial_rate = Decimal::try_from_i128_with_scale(i128::from(t.im_bps), 4)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            let maintenance_rate = Decimal::try_from_i128_with_scale(i128::from(t.mm_bps), 4)
                .map_err(|_| RiskError::ArithmeticOverflow)?;
            mr_tiers.push(MarginTier {
                floor,
                initial_rate,
                maintenance_rate,
            });
        }

        let rule = TieredLinearIm::new(
            RuleId::new("risk-rs-linear", 1),
            currency,
            cash_dp,
            mr_tiers,
        )
        .map_err(|e| RiskError::MarginOracle(e.to_string()))?;
        let (compiled_tiers, rate_scale_den, extra_floor_pow, max_rate_scaled) =
            compile_oracle_tiers(rule.tiers(), cash_dp)?;

        Ok(Self {
            rule,
            compiled_tiers,
            rate_scale_den,
            extra_floor_pow,
            max_rate_scaled,
            cash_dp,
            cash_quantum,
            semantics,
            scratch: Mutex::new(OracleScratch::new()),
        })
    }

    /// Configured cash quantum grid unit for this oracle.
    #[must_use]
    pub const fn cash_quantum(&self) -> u128 {
        self.cash_quantum
    }

    #[inline]
    fn eval_line_margin(
        &self,
        lots: i128,
        spec: &LineSpec,
        compute_mm: bool,
    ) -> Result<(i128, i128), RiskError> {
        if spec.lot_size == 0 || spec.num == 0 || spec.den == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, and contract_den must be positive",
            ));
        }
        if lots == 0 || spec.mark == 0 {
            return Ok((0, 0));
        }
        let lots_abs = lots.unsigned_abs();
        if lots_abs > MAX_DECIMAL_MANTISSA || spec.mark > MAX_DECIMAL_MANTISSA {
            return Err(RiskError::ArithmeticOverflow);
        }
        eval_compiled_tiered(
            &self.compiled_tiers,
            lots_abs,
            spec.mark,
            spec.lot_size,
            spec.num,
            spec.den,
            self.extra_floor_pow,
            self.rate_scale_den,
            self.max_rate_scaled,
            self.cash_dp,
            self.cash_quantum,
            compute_mm,
        )
    }
}

impl MarginOracle for MarginRsOracle {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        self.semantics
    }

    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        if self.semantics == FillSubsetSemantics::AllOrdersFilled
            && query.fee_treatment == FeeTreatment::RestingFeesIncluded
        {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is forbidden; AllOrdersFilled requires FeeTreatment::Adr0014",
            ));
        }

        let mut scratch = self
            .scratch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        scratch.lines.clear();
        scratch.slot_map.clear();
        let use_linear_lookup = query.positions.len() <= 16 && query.resting_orders.len() <= 16;

        for pos in query.positions {
            if pos.lot_size == 0
                || pos.contract_num == 0
                || pos.contract_den == 0
                || pos.tick_size == 0
                || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "position requires positive multipliers, tick_size, and non-option mark",
                ));
            }
            let spec = LineSpec {
                instrument_id: pos.instrument_id,
                kind: pos.kind,
                q: pos.position_lots,
                mark: pos.mark_price_ticks,
                has_pos: true,
                lot_size: pos.lot_size,
                num: pos.contract_num,
                den: pos.contract_den,
                buys: 0,
                sells: 0,
                loss_sum: 0,
                raw_cash_net: 0,
            };
            if use_linear_lookup {
                if let Some(existing) = scratch
                    .lines
                    .iter_mut()
                    .find(|l| l.instrument_id == pos.instrument_id)
                {
                    *existing = spec;
                } else {
                    scratch.lines.push(spec);
                }
            } else if let Some(slot) = scratch.slot_map.get(pos.instrument_id.0) {
                scratch.lines[slot] = spec;
            } else {
                let slot = scratch.lines.len();
                scratch.lines.push(spec);
                scratch.slot_map.insert(pos.instrument_id.0, slot);
            }
        }

        for ord in query.resting_orders {
            if ord.lot_size == 0
                || ord.contract_num == 0
                || ord.contract_den == 0
                || ord.tick_size == 0
                || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "resting order requires positive multipliers, tick_size, and non-option mark",
                ));
            }
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                continue;
            }
            let slot = if use_linear_lookup {
                if let Some(pos) = scratch
                    .lines
                    .iter()
                    .position(|l| l.instrument_id == ord.instrument_id)
                {
                    pos
                } else {
                    scratch.lines.push(LineSpec {
                        instrument_id: ord.instrument_id,
                        kind: ord.kind,
                        q: 0,
                        mark: ord.mark_price_ticks,
                        has_pos: false,
                        lot_size: ord.lot_size,
                        num: ord.contract_num,
                        den: ord.contract_den,
                        buys: 0,
                        sells: 0,
                        loss_sum: 0,
                        raw_cash_net: 0,
                    });
                    scratch.lines.len() - 1
                }
            } else if let Some(slot) = scratch.slot_map.get(ord.instrument_id.0) {
                slot
            } else {
                let slot = scratch.lines.len();
                scratch.lines.push(LineSpec {
                    instrument_id: ord.instrument_id,
                    kind: ord.kind,
                    q: 0,
                    mark: ord.mark_price_ticks,
                    has_pos: false,
                    lot_size: ord.lot_size,
                    num: ord.contract_num,
                    den: ord.contract_den,
                    buys: 0,
                    sells: 0,
                    loss_sum: 0,
                    raw_cash_net: 0,
                });
                scratch.slot_map.insert(ord.instrument_id.0, slot);
                slot
            };

            let entry = &mut scratch.lines[slot];
            if !entry.has_pos && ord.mark_price_ticks > entry.mark {
                entry.mark = ord.mark_price_ticks;
            }
            match ord.side {
                Side::Buy => {
                    entry.buys = entry
                        .buys
                        .checked_add(ord.qty_lots)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    entry.sells = entry
                        .sells
                        .checked_add(ord.qty_lots)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
            let add_loss = match query.fee_treatment {
                FeeTreatment::RestingFeesIncluded => ord.frag_loss_quanta,
                FeeTreatment::Adr0014 => ord.raw_loss_quanta.max(0),
            };
            entry.loss_sum = entry
                .loss_sum
                .checked_add(add_loss)
                .ok_or(RiskError::ArithmeticOverflow)?;

            if self.semantics == FillSubsetSemantics::AllOrdersFilled {
                let cash_move = IncrementalAccountCache::order_cash_signed_cq(
                    self.cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?;
                entry.raw_cash_net = entry
                    .raw_cash_net
                    .checked_add(cash_move)
                    .ok_or(RiskError::ArithmeticOverflow)?;
            }
        }

        if scratch.lines.is_empty() {
            return Ok(MarginResult::default());
        }

        let mut im_pos_only = 0_i128;
        let mut mm_total = 0_i128;
        let mut required_with_orders = 0_i128;

        for spec in &scratch.lines {
            if spec.kind == InstrumentKind::Spot {
                continue;
            }
            let (im_q, mm_q) = self.eval_line_margin(i128::from(spec.q), spec, true)?;
            im_pos_only = im_pos_only
                .checked_add(im_q)
                .ok_or(RiskError::ArithmeticOverflow)?;
            mm_total = mm_total
                .checked_add(mm_q)
                .ok_or(RiskError::ArithmeticOverflow)?;

            let line_req = match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let im_b = if spec.buys == 0 {
                        im_q
                    } else {
                        self.eval_line_margin(
                            i128::from(spec.q) + i128::from(spec.buys),
                            spec,
                            false,
                        )?
                        .0
                    };
                    let im_s = if spec.sells == 0 {
                        im_q
                    } else {
                        self.eval_line_margin(
                            i128::from(spec.q) - i128::from(spec.sells),
                            spec,
                            false,
                        )?
                        .0
                    };
                    let worst_im = im_q.max(im_b).max(im_s);
                    worst_im
                        .checked_add(spec.loss_sum)
                        .ok_or(RiskError::ArithmeticOverflow)?
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let q = i128::from(spec.q);
                    let net_lots = q + i128::from(spec.buys) - i128::from(spec.sells);
                    let im_net = if spec.buys == 0 && spec.sells == 0 {
                        im_q
                    } else {
                        self.eval_line_margin(net_lots, spec, false)?.0
                    };
                    let value_old = IncrementalAccountCache::signed_value_cq(
                        self.cash_quantum,
                        q,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let value_new = IncrementalAccountCache::signed_value_cq(
                        self.cash_quantum,
                        net_lots,
                        spec.mark,
                        spec.lot_size,
                        spec.num,
                        spec.den,
                    )?;
                    let dv = spec
                        .raw_cash_net
                        .checked_add(value_new)
                        .and_then(|v| v.checked_sub(value_old))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    im_net
                        .checked_sub(dv)
                        .ok_or(RiskError::ArithmeticOverflow)?
                }
            };
            required_with_orders = required_with_orders
                .checked_add(line_req)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }

        Ok(MarginResult {
            initial_margin_positions_only: im_pos_only,
            maintenance_margin: mm_total,
            required_with_orders,
        })
    }
}
