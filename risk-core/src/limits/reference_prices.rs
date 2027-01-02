//! Separate oracle and mark price bands, each with its own maximum age.

use super::rules::{min_opt_u32, min_opt_u64};
use crate::types::{ReferenceQuote, RejectReason, RiskError, Side, TimedPrice, TimestampNs};

const BPS_SCALE: u128 = 10_000;

/// Distance allowed between an order price and a reference price, by side of the deviation.
///
/// The adverse side is the one that costs money: a buy above the reference or a sell below it.
/// The passive side is the opposite: a buy far below the reference or a sell far above it.
/// A side without a limit is not checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PriceBand {
    /// Maximum deviation on the adverse side in basis points (`< 10_000`, `min`-composed).
    pub adverse_bps: Option<u32>,
    /// Maximum deviation on the passive side in basis points (`< 10_000`, `min`-composed).
    pub passive_bps: Option<u32>,
}

impl PriceBand {
    /// Band that limits only the adverse side.
    #[must_use]
    pub const fn one_sided(adverse_bps: u32) -> Self {
        Self {
            adverse_bps: Some(adverse_bps),
            passive_bps: None,
        }
    }

    /// Band with the same limit on both sides.
    #[must_use]
    pub const fn two_sided(bps: u32) -> Self {
        Self {
            adverse_bps: Some(bps),
            passive_bps: Some(bps),
        }
    }

    /// Returns `true` if at least one side has a limit.
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.adverse_bps.is_some() || self.passive_bps.is_some()
    }

    /// Takes the stricter value of each side separately.
    #[inline]
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        Self {
            adverse_bps: min_opt_u32(self.adverse_bps, other.adverse_bps),
            passive_bps: min_opt_u32(self.passive_bps, other.passive_bps),
        }
    }
}

/// Limits on the oracle and mark prices of [`ReferenceQuote::oracle_price`] and
/// [`ReferenceQuote::mark_price`]. Every limit is off by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct ReferencePriceLimits {
    /// Distance allowed between the order price and the oracle price.
    pub oracle_band: PriceBand,
    /// Distance allowed between the order price and the mark price.
    pub mark_band: PriceBand,
    /// Maximum `|mark - oracle|` in basis points of the oracle price (`< 10_000`).
    pub mark_oracle_band_bps: Option<u32>,
    /// Maximum age of the oracle price in nanoseconds.
    pub max_oracle_age_ns: Option<u64>,
    /// Maximum age of the mark price in nanoseconds.
    pub max_mark_age_ns: Option<u64>,
}

const fn bps_in_range(bps: Option<u32>) -> bool {
    match bps {
        Some(v) => v < 10_000,
        None => true,
    }
}

impl ReferencePriceLimits {
    /// Returns `true` if at least one limit is set.
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.uses_oracle() || self.uses_mark()
    }

    /// Returns `true` if some limit needs the oracle price.
    #[inline]
    #[must_use]
    pub const fn uses_oracle(&self) -> bool {
        self.oracle_band.is_active()
            || self.mark_oracle_band_bps.is_some()
            || self.max_oracle_age_ns.is_some()
    }

    /// Returns `true` if some limit needs the mark price.
    #[inline]
    #[must_use]
    pub const fn uses_mark(&self) -> bool {
        self.mark_band.is_active()
            || self.mark_oracle_band_bps.is_some()
            || self.max_mark_age_ns.is_some()
    }

    /// Takes the stricter value of each limit separately.
    #[inline]
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        Self {
            oracle_band: self.oracle_band.stricter(other.oracle_band),
            mark_band: self.mark_band.stricter(other.mark_band),
            mark_oracle_band_bps: min_opt_u32(
                self.mark_oracle_band_bps,
                other.mark_oracle_band_bps,
            ),
            max_oracle_age_ns: min_opt_u64(self.max_oracle_age_ns, other.max_oracle_age_ns),
            max_mark_age_ns: min_opt_u64(self.max_mark_age_ns, other.max_mark_age_ns),
        }
    }

    /// Validates that every band is below `10_000` basis points.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if a band is `10_000` basis points or more.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if bps_in_range(self.oracle_band.adverse_bps)
            && bps_in_range(self.oracle_band.passive_bps)
            && bps_in_range(self.mark_band.adverse_bps)
            && bps_in_range(self.mark_band.passive_bps)
            && bps_in_range(self.mark_oracle_band_bps)
        {
            Ok(())
        } else {
            Err(RiskError::InvalidConfig(
                "reference price bands must be strictly less than 10_000",
            ))
        }
    }
}

/// Checks an order price against the oracle price, against the mark price, and the mark
/// price against the oracle price, with a separate maximum age for each source.
///
/// Uses only [`ReferenceQuote::oracle_price`] and [`ReferenceQuote::mark_price`]. The fields
/// that share one timestamp (`index_ticks`, `mark_ticks`) never replace a missing price.
///
/// `max_md_age_ns` is the general market-data age limit: each source uses the stricter of it
/// and its own limit. It does not make a source necessary.
///
/// When several checks fail the reason is always the first in this order, and in each step
/// the oracle goes before the mark:
///
/// 1. missing price (or a price of zero) of a source that some limit needs;
/// 2. timestamp after `now`, for every price present in the quote;
/// 3. age of a source that some limit needs;
/// 4. mark against oracle;
/// 5. order against oracle;
/// 6. order against mark.
///
/// Returns `Ok(())` without reading the quote if no limit is set.
///
/// # Errors
/// Returns the [`RejectReason`] of the first failed check, [`RejectReason::InvalidState`] if a
/// band is `10_000` basis points or more, or [`RejectReason::ArithmeticOverflow`] if a product
/// does not fit in `u128`.
pub fn check_reference_prices(
    side: Side,
    limit_price_ticks: u128,
    quote: Option<&ReferenceQuote>,
    now: TimestampNs,
    limits: &ReferencePriceLimits,
    max_md_age_ns: Option<u64>,
) -> Result<(), RejectReason> {
    if !limits.is_active() {
        return Ok(());
    }
    if limits.validate().is_err() {
        return Err(RejectReason::InvalidState);
    }
    let uses_oracle = limits.uses_oracle();
    let uses_mark = limits.uses_mark();
    let oracle = quote.and_then(|q| q.oracle_price);
    let mark = quote.and_then(|q| q.mark_price);

    if uses_oracle && !is_usable(oracle) {
        return Err(RejectReason::OraclePriceMissing);
    }
    if uses_mark && !is_usable(mark) {
        return Err(RejectReason::MarkPriceMissing);
    }

    if oracle.is_some_and(|p| p.timestamp.0 > now.0) {
        return Err(RejectReason::LookAheadOraclePrice);
    }
    if mark.is_some_and(|p| p.timestamp.0 > now.0) {
        return Err(RejectReason::LookAheadMarkPrice);
    }

    if uses_oracle
        && is_stale(
            oracle,
            now,
            min_opt_u64(limits.max_oracle_age_ns, max_md_age_ns),
        )
    {
        return Err(RejectReason::StaleOraclePrice);
    }
    if uses_mark
        && is_stale(
            mark,
            now,
            min_opt_u64(limits.max_mark_age_ns, max_md_age_ns),
        )
    {
        return Err(RejectReason::StaleMarkPrice);
    }

    if let (Some(band), Some(o), Some(m)) = (limits.mark_oracle_band_bps, oracle, mark) {
        let gap = scaled(m.price_ticks.abs_diff(o.price_ticks), BPS_SCALE)?;
        if gap > scaled(o.price_ticks, u128::from(band))? {
            return Err(RejectReason::MarkOracleBandExceeded);
        }
    }
    if let Some(o) = oracle
        && !within_band(side, limit_price_ticks, o.price_ticks, limits.oracle_band)?
    {
        return Err(RejectReason::OracleBandExceeded);
    }
    if let Some(m) = mark
        && !within_band(side, limit_price_ticks, m.price_ticks, limits.mark_band)?
    {
        return Err(RejectReason::MarkBandExceeded);
    }
    Ok(())
}

#[inline]
fn is_usable(price: Option<TimedPrice>) -> bool {
    price.is_some_and(|p| p.price_ticks != 0)
}

#[inline]
fn is_stale(price: Option<TimedPrice>, now: TimestampNs, max_age: Option<u64>) -> bool {
    match (price, max_age) {
        (Some(p), Some(max)) => now.0.saturating_sub(p.timestamp.0) > max,
        _ => false,
    }
}

#[inline]
fn scaled(value: u128, factor: u128) -> Result<u128, RejectReason> {
    value
        .checked_mul(factor)
        .ok_or(RejectReason::ArithmeticOverflow)
}

#[inline]
fn within_band(
    side: Side,
    limit_price_ticks: u128,
    reference_ticks: u128,
    band: PriceBand,
) -> Result<bool, RejectReason> {
    if !band.is_active() {
        return Ok(true);
    }
    let (above_bps, below_bps) = match side {
        Side::Buy => (band.adverse_bps, band.passive_bps),
        Side::Sell => (band.passive_bps, band.adverse_bps),
    };
    let price = scaled(limit_price_ticks, BPS_SCALE)?;
    if let Some(bps) = above_bps
        && price > scaled(reference_ticks, BPS_SCALE + u128::from(bps))?
    {
        return Ok(false);
    }
    if let Some(bps) = below_bps
        && price < scaled(reference_ticks, BPS_SCALE - u128::from(bps))?
    {
        return Ok(false);
    }
    Ok(true)
}
