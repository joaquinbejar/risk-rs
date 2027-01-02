//! Greeks limits per underlying, with separate limits for net short gamma and vega.

use std::collections::BTreeMap;

use risk_core::{RejectReason, RiskError, Side, UnderlyingId};
use rust_decimal::Decimal;

#[cfg(feature = "serde")]
use super::portfolio::map_as_vec;
use super::portfolio::{GreeksLimits, PortfolioGreeks};
use super::types::{ExpiryBucket, GreeksTotals, UnitGreeks};

/// Limits on the net Greeks of one underlying across all its expiries.
///
/// The `max_short_*` limits only bind when the net value is negative, so short gamma or short
/// vega can be capped more tightly than long. They apply in addition to the absolute limits.
/// A negative limit is invalid: orders on that underlying are rejected with
/// [`RejectReason::InvalidState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnderlyingGreeksLimits {
    /// Maximum `|net_delta|`.
    pub max_abs_delta: Option<Decimal>,
    /// Maximum `|dollar_delta|`.
    pub max_abs_dollar_delta: Option<Decimal>,
    /// Maximum `|net_gamma|`.
    pub max_abs_gamma: Option<Decimal>,
    /// Maximum `|one_pct_dollar_gamma|`.
    pub max_abs_dollar_gamma: Option<Decimal>,
    /// Maximum `|vega|`.
    pub max_abs_vega: Option<Decimal>,
    /// Maximum `|theta|`.
    pub max_abs_theta: Option<Decimal>,
    /// Maximum `-net_gamma` when net gamma is negative.
    pub max_short_gamma: Option<Decimal>,
    /// Maximum `-one_pct_dollar_gamma` when it is negative.
    pub max_short_dollar_gamma: Option<Decimal>,
    /// Maximum `-vega` when net vega is negative.
    pub max_short_vega: Option<Decimal>,
}

impl UnderlyingGreeksLimits {
    fn has_negative_limit(&self) -> bool {
        [
            self.max_abs_delta,
            self.max_abs_dollar_delta,
            self.max_abs_gamma,
            self.max_abs_dollar_gamma,
            self.max_abs_vega,
            self.max_abs_theta,
            self.max_short_gamma,
            self.max_short_dollar_gamma,
            self.max_short_vega,
        ]
        .iter()
        .flatten()
        .any(|max| *max < Decimal::ZERO)
    }

    fn allows(&self, current: &GreeksTotals, next: &GreeksTotals) -> bool {
        let abs = |cur: Decimal, nxt: Decimal, max: Option<Decimal>| {
            within_or_reducing(cur.abs(), nxt.abs(), max)
        };
        let short = |cur: Decimal, nxt: Decimal, max: Option<Decimal>| {
            within_or_reducing(short_part(cur), short_part(nxt), max)
        };
        abs(current.net_delta, next.net_delta, self.max_abs_delta)
            && abs(
                current.dollar_delta,
                next.dollar_delta,
                self.max_abs_dollar_delta,
            )
            && abs(current.net_gamma, next.net_gamma, self.max_abs_gamma)
            && abs(
                current.one_pct_dollar_gamma,
                next.one_pct_dollar_gamma,
                self.max_abs_dollar_gamma,
            )
            && abs(current.vega, next.vega, self.max_abs_vega)
            && abs(current.theta, next.theta, self.max_abs_theta)
            && short(current.net_gamma, next.net_gamma, self.max_short_gamma)
            && short(
                current.one_pct_dollar_gamma,
                next.one_pct_dollar_gamma,
                self.max_short_dollar_gamma,
            )
            && short(current.vega, next.vega, self.max_short_vega)
    }
}

fn short_part(value: Decimal) -> Decimal {
    if value < Decimal::ZERO {
        -value
    } else {
        Decimal::ZERO
    }
}

/// Same rule as the portfolio limits: within the limit, or already above it and shrinking.
fn within_or_reducing(current: Decimal, next: Decimal, limit: Option<Decimal>) -> bool {
    limit.is_none_or(|max| next <= max || (current > max && next < current))
}

/// [`UnderlyingGreeksLimits`] by underlying, with an optional default for the rest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PerUnderlyingGreeksLimits {
    /// Limits of an underlying without its own entry (`None` leaves it without limits).
    pub default_limits: Option<UnderlyingGreeksLimits>,
    /// Limits of specific underlyings. An entry replaces the default as a whole.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub by_underlying: BTreeMap<UnderlyingId, UnderlyingGreeksLimits>,
}

impl PerUnderlyingGreeksLimits {
    /// Limits that apply to `underlying`.
    #[must_use]
    pub fn limits_for(&self, underlying: UnderlyingId) -> Option<&UnderlyingGreeksLimits> {
        self.by_underlying
            .get(&underlying)
            .or(self.default_limits.as_ref())
    }
}

impl PortfolioGreeks {
    /// Net Greeks of `underlying` across all expiry buckets.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if a sum overflows.
    pub fn underlying_totals(&self, underlying: UnderlyingId) -> Result<GreeksTotals, RiskError> {
        let mut totals = GreeksTotals::default();
        let buckets =
            (underlying, ExpiryBucket::ZeroToOneDay)..=(underlying, ExpiryBucket::OverNinetyDays);
        for bucket in self.by_underlying_bucket.range(buckets).map(|(_, t)| t) {
            totals.checked_add_assign(bucket)?;
        }
        Ok(totals)
    }

    /// Evaluates a candidate order against the portfolio limits
    /// ([`evaluate_with_greeks`](Self::evaluate_with_greeks)) and the limits of its underlying.
    ///
    /// As in the portfolio check, a Greek that already exceeds its limit only accepts orders that
    /// shrink it.
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] (also when a limit of the underlying is negative),
    /// [`RejectReason::ArithmeticOverflow`], or [`RejectReason::GreeksLimitExceeded`].
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_with_underlying_limits(
        &self,
        limits: &GreeksLimits,
        underlying_limits: &PerUnderlyingGreeksLimits,
        underlying_id: UnderlyingId,
        bucket: ExpiryBucket,
        side: Side,
        qty_contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: &UnitGreeks,
    ) -> Result<(), RejectReason> {
        self.evaluate_with_greeks(
            limits,
            underlying_id,
            bucket,
            side,
            qty_contracts,
            multiplier,
            underlying_price,
            beta,
            unit_greeks,
        )?;
        let Some(own_limits) = underlying_limits.limits_for(underlying_id) else {
            return Ok(());
        };
        if own_limits.has_negative_limit() {
            return Err(RejectReason::InvalidState);
        }
        let signed_q = match side {
            Side::Buy => qty_contracts,
            Side::Sell => -qty_contracts,
        };
        let scale = signed_q
            .checked_mul(multiplier)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let current = self
            .underlying_totals(underlying_id)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let mut next = current;
        GreeksTotals::from_scaled(scale, underlying_price, beta, unit_greeks)
            .and_then(|delta| next.checked_add_assign(&delta))
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        if own_limits.allows(&current, &next) {
            Ok(())
        } else {
            Err(RejectReason::GreeksLimitExceeded)
        }
    }
}
