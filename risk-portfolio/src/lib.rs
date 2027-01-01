//! Deterministic `Decimal` portfolio Greeks, scenario stress testing, and
//! optional `margin-rs` oracle adapter layered above `risk-core`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod greeks;
#[cfg(feature = "margin")]
pub mod margin_adapter;
pub mod prelude;
pub mod sizing;
pub mod stress;

pub use greeks::{
    Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals,
    PerUnderlyingGreeksLimits, PortfolioGreeks, RhoPerRatePoint, ThetaPerDay,
    UnderlyingGreeksLimits, UnitGreeks, Vanna, VegaPerVolPoint, VenueExposure, VenueExposureLimits,
    Volga, check_days_to_liquidate, check_oi_concentration, check_venue_exposure,
};
#[cfg(feature = "margin")]
pub use margin_adapter::MarginRsOracle;
pub use rust_decimal::Decimal;
pub use sizing::{
    BudgetUsage, QuantityGrid, SizingBinding, SizingBudget, SizingDecision,
    largest_tradable_quantity,
};
pub use stress::{
    MissingStressInput, StressBudgetApproval, StressEngine, StressMode, StressPosition,
    StressReport, StressScenario, UnderlyingShock,
};
