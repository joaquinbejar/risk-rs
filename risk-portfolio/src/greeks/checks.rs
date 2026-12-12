//! Open-interest, days-to-liquidate, and venue/custodian concentration checks.

use risk_core::{RejectReason, VenueId};
use rust_decimal::Decimal;

/// Checks Open-Interest concentration: `|projected_position| <= max_oi_share * open_interest`.
///
/// # Errors
/// Returns [`RejectReason::ConcentrationLimitExceeded`] or [`RejectReason::ArithmeticOverflow`].
pub fn check_oi_concentration(
    projected_abs_position: Decimal,
    open_interest: Decimal,
    max_oi_share: Decimal,
) -> Result<(), RejectReason> {
    if open_interest <= Decimal::ZERO || max_oi_share <= Decimal::ZERO {
        return Err(RejectReason::ConcentrationLimitExceeded);
    }
    let max_pos = open_interest
        .checked_mul(max_oi_share)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    if projected_abs_position.abs() > max_pos {
        return Err(RejectReason::ConcentrationLimitExceeded);
    }
    Ok(())
}

/// Checks Days-to-Liquidate: `|position| / (participation_cap * adv) <= max_dtl`.
///
/// # Errors
/// Returns [`RejectReason::ConcentrationLimitExceeded`] or [`RejectReason::ArithmeticOverflow`].
pub fn check_days_to_liquidate(
    abs_position: Decimal,
    adv: Decimal,
    participation_cap: Decimal,
    max_dtl: Decimal,
) -> Result<(), RejectReason> {
    if adv <= Decimal::ZERO || participation_cap <= Decimal::ZERO || max_dtl <= Decimal::ZERO {
        return Err(RejectReason::ConcentrationLimitExceeded);
    }
    let daily_cap = adv
        .checked_mul(participation_cap)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let max_pos = daily_cap
        .checked_mul(max_dtl)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    if abs_position.abs() > max_pos {
        return Err(RejectReason::ConcentrationLimitExceeded);
    }
    Ok(())
}

/// Venue / custodian counterparty exposure snapshot checked against maximum caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct VenueExposure {
    /// Venue or custodian identifier.
    pub venue: VenueId,
    /// Net equity held at venue.
    pub net_equity: Decimal,
    /// Margin posted at venue.
    pub margin_posted: Decimal,
    /// Gross notional exposed at venue.
    pub gross_notional: Decimal,
}

/// Venue / custodian concentration limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct VenueExposureLimits {
    /// Maximum allowed net equity at one venue.
    pub max_net_equity: Option<Decimal>,
    /// Maximum allowed margin posted at one venue.
    pub max_margin_posted: Option<Decimal>,
    /// Maximum allowed gross notional at one venue.
    pub max_gross_notional: Option<Decimal>,
}

/// Checks counterparty/venue concentration caps.
///
/// # Errors
/// Returns [`RejectReason::ConcentrationLimitExceeded`] when any configured venue cap is exceeded.
pub fn check_venue_exposure(
    exposure: &VenueExposure,
    limits: &VenueExposureLimits,
) -> Result<(), RejectReason> {
    if limits
        .max_net_equity
        .is_some_and(|max| exposure.net_equity.abs() > max)
        || limits
            .max_margin_posted
            .is_some_and(|max| exposure.margin_posted.abs() > max)
        || limits
            .max_gross_notional
            .is_some_and(|max| exposure.gross_notional.abs() > max)
    {
        return Err(RejectReason::ConcentrationLimitExceeded);
    }
    Ok(())
}
