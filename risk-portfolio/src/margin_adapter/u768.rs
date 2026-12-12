//! Fixed-width 768-bit unsigned integer arithmetic with Knuth Algorithm D division
//! and Decimal precision boundary helpers.

use risk_core::RiskError;

pub(super) const MAX_DECIMAL_SCALE: u32 = 28;
pub(super) const MAX_DECIMAL_MANTISSA: u128 = (1_u128 << 96) - 1;
const U768_LIMBS: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct U768(pub(super) [u64; U768_LIMBS]);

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
    pub(super) const ZERO: Self = Self([0; U768_LIMBS]);

    #[inline]
    pub(super) const fn from_u128(value: u128) -> Self {
        let mut limbs = [0_u64; U768_LIMBS];
        limbs[0] = (value & (u64::MAX as u128)) as u64;
        limbs[1] = (value >> 64) as u64;
        Self(limbs)
    }

    #[inline]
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

        let mut limbs = [0_u64; U768_LIMBS];
        limbs[0] = l0;
        limbs[1] = l1;
        limbs[2] = l2;
        limbs[3] = l3;
        Self(limbs)
    }

    #[inline]
    pub(super) fn is_zero(&self) -> bool {
        self.0 == [0; U768_LIMBS]
    }

    #[inline]
    pub(super) fn active_limbs(&self) -> usize {
        let mut n = U768_LIMBS;
        while n > 0 && self.0[n - 1] == 0 {
            n -= 1;
        }
        n
    }

    pub(super) fn checked_add(&self, other: &Self) -> Option<Self> {
        let mut out = [0_u64; U768_LIMBS];
        let mut carry = 0_u128;
        for i in 0..U768_LIMBS {
            let sum = u128::from(self.0[i]) + u128::from(other.0[i]) + carry;
            out[i] = (sum & (u64::MAX as u128)) as u64;
            carry = sum >> 64;
        }
        (carry == 0).then_some(Self(out))
    }

    pub(super) fn checked_sub(&self, other: &Self) -> Option<Self> {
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

    pub(super) fn checked_mul_u128(&self, rhs: u128) -> Option<Self> {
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
    pub(super) fn div_ceil_to_u128(&self, den: &Self) -> Result<u128, RiskError> {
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
pub(super) const fn fits_decimal(mut mag: u128, mut scale: u32) -> bool {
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
