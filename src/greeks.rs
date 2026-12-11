//! Deterministic, unit-typed `Decimal` portfolio Greeks aggregation, bucketed
//! sensitivity limits, and concentration/liquidity checks (`feature = "decimal"`,
//! ADR 0005 §1–2).

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::types::{InstrumentId, RejectReason, RiskError, Side, UnderlyingId, VenueId};

macro_rules! decimal_unit_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name(pub Decimal);

        impl $name {
            /// Returns the underlying exact [`Decimal`] value.
            #[inline]
            #[must_use]
            pub const fn value(self) -> Decimal {
                self.0
            }
        }
    };
}

decimal_unit_type!(
    /// Dimensionless delta (`dV / dS` per unit of underlying).
    Delta
);
decimal_unit_type!(
    /// Option/derivative gamma (`d^2V / dS^2` per squared unit price move).
    Gamma
);
decimal_unit_type!(
    /// Vega per `+1%` (`+0.01` absolute) volatility point move.
    VegaPerVolPoint
);
decimal_unit_type!(
    /// Theta per calendar day (`ACT/365F`, i.e., `1/365`).
    ThetaPerDay
);
decimal_unit_type!(
    /// Rho per `+1%` (`+0.01`) interest-rate shift.
    RhoPerRatePoint
);
decimal_unit_type!(
    /// Vanna (`dDelta / dVolPoint`).
    Vanna
);
decimal_unit_type!(
    /// Volga / Vomma (`dVega / dVolPoint`).
    Volga
);

/// Host-supplied unit sensitivities for one contract (`PositionGreeks = Q * M * UnitGreeks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnitGreeks {
    /// First-order underlying sensitivity.
    pub delta: Delta,
    /// Second-order underlying curvature.
    pub gamma: Gamma,
    /// First-order volatility sensitivity per `+1%` vol point.
    pub vega: VegaPerVolPoint,
    /// One-day time decay.
    pub theta: ThetaPerDay,
    /// Interest-rate sensitivity per `+1%` rate point.
    pub rho: RhoPerRatePoint,
    /// Cross-partial delta/vol sensitivity.
    pub vanna: Vanna,
    /// Second-order volatility convexity.
    pub volga: Volga,
}

/// Canonical expiry horizon buckets for deterministic term-structure limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExpiryBucket {
    /// Expiring in 0 to 1 days (gamma pin / intraday risk).
    ZeroToOneDay,
    /// Expiring in >1 to 7 days.
    OneToSevenDays,
    /// Expiring in >7 to 30 days.
    SevenToThirtyDays,
    /// Expiring in >30 to 90 days.
    ThirtyToNinetyDays,
    /// Expiring beyond 90 days.
    OverNinetyDays,
}

impl ExpiryBucket {
    /// Classifies remaining days-to-expiry into the canonical bucket.
    #[must_use]
    pub const fn from_days(days_to_expiry: u32) -> Self {
        if days_to_expiry <= 1 {
            Self::ZeroToOneDay
        } else if days_to_expiry <= 7 {
            Self::OneToSevenDays
        } else if days_to_expiry <= 30 {
            Self::SevenToThirtyDays
        } else if days_to_expiry <= 90 {
            Self::ThirtyToNinetyDays
        } else {
            Self::OverNinetyDays
        }
    }
}

/// Open position paired with unit sensitivities, underlying price, and beta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GreeksPosition {
    /// Instrument identifier.
    pub instrument_id: InstrumentId,
    /// Underlying asset family identifier.
    pub underlying_id: UnderlyingId,
    /// Term-structure bucket for gamma/vega attribution.
    pub bucket: ExpiryBucket,
    /// Signed open contracts `Q_c`.
    pub contracts: Decimal,
    /// Contract multiplier `M > 0`.
    pub multiplier: Decimal,
    /// Underlying spot/index price `I_u > 0`.
    pub underlying_price: Decimal,
    /// Beta against portfolio benchmark (`Decimal::ONE` for same-underlying baseline).
    pub beta: Decimal,
    /// Unit sensitivities per unit notional (`Q_c * M * unit`).
    pub unit_greeks: UnitGreeks,
}

/// Aggregated first- and second-order portfolio sensitivities in exact `Decimal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GreeksTotals {
    /// Raw summed position delta.
    pub net_delta: Decimal,
    /// Dollar delta (`sum Q_c * M * delta * I_u`).
    pub dollar_delta: Decimal,
    /// Beta-weighted dollar delta (`sum beta_u * dollar_delta_u`).
    pub beta_weighted_dollar_delta: Decimal,
    /// Raw summed gamma.
    pub net_gamma: Decimal,
    /// 1% dollar gamma (`0.5 * Q_c * M * gamma * (0.01 * I_u)^2`).
    pub one_pct_dollar_gamma: Decimal,
    /// Total vega per `+1%` vol point.
    pub vega: Decimal,
    /// Total 1-day theta.
    pub theta: Decimal,
    /// Total rho per `+1%` rate point.
    pub rho: Decimal,
    /// Total vanna.
    pub vanna: Decimal,
    /// Total volga.
    pub volga: Decimal,
}

impl GreeksTotals {
    /// Computes exact [`GreeksTotals`] contribution for a signed contract scale (`Q * M`).
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] on checked `Decimal` overflow.
    pub fn from_scaled(
        scale: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        ug: &UnitGreeks,
    ) -> Result<Self, RiskError> {
        let net_delta = scale
            .checked_mul(ug.delta.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let net_gamma = scale
            .checked_mul(ug.gamma.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let dollar_delta = net_delta
            .checked_mul(underlying_price)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let beta_weighted_dollar_delta = dollar_delta
            .checked_mul(beta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let one_pct_move = underlying_price
            .checked_mul(Decimal::new(1, 2))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let one_pct_sq = one_pct_move
            .checked_mul(one_pct_move)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let one_pct_dollar_gamma = Decimal::new(5, 1)
            .checked_mul(net_gamma)
            .and_then(|v| v.checked_mul(one_pct_sq))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let vega = scale
            .checked_mul(ug.vega.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let theta = scale
            .checked_mul(ug.theta.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let rho = scale
            .checked_mul(ug.rho.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let vanna = scale
            .checked_mul(ug.vanna.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let volga = scale
            .checked_mul(ug.volga.0)
            .ok_or(RiskError::ArithmeticOverflow)?;
        Ok(Self {
            net_delta,
            dollar_delta,
            beta_weighted_dollar_delta,
            net_gamma,
            one_pct_dollar_gamma,
            vega,
            theta,
            rho,
            vanna,
            volga,
        })
    }

    /// Adds `delta` into `self` with checked arithmetic.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if any field overflows.
    pub fn checked_add_assign(&mut self, delta: &Self) -> Result<(), RiskError> {
        let net_delta = self
            .net_delta
            .checked_add(delta.net_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let dollar_delta = self
            .dollar_delta
            .checked_add(delta.dollar_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let beta_weighted_dollar_delta = self
            .beta_weighted_dollar_delta
            .checked_add(delta.beta_weighted_dollar_delta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let net_gamma = self
            .net_gamma
            .checked_add(delta.net_gamma)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let one_pct_dollar_gamma = self
            .one_pct_dollar_gamma
            .checked_add(delta.one_pct_dollar_gamma)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let vega = self
            .vega
            .checked_add(delta.vega)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let theta = self
            .theta
            .checked_add(delta.theta)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let rho = self
            .rho
            .checked_add(delta.rho)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let vanna = self
            .vanna
            .checked_add(delta.vanna)
            .ok_or(RiskError::ArithmeticOverflow)?;
        let volga = self
            .volga
            .checked_add(delta.volga)
            .ok_or(RiskError::ArithmeticOverflow)?;
        *self = Self {
            net_delta,
            dollar_delta,
            beta_weighted_dollar_delta,
            net_gamma,
            one_pct_dollar_gamma,
            vega,
            theta,
            rho,
            vanna,
            volga,
        };
        Ok(())
    }
}

#[cfg(feature = "serde")]
mod map_as_vec {
    use std::collections::BTreeMap;

    use serde::de::{SeqAccess, Visitor};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<K, V, S>(map: &BTreeMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        K: Serialize,
        V: Serialize,
        S: Serializer,
    {
        serializer.collect_seq(map.iter())
    }

    pub fn deserialize<'de, K, V, D>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Ord + Deserialize<'de>,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct MapVecVisitor<K, V>(std::marker::PhantomData<(K, V)>);

        impl<'de, K, V> Visitor<'de> for MapVecVisitor<K, V>
        where
            K: Ord + Deserialize<'de>,
            V: Deserialize<'de>,
        {
            type Value = BTreeMap<K, V>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a sequence of (key, value) pairs")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut map = BTreeMap::new();
                while let Some((k, v)) = seq.next_element()? {
                    map.insert(k, v);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_seq(MapVecVisitor(std::marker::PhantomData))
    }
}

/// Absolute limits checked on portfolio-wide and expiry-bucketed Greeks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GreeksLimits {
    /// Maximum `|net_delta|`.
    pub max_abs_delta: Option<Decimal>,
    /// Maximum `|dollar_delta|`.
    pub max_abs_dollar_delta: Option<Decimal>,
    /// Maximum `|beta_weighted_dollar_delta|`.
    pub max_abs_beta_dollar_delta: Option<Decimal>,
    /// Maximum `|net_gamma|`.
    pub max_abs_gamma: Option<Decimal>,
    /// Maximum `|one_pct_dollar_gamma|`.
    pub max_abs_dollar_gamma: Option<Decimal>,
    /// Maximum `|vega|`.
    pub max_abs_vega: Option<Decimal>,
    /// Maximum `|theta|`.
    pub max_abs_theta: Option<Decimal>,
    /// Per-bucket `(|gamma|, |vega|)` ceilings.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub bucket_limits: BTreeMap<ExpiryBucket, (Option<Decimal>, Option<Decimal>)>,
}

/// Deterministic portfolio Greeks aggregator with O(1) incremental pre-trade gating.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PortfolioGreeks {
    /// Portfolio-wide totals across all underlyings & buckets.
    pub totals: GreeksTotals,
    /// Deterministic `BTreeMap` breakdown by `(UnderlyingId, ExpiryBucket)`.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub by_underlying_bucket: BTreeMap<(UnderlyingId, ExpiryBucket), GreeksTotals>,
    /// Aggregated per-bucket totals across underlyings.
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    pub by_bucket: BTreeMap<ExpiryBucket, GreeksTotals>,
}

impl PortfolioGreeks {
    /// Builds aggregated portfolio Greeks deterministically in `(UnderlyingId, ExpiryBucket)` order.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-positive multiplier/underlying price, or
    /// [`RiskError::ArithmeticOverflow`] on checked overflow.
    pub fn from_positions(positions: &[GreeksPosition]) -> Result<Self, RiskError> {
        let mut out = Self::default();
        for pos in positions {
            if pos.multiplier <= Decimal::ZERO || pos.underlying_price <= Decimal::ZERO {
                return Err(RiskError::InvalidInput(
                    "GreeksPosition requires positive multiplier and underlying_price",
                ));
            }
            let scale = pos
                .contracts
                .checked_mul(pos.multiplier)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let delta =
                GreeksTotals::from_scaled(scale, pos.underlying_price, pos.beta, &pos.unit_greeks)?;
            out.apply_fill(pos.underlying_id, pos.bucket, delta)?;
        }
        Ok(out)
    }

    /// Applies an incremental fill/position Greeks delta to `totals`, `by_underlying_bucket`, and
    /// `by_bucket` atomically.
    ///
    /// # Errors
    /// Returns [`RiskError::ArithmeticOverflow`] if any aggregated sensitivity overflows (leaving
    /// `self` unchanged).
    pub fn apply_fill(
        &mut self,
        underlying: UnderlyingId,
        bucket: ExpiryBucket,
        delta: GreeksTotals,
    ) -> Result<(), RiskError> {
        let mut next_totals = self.totals;
        next_totals.checked_add_assign(&delta)?;

        let mut next_ub = self
            .by_underlying_bucket
            .get(&(underlying, bucket))
            .copied()
            .unwrap_or_default();
        next_ub.checked_add_assign(&delta)?;

        let mut next_b = self.by_bucket.get(&bucket).copied().unwrap_or_default();
        next_b.checked_add_assign(&delta)?;

        self.totals = next_totals;
        if let Some(entry) = self.by_underlying_bucket.get_mut(&(underlying, bucket)) {
            *entry = next_ub;
        } else {
            self.by_underlying_bucket
                .insert((underlying, bucket), next_ub);
        }
        if let Some(entry) = self.by_bucket.get_mut(&bucket) {
            *entry = next_b;
        } else {
            self.by_bucket.insert(bucket, next_b);
        }
        Ok(())
    }

    /// Evaluates a candidate order in `O(1)` against cached [`PortfolioGreeks`] and [`GreeksLimits`].
    ///
    /// Strictly Greek-reducing orders are permitted even when the current portfolio breaches a limit
    /// (every breached Greek magnitude shrinks strictly, ADR 0005 §1).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_with_greeks(
        &self,
        limits: &GreeksLimits,
        underlying_id: UnderlyingId,
        bucket: ExpiryBucket,
        side: Side,
        qty_contracts: Decimal,
        multiplier: Decimal,
        underlying_price: Decimal,
        beta: Decimal,
        unit_greeks: &UnitGreeks,
    ) -> Result<(), RejectReason> {
        let _ = underlying_id;
        if qty_contracts <= Decimal::ZERO
            || multiplier <= Decimal::ZERO
            || underlying_price <= Decimal::ZERO
        {
            return Err(RejectReason::InvalidState);
        }
        let signed_q = match side {
            Side::Buy => qty_contracts,
            Side::Sell => -qty_contracts,
        };
        let scale = signed_q
            .checked_mul(multiplier)
            .ok_or(RejectReason::ArithmeticOverflow)?;

        let delta = GreeksTotals::from_scaled(scale, underlying_price, beta, unit_greeks)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;

        let mut next = self.totals;
        next.checked_add_assign(&delta)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;

        let check_metric = |cur: Decimal, nxt: Decimal, lim: Option<Decimal>| -> bool {
            let Some(max) = lim else { return true };
            if nxt.abs() <= max {
                return true;
            }
            // Allow strictly risk-reducing delta on an already breached Greek.
            cur.abs() > max && nxt.abs() < cur.abs()
        };

        if !check_metric(self.totals.net_delta, next.net_delta, limits.max_abs_delta)
            || !check_metric(
                self.totals.dollar_delta,
                next.dollar_delta,
                limits.max_abs_dollar_delta,
            )
            || !check_metric(
                self.totals.beta_weighted_dollar_delta,
                next.beta_weighted_dollar_delta,
                limits.max_abs_beta_dollar_delta,
            )
            || !check_metric(self.totals.net_gamma, next.net_gamma, limits.max_abs_gamma)
            || !check_metric(
                self.totals.one_pct_dollar_gamma,
                next.one_pct_dollar_gamma,
                limits.max_abs_dollar_gamma,
            )
            || !check_metric(self.totals.vega, next.vega, limits.max_abs_vega)
            || !check_metric(self.totals.theta, next.theta, limits.max_abs_theta)
        {
            return Err(RejectReason::GreeksLimitExceeded);
        }

        if let Some(&(max_bg, max_bv)) = limits.bucket_limits.get(&bucket) {
            let cur_b = self.by_bucket.get(&bucket).copied().unwrap_or_default();
            let nxt_bg = cur_b
                .net_gamma
                .checked_add(delta.net_gamma)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let nxt_bv = cur_b
                .vega
                .checked_add(delta.vega)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if !check_metric(cur_b.net_gamma, nxt_bg, max_bg)
                || !check_metric(cur_b.vega, nxt_bv, max_bv)
            {
                return Err(RejectReason::GreeksLimitExceeded);
            }
        }

        Ok(())
    }
}

/// Checks Open-Interest concentration: `|projected_position| <= max_oi_share * open_interest`.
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
