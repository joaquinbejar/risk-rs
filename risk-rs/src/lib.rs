//! Deterministic, sans-I/O pre-trade and portfolio risk engine for exchanges
//! and trading systems.
//!
//! `risk-rs` forbids `unsafe` code, performs no I/O, reads no wall clocks, and
//! avoids floating-point arithmetic in its core evaluation path (`risk-core` and
//! `risk-portfolio`) so identical inputs produce identical risk verdicts across
//! platforms.
//!
//! ```compile_fail
//! use risk_rs::HoldToken;
//! let _forged = HoldToken::from_parts(1, 0x100_0000);
//! ```
//!
//! ```compile_fail
//! use risk_rs::HoldToken;
//! let _forged = HoldToken { gate_id: 1, raw_token: 0x100_0000 };
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod prelude;

#[cfg(feature = "analytics")]
pub use risk_analytics as analytics;
pub use risk_core::{admission, gate, incremental, kill_switch, limits, rate_limit, traits, types};
#[cfg(feature = "margin")]
pub use risk_portfolio::margin_adapter;
#[cfg(feature = "decimal")]
pub use risk_portfolio::{greeks, stress};

pub use risk_core::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, AssetId, BorrowTracker, BucketedSlidingWindow, CacheStats, CommitOutcome,
    CompiledScopeRule, DenseScenarioCache, DenseScenarioConfig, EffectiveOrderRule, FeeModel,
    FeeScheduleIdentity, FeeTreatment, FillSubsetSemantics, HierarchicalGate, HoldToken,
    IncrementalAccountCache, InstrumentId, InstrumentKind, KillSwitchActionFilter, KillSwitchMode,
    LinearMarginTier, LinearTierTable, LuldBreaker, MarginOracle, MarginQuery, MarginResult,
    NewOrderInput, OptionBuybackPolicy, OrderCheckInput, OrderId, OrderLimits, OrderShape,
    OtrConfig, PositionEntry, PreTradeGate, PriceSource, PrivilegedCap, PrivilegedOrigin,
    ProportionalFeeModel, RISK_MONITOR_MAX_ACTIONS, ReferenceQuote, RejectReason, ReplayToken,
    RestingOrderExposure, RingSlidingWindow, RiskAction, RiskContext, RiskError, RiskMonitor,
    RiskMonitorConfig, RiskVerdict, ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView,
    ScopeKey, ScopeLimits, ScopeOrderLedger, ScopeThresholdList, SellFeeBound, Side, StrategyId,
    StrictCashDefaultPolicy, TimestampNs, UnderlyingCappedFeeModel, UnderlyingId, VenueId,
    ZeroFeeModel, check_account_position_limit, check_otr, check_price_band_and_freshness,
    compute_order_notional, compute_order_risk_terms, is_per_instrument_reducing,
    is_risk_reducing_input, per_lot_mark_delta_and_principal,
};

#[cfg(feature = "decimal")]
pub use risk_portfolio::{
    Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals, PortfolioGreeks,
    RhoPerRatePoint, StressEngine, StressPosition, StressReport, StressScenario, ThetaPerDay,
    UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, VenueExposure, VenueExposureLimits, Volga,
    check_days_to_liquidate, check_oi_concentration, check_venue_exposure,
};

#[cfg(feature = "decimal")]
pub use rust_decimal::Decimal;

#[cfg(feature = "margin")]
pub use risk_portfolio::MarginRsOracle;

#[cfg(feature = "analytics")]
pub use risk_analytics::{
    AnalyticsError, CovarianceMatrix, DrawdownMetrics, EmpiricalTailReport, FullRevalPricer,
    GpdFit, ParametricVarReport, SplitMix64, Xoshiro256PlusPlus, cholesky_lower,
    compute_drawdown_metrics, cornish_fisher_var, evt_var_es, ewma_covariance,
    filtered_historical_var_es, fit_gpd_pot, historical_var_es, kelly_weights,
    ledoit_wolf_constant_correlation, ledoit_wolf_scaled_identity, monte_carlo_var_es,
    norm_inv_cdf, norm_pdf, parametric_var_es, project_psd_jacobi, risk_parity_weights,
    sample_covariance, volatility_target_scale,
};
