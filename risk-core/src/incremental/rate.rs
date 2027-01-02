//! Exact rational margin rates, leverages, and margin tiers.
//!
//! Rates are normalized fractions of two integers, so a rate such as `1/15` is stored exactly
//! instead of being rounded to a whole number of basis points.

use core::cmp::Ordering;

use super::tiers::{BPS_SCALE, LinearMarginTier};
use crate::types::RiskError;

/// Largest common denominator accepted for the rates of one
/// [`LinearTierTable`](crate::LinearTierTable).
///
/// The evaluation multiplies each notional slice (at most `2^128`) by a numerator that never
/// exceeds this bound (below `2^40`), so a sum over the tiers always fits the 256-bit path.
pub const MAX_COMMON_RATE_DENOMINATOR: u64 = 1_000_000_000_000;

const fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Margin rate as an exact fraction in `(0, 1]`, always in lowest terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawFraction"))]
pub struct MarginRate {
    num: u64,
    den: u64,
}

impl MarginRate {
    /// Builds the rate `num / den` and reduces it to lowest terms.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] unless `0 < num <= den`.
    pub const fn new(num: u64, den: u64) -> Result<Self, RiskError> {
        if num == 0 || num > den {
            return Err(RiskError::InvalidConfig(
                "margin rate must satisfy 0 < num <= den",
            ));
        }
        let g = gcd(num, den);
        Ok(Self {
            num: num / g,
            den: den / g,
        })
    }

    /// Builds the rate `bps / 10_000`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] unless `0 < bps <= 10_000`.
    pub const fn from_bps(bps: u32) -> Result<Self, RiskError> {
        Self::new(bps as u64, BPS_SCALE as u64)
    }

    /// Numerator in lowest terms.
    #[must_use]
    pub const fn num(self) -> u64 {
        self.num
    }

    /// Denominator in lowest terms (always positive).
    #[must_use]
    pub const fn den(self) -> u64 {
        self.den
    }

    /// The rate in basis points, or `None` when it is not a whole number of them.
    #[must_use]
    pub const fn as_bps(self) -> Option<u32> {
        if (BPS_SCALE as u64).is_multiple_of(self.den) {
            Some((self.num * (BPS_SCALE as u64 / self.den)) as u32)
        } else {
            None
        }
    }

    /// Exact product of two rates.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if the reduced product does not fit.
    pub const fn checked_mul(self, other: Self) -> Result<Self, RiskError> {
        let g1 = gcd(self.num, other.den);
        let g2 = gcd(other.num, self.den);
        let num = (self.num / g1).checked_mul(other.num / g2);
        let den = (self.den / g2).checked_mul(other.den / g1);
        match (num, den) {
            (Some(num), Some(den)) => Ok(Self { num, den }),
            _ => Err(RiskError::ArithmeticOverflow),
        }
    }
}

impl PartialOrd for MarginRate {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MarginRate {
    /// Compares by exact cross multiplication.
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        (u128::from(self.num) * u128::from(other.den))
            .cmp(&(u128::from(other.num) * u128::from(self.den)))
    }
}

/// Leverage as an exact fraction (`>= 1`), always in lowest terms, so `2.5` is `5 / 2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RawFraction"))]
pub struct Leverage {
    num: u64,
    den: u64,
}

impl Leverage {
    /// Builds the leverage `num / den` and reduces it to lowest terms.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `den == 0` or the leverage is below `1`.
    pub const fn new(num: u64, den: u64) -> Result<Self, RiskError> {
        if den == 0 || num < den {
            return Err(RiskError::InvalidConfig(
                "leverage must satisfy den > 0 and num >= den",
            ));
        }
        let g = gcd(num, den);
        Ok(Self {
            num: num / g,
            den: den / g,
        })
    }

    /// Builds a whole leverage such as `15`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `leverage == 0`.
    pub const fn from_integer(leverage: u64) -> Result<Self, RiskError> {
        Self::new(leverage, 1)
    }

    /// Numerator in lowest terms.
    #[must_use]
    pub const fn num(self) -> u64 {
        self.num
    }

    /// Denominator in lowest terms (always positive).
    #[must_use]
    pub const fn den(self) -> u64 {
        self.den
    }

    /// Initial margin rate `1 / leverage`, exact.
    #[must_use]
    pub const fn initial_rate(self) -> MarginRate {
        MarginRate {
            num: self.den,
            den: self.num,
        }
    }
}

impl MarginRate {
    /// Leverage `1 / rate`. Only for initial rates of a validated table (`0 < rate <= 1`).
    pub(super) const fn inverse(self) -> Leverage {
        Leverage {
            num: self.den,
            den: self.num,
        }
    }
}

impl PartialOrd for Leverage {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Leverage {
    /// Compares by exact cross multiplication.
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        other.initial_rate().cmp(&self.initial_rate())
    }
}

/// Unvalidated wire form of a fraction.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RawFraction {
    num: u64,
    den: u64,
}

#[cfg(feature = "serde")]
impl TryFrom<RawFraction> for MarginRate {
    type Error = RiskError;

    fn try_from(raw: RawFraction) -> Result<Self, RiskError> {
        Self::new(raw.num, raw.den)
    }
}

#[cfg(feature = "serde")]
impl TryFrom<RawFraction> for Leverage {
    type Error = RiskError;

    fn try_from(raw: RawFraction) -> Result<Self, RiskError> {
        Self::new(raw.num, raw.den)
    }
}

/// Progressive linear margin tier with exact rates
/// (`0 < maintenance_rate <= initial_rate <= 1`).
///
/// Use it with [`LinearTierTable::from_rational`](crate::LinearTierTable::from_rational) when
/// a rate is not a whole number of basis points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RationalMarginTier {
    /// Lower notional bound in cash quanta (`0` for the first tier).
    pub floor_notional: u128,
    /// Initial margin rate.
    pub initial_rate: MarginRate,
    /// Maintenance margin rate (`<= initial_rate`).
    pub maintenance_rate: MarginRate,
}

impl RationalMarginTier {
    /// Builds a tier from its maximum leverage and the fraction of the initial rate that is
    /// required as maintenance.
    ///
    /// With leverage `15` and fraction `1/2`, the rates are `1/15` and `1/30`.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if the maintenance rate does not fit.
    pub fn from_max_leverage(
        floor_notional: u128,
        max_leverage: Leverage,
        maintenance_fraction: MarginRate,
    ) -> Result<Self, RiskError> {
        let initial_rate = max_leverage.initial_rate();
        Ok(Self {
            floor_notional,
            initial_rate,
            maintenance_rate: initial_rate.checked_mul(maintenance_fraction)?,
        })
    }

    /// The same tier in basis points, or `None` when a rate is not a whole number of them.
    #[must_use]
    pub const fn to_bps(&self) -> Option<LinearMarginTier> {
        match (self.initial_rate.as_bps(), self.maintenance_rate.as_bps()) {
            (Some(im_bps), Some(mm_bps)) => Some(LinearMarginTier {
                floor_notional: self.floor_notional,
                im_bps,
                mm_bps,
            }),
            _ => None,
        }
    }
}

impl TryFrom<LinearMarginTier> for RationalMarginTier {
    type Error = RiskError;

    fn try_from(tier: LinearMarginTier) -> Result<Self, RiskError> {
        Ok(Self {
            floor_notional: tier.floor_notional,
            initial_rate: MarginRate::from_bps(tier.im_bps)?,
            maintenance_rate: MarginRate::from_bps(tier.mm_bps)?,
        })
    }
}

/// Tier with both rates scaled to the common denominator of its table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScaledTier {
    pub(super) floor_notional: u128,
    pub(super) im_num: u64,
    pub(super) mm_num: u64,
}

/// Scales every rate to one common denominator.
///
/// Tables whose rates are all whole basis points keep the denominator `10_000`.
pub(super) fn scale_tiers(
    tiers: &[RationalMarginTier],
) -> Result<(Vec<ScaledTier>, u64), RiskError> {
    let mut den = 1_u64;
    for rate in tiers
        .iter()
        .flat_map(|t| [t.initial_rate, t.maintenance_rate])
    {
        den = (den / gcd(den, rate.den))
            .checked_mul(rate.den)
            .filter(|&v| v <= MAX_COMMON_RATE_DENOMINATOR)
            .ok_or(RiskError::InvalidConfig(
                "common denominator of the tier rates exceeds MAX_COMMON_RATE_DENOMINATOR",
            ))?;
    }
    if (BPS_SCALE as u64).is_multiple_of(den) {
        den = BPS_SCALE as u64;
    }
    let scaled = tiers
        .iter()
        .map(|t| ScaledTier {
            floor_notional: t.floor_notional,
            im_num: t.initial_rate.num * (den / t.initial_rate.den),
            mm_num: t.maintenance_rate.num * (den / t.maintenance_rate.den),
        })
        .collect();
    Ok((scaled, den))
}
