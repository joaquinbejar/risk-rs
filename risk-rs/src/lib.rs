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
pub use risk_core::{
    adl, admission, gate, incremental, kill_switch, limits, rate_limit, traits, types,
};
#[cfg(feature = "margin")]
pub use risk_portfolio::margin_adapter;
#[cfg(feature = "decimal")]
pub use risk_portfolio::{greeks, sizing, stress};

pub use risk_core::{
    ACTION_QUOTA_TRACKED_EVENTS, AccountExposureView, AccountId, AccountOpenInterestCapacity,
    ActionQuota, ActionQuotaConfig, ActionQuotaReport, ActionQuotaStatus, AdlAlert, AdlExposure,
    AdlFormula, AdlIndex, AdlIndicator, AdlMonitor, AdlMonitorConfig, AdlRaisedPosition,
    AdlThreshold, AdlThresholds, AdlUpdate, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, AssetId, BorrowTracker, BucketMargin, BucketedSlidingWindow, CacheStats,
    CollateralPool, CommitOutcome, CompiledScopeRule, DenseScenarioCache, DenseScenarioConfig,
    EffectiveOrderRule, ExposureAddingOrder, FeeModel, FeeScheduleIdentity, FeeTreatment,
    FillSubsetSemantics, FundingBook, FundingConfig, FundingData, FundingPaid, FundingPaidLimit,
    FundingPaidMode, FundingPayment, FundingRate, FundingTerms, HierarchicalGate, HoldToken,
    IncrementalAccountCache, InstrumentFunding, InstrumentId, InstrumentKind, InstrumentLeverage,
    IsolatedFill, IsolatedMargin, IsolatedSettlement, KillSwitchActionFilter, KillSwitchMode,
    Leverage, LinearMarginTier, LinearTierTable, LiquidationPrice, LiquidationPriceSource,
    LiquidationQuery, LuldBreaker, MAX_COMMON_RATE_DENOMINATOR, MarginBucket, MarginMode,
    MarginOracle, MarginQuery, MarginRate, MarginResult, MarketState, NewOrderInput,
    OpenInterestBook, OpenInterestConfig, OpenInterestData, OpenInterestSource, OpenInterestUnit,
    OpenInterestUsage, OpenOrderLimit, OpenOrderSchedule, OptionBuybackPolicy, OrderCheckInput,
    OrderId, OrderLimits, OrderShape, OtrConfig, PoolId, PoolValuation, PositionEntry,
    PreTradeGate, PriceBand, PriceSource, PrivilegedCap, PrivilegedOrigin, ProportionalFeeModel,
    QuotaAction, QuotaActionClass, RISK_MONITOR_MAX_ACTIONS, RationalMarginTier, ReduceOnlyCause,
    ReduceOnlyCauses, ReferencePriceLimits, ReferenceQuote, RejectReason, ReplayToken,
    ReportedCredit, RestingOrderExposure, RingSlidingWindow, RiskAction, RiskContext, RiskError,
    RiskMonitor, RiskMonitorConfig, RiskVerdict, ScaledTokenBucket, ScopeAggregateThresholds,
    ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, ScopeThresholdList, SellFeeBound,
    Side, StrategyId, StrictCashDefaultPolicy, TimedPrice, TimestampNs, UnderlyingCappedFeeModel,
    UnderlyingId, VenueId, ZeroFeeModel, adl_indicator, check_account_position_limit, check_otr,
    check_price_band_and_freshness, check_reference_prices, compute_order_notional,
    compute_order_risk_terms, is_per_instrument_reducing, is_risk_reducing_input,
    per_lot_mark_delta_and_principal,
};

#[cfg(feature = "decimal")]
pub use risk_portfolio::{
    BudgetUsage, Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals,
    MissingStressInput, PerUnderlyingGreeksLimits, PortfolioGreeks, QuantityGrid, RhoPerRatePoint,
    SizingBinding, SizingBudget, SizingDecision, StressBudgetApproval, StressEngine, StressMode,
    StressPosition, StressReport, StressScenario, ThetaPerDay, UnderlyingGreeksLimits,
    UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, VenueExposure, VenueExposureLimits, Volga,
    check_days_to_liquidate, check_oi_concentration, check_venue_exposure,
    largest_tradable_quantity,
};

#[cfg(feature = "decimal")]
pub use rust_decimal::Decimal;

#[cfg(feature = "margin")]
pub use risk_portfolio::MarginRsOracle;

#[cfg(feature = "analytics")]
pub use risk_analytics::{
    AggregateRevalPricer, AnalyticsError, CovarianceMatrix, DrawdownMetrics, EmpiricalTailReport,
    FHS_DEFAULT_WARMUP_OBS, FullRevalPricer, FullRevalTailReport, GpdFit, ParametricVarReport,
    PositionRevalPricer, RevalPortfolio, RevalPosition, SplitMix64, Xoshiro256PlusPlus,
    cholesky_lower, compute_drawdown_metrics, cornish_fisher_var, evt_var_es, ewma_covariance,
    filtered_historical_full_reval_var_es, filtered_historical_returns, filtered_historical_var_es,
    filtered_historical_var_es_with_warmup, fit_gpd_pot, historical_full_reval_var_es,
    historical_var_es, kelly_weights, ledoit_wolf_constant_correlation,
    ledoit_wolf_scaled_identity, monte_carlo_var_es, norm_inv_cdf, norm_pdf, parametric_var_es,
    project_psd_jacobi, risk_parity_weights, sample_covariance, volatility_target_scale,
};
