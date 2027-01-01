//! Deterministic, unit-typed `Decimal` portfolio Greeks aggregation, bucketed
//! sensitivity limits, and concentration/liquidity checks (ADR 0005 §1–2).

mod checks;
mod portfolio;
mod types;
mod underlying;

pub use checks::{
    VenueExposure, VenueExposureLimits, check_days_to_liquidate, check_oi_concentration,
    check_venue_exposure,
};
pub use portfolio::{GreeksLimits, PortfolioGreeks};
pub use types::{
    Delta, ExpiryBucket, Gamma, GreeksPosition, GreeksTotals, RhoPerRatePoint, ThetaPerDay,
    UnitGreeks, Vanna, VegaPerVolPoint, Volga,
};
pub use underlying::{PerUnderlyingGreeksLimits, UnderlyingGreeksLimits};
