//! Unit-typed `Decimal` sensitivity wrappers, expiry buckets, and position/total structs.

use risk_core::{InstrumentId, RiskError, UnderlyingId};
use rust_decimal::Decimal;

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
