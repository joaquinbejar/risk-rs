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
    fn is_zero(&self) -> bool {
        self.0.iter().all(|&l| l == 0)
    }

    #[inline]
    fn to_u128(self) -> Option<u128> {
        let [low, high, rest @ ..] = self.0;
        if rest.iter().any(|&l| l != 0) {
            return None;
        }
        Some(u128::from(low) | (u128::from(high) << 64))
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        let mut out = [0_u64; U768_LIMBS];
        let mut carry = 0_u128;
        for i in 0..U768_LIMBS {
            let sum = u128::from(self.0[i]) + u128::from(other.0[i]) + carry;
            out[i] = (sum & (u64::MAX as u128)) as u64;
            carry = sum >> 64;
        }
        (carry == 0).then_some(Self(out))
    }

    fn checked_sub(self, other: Self) -> Option<Self> {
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

    fn checked_mul(self, other: Self) -> Option<Self> {
        let mut wide = [0_u64; 2 * U768_LIMBS];
        for (i, a) in self.0.into_iter().enumerate() {
            if a == 0 {
                continue;
            }
            let mut carry = 0_u128;
            for (j, b) in other.0.into_iter().enumerate() {
                let cur = u128::from(a) * u128::from(b) + u128::from(wide[i + j]) + carry;
                wide[i + j] = (cur & (u64::MAX as u128)) as u64;
                carry = cur >> 64;
            }
            let mut k = i + U768_LIMBS;
            while carry != 0 {
                if k >= wide.len() {
                    return None;
                }
                let cur = u128::from(wide[k]) + carry;
                wide[k] = (cur & (u64::MAX as u128)) as u64;
                carry = cur >> 64;
                k += 1;
            }
        }
        if wide[U768_LIMBS..].iter().any(|&l| l != 0) {
            return None;
        }
        let mut out = [0_u64; U768_LIMBS];
        out.copy_from_slice(&wide[..U768_LIMBS]);
        Some(Self(out))
    }

    fn pow10(mut exp: u32) -> Option<Self> {
        let mut base = Self::from_u128(10);
        let mut acc = Self::from_u128(1);
        while exp > 0 {
            if exp & 1 == 1 {
                acc = acc.checked_mul(base)?;
            }
            exp >>= 1;
            if exp > 0 {
                base = base.checked_mul(base)?;
            }
        }
        Some(acc)
    }

    fn bit_length(&self) -> usize {
        for (i, &limb) in self.0.iter().enumerate().rev() {
            if limb != 0 {
                return i * 64 + (64 - limb.leading_zeros() as usize);
            }
        }
        0
    }

    #[inline]
    fn bit(&self, index: usize) -> bool {
        ((self.0[index / 64] >> (index % 64)) & 1) == 1
    }

    #[inline]
    fn set_bit(&mut self, index: usize) {
        self.0[index / 64] |= 1_u64 << (index % 64);
    }

    fn shl1(self) -> Self {
        let mut out = [0_u64; U768_LIMBS];
        let mut carry = 0_u64;
        for (dst, src) in out.iter_mut().zip(self.0) {
            *dst = (src << 1) | carry;
            carry = src >> 63;
        }
        Self(out)
    }

    fn div_rem(self, divisor: Self) -> Option<(Self, Self)> {
        if divisor.is_zero() {
            return None;
        }
        let mut quotient = Self::ZERO;
        let mut remainder = Self::ZERO;
        for index in (0..self.bit_length()).rev() {
            remainder = remainder.shl1();
            if self.bit(index) {
                remainder.0[0] |= 1;
            }
            if remainder >= divisor {
                remainder = remainder.checked_sub(divisor)?;
                quotient.set_bit(index);
            }
        }
        Some((quotient, remainder))
    }
}

#[inline]
fn u128_to_decimal(mut mag: u128, mut scale: u32) -> Option<Decimal> {
    if mag == 0 {
        return Some(Decimal::ZERO);
    }
    while scale > MAX_DECIMAL_SCALE || mag > MAX_DECIMAL_MANTISSA {
        if scale == 0 || mag % 10 != 0 {
            return None;
        }
        mag /= 10;
        scale -= 1;
    }
    let lo = (mag & 0xFFFF_FFFF) as u32;
    let mid = ((mag >> 32) & 0xFFFF_FFFF) as u32;
    let hi = ((mag >> 64) & 0xFFFF_FFFF) as u32;
    Some(Decimal::from_parts(lo, mid, hi, false, scale))
}

#[allow(clippy::too_many_arguments)]
fn eval_rational_tiered_u128(
    tiers: &[MarginTier],
    lots_abs: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<Option<(i128, i128)>, RiskError> {
    let Some(raw_num_quanta) = lots_abs
        .checked_mul(mark_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
    else {
        return Ok(None);
    };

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
    let Some(extra_pow) = 10_u128.checked_pow(extra_floor_scale) else {
        return Ok(None);
    };
    let Some(raw_num) = raw_num_quanta.checked_mul(extra_pow) else {
        return Ok(None);
    };

    let mut sum_im_num = 0_u128;
    let mut sum_mm_num = 0_u128;
    for (idx, tier) in tiers.iter().enumerate() {
        let Some(f_pow) = 10_u128.checked_pow(max_floor_scale - tier.floor.scale()) else {
            return Ok(None);
        };
        let Some(f_quanta) = tier.floor.mantissa().unsigned_abs().checked_mul(f_pow) else {
            return Ok(None);
        };
        let Some(f_scaled) = f_quanta.checked_mul(contract_den) else {
            return Ok(None);
        };
        if raw_num <= f_scaled {
            break;
        }
        let slice_num = if let Some(next) = tiers.get(idx + 1) {
            let Some(nf_pow) = 10_u128.checked_pow(max_floor_scale - next.floor.scale()) else {
                return Ok(None);
            };
            let Some(nf_quanta) = next.floor.mantissa().unsigned_abs().checked_mul(nf_pow) else {
                return Ok(None);
            };
            let Some(nf_scaled) = nf_quanta.checked_mul(contract_den) else {
                return Ok(None);
            };
            if nf_scaled < f_scaled {
                return Err(RiskError::MarginOracle(
                    "tier floors must be non-decreasing".to_string(),
                ));
            }
            if raw_num >= nf_scaled {
                nf_scaled - f_scaled
            } else {
                raw_num - f_scaled
            }
        } else {
            raw_num - f_scaled
        };

        let Some(im_r_pow) = 10_u128.checked_pow(max_rate_scale - tier.initial_rate.scale()) else {
            return Ok(None);
        };
        let Some(im_r) = tier
            .initial_rate
            .mantissa()
            .unsigned_abs()
            .checked_mul(im_r_pow)
        else {
            return Ok(None);
        };
        let Some(im_term) = slice_num.checked_mul(im_r) else {
            return Ok(None);
        };
        let Some(next_im) = sum_im_num.checked_add(im_term) else {
            return Ok(None);
        };
        sum_im_num = next_im;

        if compute_mm {
            let Some(mm_r_pow) =
                10_u128.checked_pow(max_rate_scale - tier.maintenance_rate.scale())
            else {
                return Ok(None);
            };
            let Some(mm_r) = tier
                .maintenance_rate
                .mantissa()
                .unsigned_abs()
                .checked_mul(mm_r_pow)
            else {
                return Ok(None);
            };
            let Some(mm_term) = slice_num.checked_mul(mm_r) else {
                return Ok(None);
            };
            let Some(next_mm) = sum_mm_num.checked_add(mm_term) else {
                return Ok(None);
            };
            sum_mm_num = next_mm;
        }
    }

    let Some(den_exp) = max_rate_scale.checked_add(extra_floor_scale) else {
        return Ok(None);
    };
    let Some(rate_scale_pow) = 10_u128.checked_pow(den_exp) else {
        return Ok(None);
    };
    let Some(common_den) = contract_den
        .checked_mul(rate_scale_pow)
        .and_then(|v| v.checked_mul(cash_quantum))
    else {
        return Ok(None);
    };

    let im_units = sum_im_num.div_ceil(common_den);
    let Some(im_quanta) = im_units.checked_mul(cash_quantum) else {
        return Ok(None);
    };
    let Ok(im_i128) = i128::try_from(im_quanta) else {
        return Ok(None);
    };
    if u128_to_decimal(im_quanta, cash_dp).is_none() {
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
        if u128_to_decimal(mm_quanta, cash_dp).is_none() {
            return Err(RiskError::ArithmeticOverflow);
        }
        mm_val
    } else {
        0
    };

    Ok(Some((im_i128, mm_i128)))
}

#[allow(clippy::too_many_arguments)]
fn eval_rational_tiered_wide(
    tiers: &[MarginTier],
    lots_abs: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<(i128, i128), RiskError> {
    let raw_num_quanta = U768::from_u128(lots_abs)
        .checked_mul(U768::from_u128(mark_ticks))
        .and_then(|v| v.checked_mul(U768::from_u128(lot_size)))
        .and_then(|v| v.checked_mul(U768::from_u128(contract_num)))
        .ok_or(RiskError::ArithmeticOverflow)?;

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
    let extra_pow = U768::pow10(extra_floor_scale).ok_or(RiskError::ArithmeticOverflow)?;
    let raw_num = raw_num_quanta
        .checked_mul(extra_pow)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let den_u768 = U768::from_u128(contract_den);

    let mut sum_im_num = U768::ZERO;
    let mut sum_mm_num = U768::ZERO;
    for (idx, tier) in tiers.iter().enumerate() {
        let f_pow = U768::pow10(max_floor_scale - tier.floor.scale())
            .ok_or(RiskError::ArithmeticOverflow)?;
        let f_scaled = U768::from_u128(tier.floor.mantissa().unsigned_abs())
            .checked_mul(f_pow)
            .and_then(|v| v.checked_mul(den_u768))
            .ok_or(RiskError::ArithmeticOverflow)?;
        if raw_num <= f_scaled {
            break;
        }
        let slice_num = if let Some(next) = tiers.get(idx + 1) {
            let nf_pow = U768::pow10(max_floor_scale - next.floor.scale())
                .ok_or(RiskError::ArithmeticOverflow)?;
            let nf_scaled = U768::from_u128(next.floor.mantissa().unsigned_abs())
                .checked_mul(nf_pow)
                .and_then(|v| v.checked_mul(den_u768))
                .ok_or(RiskError::ArithmeticOverflow)?;
            if nf_scaled < f_scaled {
                return Err(RiskError::MarginOracle(
                    "tier floors must be non-decreasing".to_string(),
                ));
            }
            if raw_num >= nf_scaled {
                nf_scaled
                    .checked_sub(f_scaled)
                    .ok_or(RiskError::ArithmeticOverflow)?
            } else {
                raw_num
                    .checked_sub(f_scaled)
                    .ok_or(RiskError::ArithmeticOverflow)?
            }
        } else {
            raw_num
                .checked_sub(f_scaled)
                .ok_or(RiskError::ArithmeticOverflow)?
        };

        let im_r_pow = U768::pow10(max_rate_scale - tier.initial_rate.scale())
            .ok_or(RiskError::ArithmeticOverflow)?;
        let im_r = U768::from_u128(tier.initial_rate.mantissa().unsigned_abs())
            .checked_mul(im_r_pow)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let im_term = slice_num
            .checked_mul(im_r)
            .ok_or(RiskError::ArithmeticOverflow)?;
        sum_im_num = sum_im_num
            .checked_add(im_term)
            .ok_or(RiskError::ArithmeticOverflow)?;

        if compute_mm {
            let mm_r_pow = U768::pow10(max_rate_scale - tier.maintenance_rate.scale())
                .ok_or(RiskError::ArithmeticOverflow)?;
            let mm_r = U768::from_u128(tier.maintenance_rate.mantissa().unsigned_abs())
                .checked_mul(mm_r_pow)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let mm_term = slice_num
                .checked_mul(mm_r)
                .ok_or(RiskError::ArithmeticOverflow)?;
            sum_mm_num = sum_mm_num
                .checked_add(mm_term)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
    }

    let den_exp = max_rate_scale
        .checked_add(extra_floor_scale)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let rate_scale_pow = U768::pow10(den_exp).ok_or(RiskError::ArithmeticOverflow)?;
    let cq_u768 = U768::from_u128(cash_quantum);
    let common_den = den_u768
        .checked_mul(rate_scale_pow)
        .and_then(|v| v.checked_mul(cq_u768))
        .ok_or(RiskError::ArithmeticOverflow)?;

    let (q_im, r_im) = sum_im_num
        .div_rem(common_den)
        .ok_or(RiskError::ArithmeticOverflow)?;
    let im_units = if r_im.is_zero() {
        q_im
    } else {
        q_im.checked_add(U768::from_u128(1))
            .ok_or(RiskError::ArithmeticOverflow)?
    };
    let im_quanta = im_units
        .checked_mul(cq_u768)
        .ok_or(RiskError::ArithmeticOverflow)?
        .to_u128()
        .ok_or(RiskError::ArithmeticOverflow)?;
    let im_i128 = i128::try_from(im_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
    if u128_to_decimal(im_quanta, cash_dp).is_none() {
        return Err(RiskError::ArithmeticOverflow);
    }

    let mm_i128 = if compute_mm {
        let (q_mm, r_mm) = sum_mm_num
            .div_rem(common_den)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mm_units = if r_mm.is_zero() {
            q_mm
        } else {
            q_mm.checked_add(U768::from_u128(1))
                .ok_or(RiskError::ArithmeticOverflow)?
        };
        let mm_quanta = mm_units
            .checked_mul(cq_u768)
            .ok_or(RiskError::ArithmeticOverflow)?
            .to_u128()
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mm_val = i128::try_from(mm_quanta).map_err(|_| RiskError::ArithmeticOverflow)?;
        if u128_to_decimal(mm_quanta, cash_dp).is_none() {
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
fn eval_rational_tiered(
    tiers: &[MarginTier],
    lots_abs: u128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    cash_dp: u32,
    cash_quantum: u128,
    compute_mm: bool,
) -> Result<(i128, i128), RiskError> {
    if let Some(res) = eval_rational_tiered_u128(
        tiers,
        lots_abs,
        mark_ticks,
        lot_size,
        contract_num,
        contract_den,
        cash_dp,
        cash_quantum,
        compute_mm,
    )? {
        return Ok(res);
    }
    eval_rational_tiered_wide(
        tiers,
        lots_abs,
        mark_ticks,
        lot_size,
        contract_num,
        contract_den,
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

#[derive(Debug, Clone)]
struct OracleSlotMap {
    entries: Vec<Option<(u64, usize)>>,
    len: usize,
}

impl OracleSlotMap {
    fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.entries.fill(None);
            self.len = 0;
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
    fn insert(&mut self, key: u64, slot: usize) {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match &mut self.entries[idx] {
                Some((k, val)) if *k == key => {
                    *val = slot;
                    return;
                }
                Some(_) => idx = (idx + 1) & mask,
                slot_ref @ None => {
                    *slot_ref = Some((key, slot));
                    self.len += 1;
                    return;
                }
            }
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
    cash_dp: u32,
    cash_quantum: u128,
    semantics: FillSubsetSemantics,
    scratch: Mutex<OracleScratch>,
}

impl Clone for MarginRsOracle {
    fn clone(&self) -> Self {
        Self {
            rule: self.rule.clone(),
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

        Ok(Self {
            rule,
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
        eval_rational_tiered(
            self.rule.tiers(),
            lots_abs,
            spec.mark,
            spec.lot_size,
            spec.num,
            spec.den,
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
