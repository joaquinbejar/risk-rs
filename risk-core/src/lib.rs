//! Deterministic, sans-I/O integer pre-trade and transactional admission risk core.
//!
//! `risk-core` forbids `unsafe` code, performs no I/O, reads no wall clocks, and
//! bans floating-point arithmetic (`[lints.clippy] float_arithmetic = "deny"`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adl;
pub mod admission;
pub mod gate;
pub mod incremental;
pub mod kill_switch;
pub mod limits;
pub mod prelude;
pub mod rate_limit;
pub mod traits;
pub mod types;

pub use adl::{
    AdlAlert, AdlExposure, AdlFormula, AdlIndex, AdlIndicator, AdlMonitor, AdlMonitorConfig,
    AdlRaisedPosition, AdlThreshold, AdlThresholds, AdlUpdate, adl_indicator,
};
pub use admission::{
    AccountOpenInterestCapacity, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    AdmissionHold, BucketMargin, CommitOutcome, ExposureAddingOrder, FundingBook, HoldToken,
    OpenInterestBook, OpenInterestConfig, OpenInterestData, OpenInterestSource, OpenInterestUnit,
    OpenInterestUsage, PrivilegedCap, ReplayToken,
};
pub use gate::{
    HierarchicalGate, PreTradeGate, is_per_instrument_reducing, is_risk_reducing_input,
};
pub use incremental::{
    CacheStats, DenseScenarioCache, DenseScenarioConfig, FundingTerms, IncrementalAccountCache,
    InstrumentFunding, InstrumentLeverage, Leverage, LinearMarginTier, LinearTierTable,
    MAX_COMMON_RATE_DENOMINATOR, MarginRate, RationalMarginTier, compute_order_risk_terms,
    per_lot_mark_delta_and_principal,
};
pub use kill_switch::{RISK_MONITOR_MAX_ACTIONS, RiskAction, RiskMonitor, RiskMonitorConfig};
pub use limits::{
    BorrowTracker, CompiledScopeRule, EffectiveOrderRule, LuldBreaker, MarketState, OpenOrderLimit,
    OpenOrderSchedule, PriceBand, ReduceOnlyCause, ReduceOnlyCauses, ReferencePriceLimits,
    ScopeAggregateThresholds, ScopeLimits, ScopeOrderLedger, ScopeThresholdList,
    check_account_position_limit, check_price_band_and_freshness, check_reference_prices,
    compute_order_notional,
};
pub use rate_limit::{
    ACTION_QUOTA_TRACKED_EVENTS, ActionQuota, ActionQuotaConfig, ActionQuotaReport,
    ActionQuotaStatus, BucketedSlidingWindow, OtrConfig, QuotaAction, QuotaActionClass,
    ReportedCredit, RingSlidingWindow, ScaledTokenBucket, check_otr,
};
pub use traits::{
    AccountExposureView, FeeModel, FeeScheduleIdentity, LiquidationPrice, LiquidationPriceSource,
    LiquidationQuery, MarginOracle, MarginQuery, MarginResult, PriceSource, ProportionalFeeModel,
    RestingOrderExposure, ScopeExposureView, UnderlyingCappedFeeModel, ZeroFeeModel,
};
pub use types::{
    AccountId, AssetId, CollateralPool, FeeTreatment, FillSubsetSemantics, FundingConfig,
    FundingData, FundingPaid, FundingPaidLimit, FundingPaidMode, FundingPayment, FundingRate,
    InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin, IsolatedSettlement,
    KillSwitchActionFilter, KillSwitchMode, MarginBucket, MarginMode, NewOrderInput,
    OptionBuybackPolicy, OrderCheckInput, OrderId, OrderLimits, OrderShape, PoolId, PoolValuation,
    PositionEntry, PrivilegedOrigin, ReferenceQuote, RejectReason, RiskContext, RiskError,
    RiskVerdict, ScopeKey, SellFeeBound, Side, StrategyId, StrictCashDefaultPolicy, TimedPrice,
    TimestampNs, UnderlyingId, VenueId,
};
