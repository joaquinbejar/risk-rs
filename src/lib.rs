//! Deterministic, sans-I/O pre-trade and portfolio risk engine for exchanges
//! and trading systems.
//!
//! `risk-rs` forbids `unsafe` code, performs no I/O, reads no wall clocks, and
//! avoids floating-point arithmetic in its core evaluation path so identical
//! inputs produce identical risk verdicts across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod admission;
#[cfg(feature = "analytics")]
pub mod analytics;
pub mod gate;
#[cfg(feature = "decimal")]
pub mod greeks;
pub mod incremental;
pub mod kill_switch;
pub mod limits;
#[cfg(feature = "margin")]
pub mod margin_adapter;
pub mod rate_limit;
#[cfg(feature = "decimal")]
pub mod stress;
pub mod traits;
pub mod types;

pub use admission::{
    AdmissionEngine, AdmissionGate, AdmissionGateConfig, AdmissionHold, HoldToken, PrivilegedCap,
    ReplayToken,
};
#[cfg(feature = "analytics")]
pub use analytics::{
    AnalyticsError, CovarianceMatrix, DrawdownMetrics, EmpiricalTailReport, FullRevalPricer,
    GpdFit, ParametricVarReport, SplitMix64, Xoshiro256PlusPlus, cholesky_lower,
    compute_drawdown_metrics, cornish_fisher_var, evt_var_es, ewma_covariance,
    filtered_historical_var_es, fit_gpd_pot, historical_var_es, kelly_weights,
    ledoit_wolf_constant_correlation, ledoit_wolf_scaled_identity, monte_carlo_var_es,
    norm_inv_cdf, norm_pdf, parametric_var_es, project_psd_jacobi, risk_parity_weights,
    sample_covariance, volatility_target_scale,
};
pub use gate::{
    HierarchicalGate, PreTradeGate, is_per_instrument_reducing, is_risk_reducing_input,
};
#[cfg(feature = "decimal")]
pub use greeks::{
    Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals, PortfolioGreeks,
    RhoPerRatePoint, ThetaPerDay, UnitGreeks, Vanna, VegaPerVolPoint, VenueExposure,
    VenueExposureLimits, Volga, check_days_to_liquidate, check_oi_concentration,
    check_venue_exposure,
};
pub use incremental::{
    CacheStats, DenseScenarioCache, DenseScenarioConfig, IncrementalAccountCache, LinearMarginTier,
    LinearTierTable, compute_order_risk_terms, per_lot_mark_delta_and_principal,
};
pub use kill_switch::{RiskAction, RiskMonitor, RiskMonitorConfig};
pub use limits::{
    BorrowTracker, CompiledScopeRule, EffectiveOrderRule, LuldBreaker, ScopeAggregateThresholds,
    ScopeLimits, ScopeOrderLedger, ScopeThresholdList, check_account_position_limit,
    check_price_band_and_freshness, compute_order_notional,
};
#[cfg(feature = "margin")]
pub use margin_adapter::MarginRsOracle;
pub use rate_limit::{
    BucketedSlidingWindow, OtrConfig, RingSlidingWindow, ScaledTokenBucket, check_otr,
};
#[cfg(feature = "decimal")]
pub use rust_decimal::Decimal;
#[cfg(feature = "decimal")]
pub use stress::{StressEngine, StressPosition, StressReport, StressScenario, UnderlyingShock};
pub use traits::{
    AccountExposureView, FeeModel, FeeScheduleIdentity, MarginOracle, MarginQuery, MarginResult,
    PriceSource, ProportionalFeeModel, RestingOrderExposure, ScopeExposureView,
    UnderlyingCappedFeeModel, ZeroFeeModel,
};
pub use types::{
    AccountId, AssetId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind,
    KillSwitchActionFilter, KillSwitchMode, NewOrderInput, OptionBuybackPolicy, OrderCheckInput,
    OrderId, OrderLimits, OrderShape, PositionEntry, PrivilegedOrigin, ReferenceQuote,
    RejectReason, RiskContext, RiskError, RiskVerdict, ScopeKey, SellFeeBound, Side, StrategyId,
    StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId,
};
