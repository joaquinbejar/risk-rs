//! Python bindings for `risk-core`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pyo3::exceptions::{PyResourceWarning, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyByteArray, PyBytes, PyDict, PySequence, PyString};
use risk_core::{
    AccountExposureView, AccountId, AccountOpenInterestCapacity, AdmissionEngine, AdmissionGate,
    AdmissionGateConfig, AdmissionHold, AssetId, BorrowTracker, BucketedSlidingWindow,
    CollateralPool, CommitOutcome, CompiledScopeRule, FeeModel, FeeTreatment, FillSubsetSemantics,
    HierarchicalGate, HoldToken, InstrumentId, InstrumentKind, IsolatedMargin,
    KillSwitchActionFilter, KillSwitchMode, Leverage, LinearMarginTier, LinearTierTable,
    LiquidationPriceSource, LuldBreaker, MarginBucket, MarginOracle, MarginQuery, MarginRate,
    MarginResult, NewOrderInput, OpenInterestData, OpenOrderLimit, OpenOrderSchedule,
    OptionBuybackPolicy, OrderCheckInput, OrderId, OrderLimits, OrderShape, OtrConfig, PoolId,
    PoolValuation, PositionEntry, PreTradeGate, PriceBand, PriceSource, PrivilegedCap,
    PrivilegedOrigin, ProportionalFeeModel, RISK_MONITOR_MAX_ACTIONS, RationalMarginTier,
    ReferencePriceLimits, ReferenceQuote, RejectReason, ReplayToken, RestingOrderExposure,
    RingSlidingWindow, RiskAction, RiskContext, RiskError, RiskMonitor, RiskMonitorConfig,
    RiskVerdict, ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView, ScopeKey,
    ScopeLimits, ScopeOrderLedger, SellFeeBound, Side, StrategyId, StrictCashDefaultPolicy,
    TimedPrice, TimestampNs, UnderlyingCappedFeeModel, UnderlyingId, VenueId, ZeroFeeModel,
    check_account_position_limit, check_otr, check_price_band_and_freshness,
    check_reference_prices, compute_order_notional, is_per_instrument_reducing,
    is_risk_reducing_input,
};

use crate::errors::{
    FeeModelError, HoldError, HoldTableFullError, HostViewError, InvalidInputError,
    MarginOracleError, PrivilegedCapError, risk_error_to_py,
};
use crate::funding::{
    PyFundingConfig, PyFundingData, PyFundingPaid, PyFundingPayment, PyFundingTerms,
};
use crate::isolated::{
    PyBucketMargin, PyIsolatedFill, PyIsolatedMargin, PyIsolatedSettlement, PyMarginBucket,
    PyMarginMode, or_verdict, verdict,
};
use crate::liquidation::PyPrices;
use crate::market::{self, PyExposureAddingOrder, PyReduceOnlyCause};
use crate::open_interest::{PyOpenInterestConfig, PyOpenInterestUsage};

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

#[pyclass(
    name = "Side",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PySide {
    Buy = 0,
    Sell = 1,
}

impl From<PySide> for Side {
    fn from(v: PySide) -> Self {
        match v {
            PySide::Buy => Side::Buy,
            PySide::Sell => Side::Sell,
        }
    }
}

impl From<Side> for PySide {
    fn from(v: Side) -> Self {
        match v {
            Side::Buy => PySide::Buy,
            Side::Sell => PySide::Sell,
        }
    }
}

#[pymethods]
impl PySide {
    fn __repr__(&self) -> &'static str {
        match self {
            PySide::Buy => "Side.Buy",
            PySide::Sell => "Side.Sell",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "InstrumentKind",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyInstrumentKind {
    Spot = 0,
    LinearFutureOrPerp = 1,
    Option = 2,
}

impl From<PyInstrumentKind> for InstrumentKind {
    fn from(v: PyInstrumentKind) -> Self {
        match v {
            PyInstrumentKind::Spot => InstrumentKind::Spot,
            PyInstrumentKind::LinearFutureOrPerp => InstrumentKind::LinearFutureOrPerp,
            PyInstrumentKind::Option => InstrumentKind::Option,
        }
    }
}

impl From<InstrumentKind> for PyInstrumentKind {
    fn from(v: InstrumentKind) -> Self {
        match v {
            InstrumentKind::Spot => PyInstrumentKind::Spot,
            InstrumentKind::LinearFutureOrPerp => PyInstrumentKind::LinearFutureOrPerp,
            InstrumentKind::Option => PyInstrumentKind::Option,
        }
    }
}

#[pymethods]
impl PyInstrumentKind {
    fn __repr__(&self) -> &'static str {
        match self {
            PyInstrumentKind::Spot => "InstrumentKind.Spot",
            PyInstrumentKind::LinearFutureOrPerp => "InstrumentKind.LinearFutureOrPerp",
            PyInstrumentKind::Option => "InstrumentKind.Option",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "KillSwitchMode",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyKillSwitchMode {
    Active = 0,
    ReduceOnly = 1,
    Halted = 2,
}

impl From<PyKillSwitchMode> for KillSwitchMode {
    fn from(v: PyKillSwitchMode) -> Self {
        match v {
            PyKillSwitchMode::Active => KillSwitchMode::Active,
            PyKillSwitchMode::ReduceOnly => KillSwitchMode::ReduceOnly,
            PyKillSwitchMode::Halted => KillSwitchMode::Halted,
        }
    }
}

impl From<KillSwitchMode> for PyKillSwitchMode {
    fn from(v: KillSwitchMode) -> Self {
        match v {
            KillSwitchMode::Active => PyKillSwitchMode::Active,
            KillSwitchMode::ReduceOnly => PyKillSwitchMode::ReduceOnly,
            KillSwitchMode::Halted => PyKillSwitchMode::Halted,
        }
    }
}

#[pymethods]
impl PyKillSwitchMode {
    fn stricter(&self, other: Self) -> Self {
        KillSwitchMode::from(*self)
            .stricter(KillSwitchMode::from(other))
            .into()
    }

    fn __repr__(&self) -> &'static str {
        match self {
            PyKillSwitchMode::Active => "KillSwitchMode.Active",
            PyKillSwitchMode::ReduceOnly => "KillSwitchMode.ReduceOnly",
            PyKillSwitchMode::Halted => "KillSwitchMode.Halted",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "PrivilegedOrigin",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyPrivilegedOrigin {
    LiquidationCloseout = 0,
    AdlForcedMatch = 1,
    AdminIntervention = 2,
}

impl From<PyPrivilegedOrigin> for PrivilegedOrigin {
    fn from(v: PyPrivilegedOrigin) -> Self {
        match v {
            PyPrivilegedOrigin::LiquidationCloseout => PrivilegedOrigin::LiquidationCloseout,
            PyPrivilegedOrigin::AdlForcedMatch => PrivilegedOrigin::AdlForcedMatch,
            PyPrivilegedOrigin::AdminIntervention => PrivilegedOrigin::AdminIntervention,
        }
    }
}

#[pymethods]
impl PyPrivilegedOrigin {
    fn __repr__(&self) -> &'static str {
        match self {
            PyPrivilegedOrigin::LiquidationCloseout => "PrivilegedOrigin.LiquidationCloseout",
            PyPrivilegedOrigin::AdlForcedMatch => "PrivilegedOrigin.AdlForcedMatch",
            PyPrivilegedOrigin::AdminIntervention => "PrivilegedOrigin.AdminIntervention",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "FillSubsetSemantics",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyFillSubsetSemantics {
    WorstCaseFillSubset = 0,
    AllOrdersFilled = 1,
}

impl From<PyFillSubsetSemantics> for FillSubsetSemantics {
    fn from(v: PyFillSubsetSemantics) -> Self {
        match v {
            PyFillSubsetSemantics::WorstCaseFillSubset => FillSubsetSemantics::WorstCaseFillSubset,
            PyFillSubsetSemantics::AllOrdersFilled => FillSubsetSemantics::AllOrdersFilled,
        }
    }
}

impl From<FillSubsetSemantics> for PyFillSubsetSemantics {
    fn from(v: FillSubsetSemantics) -> Self {
        match v {
            FillSubsetSemantics::WorstCaseFillSubset => PyFillSubsetSemantics::WorstCaseFillSubset,
            FillSubsetSemantics::AllOrdersFilled => PyFillSubsetSemantics::AllOrdersFilled,
        }
    }
}

#[pymethods]
impl PyFillSubsetSemantics {
    fn __repr__(&self) -> &'static str {
        match self {
            PyFillSubsetSemantics::WorstCaseFillSubset => "FillSubsetSemantics.WorstCaseFillSubset",
            PyFillSubsetSemantics::AllOrdersFilled => "FillSubsetSemantics.AllOrdersFilled",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "FeeTreatment",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyFeeTreatment {
    RestingFeesIncluded = 0,
    Adr0014 = 1,
}

impl From<PyFeeTreatment> for FeeTreatment {
    fn from(v: PyFeeTreatment) -> Self {
        match v {
            PyFeeTreatment::RestingFeesIncluded => FeeTreatment::RestingFeesIncluded,
            PyFeeTreatment::Adr0014 => FeeTreatment::Adr0014,
        }
    }
}

impl From<FeeTreatment> for PyFeeTreatment {
    fn from(v: FeeTreatment) -> Self {
        match v {
            FeeTreatment::RestingFeesIncluded => PyFeeTreatment::RestingFeesIncluded,
            FeeTreatment::Adr0014 => PyFeeTreatment::Adr0014,
        }
    }
}

#[pymethods]
impl PyFeeTreatment {
    fn __repr__(&self) -> &'static str {
        match self {
            PyFeeTreatment::RestingFeesIncluded => "FeeTreatment.RestingFeesIncluded",
            PyFeeTreatment::Adr0014 => "FeeTreatment.Adr0014",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "SellFeeBound",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PySellFeeBound {
    NonIncreasing = 0,
    BoundedByNotionalDelta = 1,
    RequiresCertifiedIntervalBound = 2,
}

impl From<SellFeeBound> for PySellFeeBound {
    fn from(v: SellFeeBound) -> Self {
        match v {
            SellFeeBound::NonIncreasing => PySellFeeBound::NonIncreasing,
            SellFeeBound::BoundedByNotionalDelta => PySellFeeBound::BoundedByNotionalDelta,
            SellFeeBound::RequiresCertifiedIntervalBound => {
                PySellFeeBound::RequiresCertifiedIntervalBound
            }
        }
    }
}

impl From<PySellFeeBound> for SellFeeBound {
    fn from(v: PySellFeeBound) -> Self {
        match v {
            PySellFeeBound::NonIncreasing => SellFeeBound::NonIncreasing,
            PySellFeeBound::BoundedByNotionalDelta => SellFeeBound::BoundedByNotionalDelta,
            PySellFeeBound::RequiresCertifiedIntervalBound => {
                SellFeeBound::RequiresCertifiedIntervalBound
            }
        }
    }
}

#[pymethods]
impl PySellFeeBound {
    fn __repr__(&self) -> &'static str {
        match self {
            PySellFeeBound::NonIncreasing => "SellFeeBound.NonIncreasing",
            PySellFeeBound::BoundedByNotionalDelta => "SellFeeBound.BoundedByNotionalDelta",
            PySellFeeBound::RequiresCertifiedIntervalBound => {
                "SellFeeBound.RequiresCertifiedIntervalBound"
            }
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "KillSwitchActionFilter",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyKillSwitchActionFilter {
    RiskIncreasingOnly = 0,
    All = 1,
}

impl From<KillSwitchActionFilter> for PyKillSwitchActionFilter {
    fn from(v: KillSwitchActionFilter) -> Self {
        match v {
            KillSwitchActionFilter::RiskIncreasingOnly => {
                PyKillSwitchActionFilter::RiskIncreasingOnly
            }
            KillSwitchActionFilter::All => PyKillSwitchActionFilter::All,
        }
    }
}

#[pymethods]
impl PyKillSwitchActionFilter {
    fn __repr__(&self) -> &'static str {
        match self {
            PyKillSwitchActionFilter::RiskIncreasingOnly => {
                "KillSwitchActionFilter.RiskIncreasingOnly"
            }
            PyKillSwitchActionFilter::All => "KillSwitchActionFilter.All",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "StrictCashDefaultPolicy",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyStrictCashDefaultPolicy {
    AllowPrivilegedOnly = 0,
    AllowInReduceOnly = 1,
    DenyAlways = 2,
}

impl From<PyStrictCashDefaultPolicy> for StrictCashDefaultPolicy {
    fn from(v: PyStrictCashDefaultPolicy) -> Self {
        match v {
            PyStrictCashDefaultPolicy::AllowPrivilegedOnly => {
                StrictCashDefaultPolicy::AllowPrivilegedOnly
            }
            PyStrictCashDefaultPolicy::AllowInReduceOnly => {
                StrictCashDefaultPolicy::AllowInReduceOnly
            }
            PyStrictCashDefaultPolicy::DenyAlways => StrictCashDefaultPolicy::DenyAlways,
        }
    }
}

impl From<StrictCashDefaultPolicy> for PyStrictCashDefaultPolicy {
    fn from(v: StrictCashDefaultPolicy) -> Self {
        match v {
            StrictCashDefaultPolicy::AllowPrivilegedOnly => {
                PyStrictCashDefaultPolicy::AllowPrivilegedOnly
            }
            StrictCashDefaultPolicy::AllowInReduceOnly => {
                PyStrictCashDefaultPolicy::AllowInReduceOnly
            }
            StrictCashDefaultPolicy::DenyAlways => PyStrictCashDefaultPolicy::DenyAlways,
        }
    }
}

#[pymethods]
impl PyStrictCashDefaultPolicy {
    fn __repr__(&self) -> &'static str {
        match self {
            PyStrictCashDefaultPolicy::AllowPrivilegedOnly => {
                "StrictCashDefaultPolicy.AllowPrivilegedOnly"
            }
            PyStrictCashDefaultPolicy::AllowInReduceOnly => {
                "StrictCashDefaultPolicy.AllowInReduceOnly"
            }
            PyStrictCashDefaultPolicy::DenyAlways => "StrictCashDefaultPolicy.DenyAlways",
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

#[pyclass(
    name = "OptionBuybackPolicy",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOptionBuybackPolicy {
    pub(crate) inner: OptionBuybackPolicy,
}

#[pymethods]
impl PyOptionBuybackPolicy {
    #[classattr]
    #[allow(non_snake_case)]
    fn CollateralDelta() -> Self {
        Self {
            inner: OptionBuybackPolicy::CollateralDelta,
        }
    }

    #[classattr]
    #[allow(non_snake_case)]
    fn PerInstrumentExemption() -> Self {
        Self {
            inner: OptionBuybackPolicy::PerInstrumentExemption,
        }
    }

    #[staticmethod]
    fn collateral_delta() -> Self {
        Self {
            inner: OptionBuybackPolicy::CollateralDelta,
        }
    }

    #[staticmethod]
    #[pyo3(signature = (policy = PyStrictCashDefaultPolicy::AllowPrivilegedOnly))]
    fn strict_cash(policy: PyStrictCashDefaultPolicy) -> Self {
        Self {
            inner: OptionBuybackPolicy::StrictCash(policy.into()),
        }
    }

    #[staticmethod]
    fn per_instrument_exemption() -> Self {
        Self {
            inner: OptionBuybackPolicy::PerInstrumentExemption,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }

    fn __str__(&self) -> String {
        self.__repr__()
    }
}

#[pyclass(
    name = "RejectReason",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyRejectReason {
    ZeroQuantity = 1,
    KillSwitchHalted = 2,
    ReduceOnlyRequired = 3,
    OrderQtyExceeded = 4,
    PositionLimitExceeded = 5,
    MaxOpenOrdersExceeded = 6,
    ArithmeticOverflow = 7,
    OrderNotionalExceeded = 8,
    GrossNotionalExceeded = 9,
    NetNotionalExceeded = 10,
    LeverageExceeded = 11,
    RateLimitExceeded = 12,
    OtrLimitExceeded = 13,
    PriceBandExceeded = 14,
    CircuitBreakerTripped = 15,
    StaleMarketData = 16,
    LookAheadMarketData = 17,
    ShortLocateInsufficient = 18,
    InsufficientCollateral = 19,
    InsufficientCash = 20,
    GreeksLimitExceeded = 21,
    ConcentrationLimitExceeded = 22,
    StressBudgetExceeded = 23,
    FeeUncertified = 24,
    InvalidState = 25,
    InstrumentRestricted = 26,
    LeverageAboveMaximum = 27,
    InstrumentPoolUnassigned = 29,
    PoolValuationMissing = 30,
    CollateralPoolMismatch = 31,
    ActionQuotaExceeded = 35,
    OpenOrderLimitExceeded = 36,
    ProtectiveOrderLimitExceeded = 37,
    OraclePriceMissing = 38,
    MarkPriceMissing = 39,
    LookAheadOraclePrice = 40,
    LookAheadMarkPrice = 41,
    StaleOraclePrice = 42,
    StaleMarkPrice = 43,
    MarkOracleBandExceeded = 44,
    OracleBandExceeded = 45,
    MarkBandExceeded = 46,
    ReduceOnlySessionClosed = 48,
    ReduceOnlyVenueNotice = 49,
    ReduceOnlyRulesExpired = 50,
    ReduceOnlyHostDefined = 51,
    OpenInterestCapExceeded = 54,
    OpenInterestDataUnavailable = 55,
    OpenInterestDataFromFuture = 56,
    MarginModeInUse = 57,
    MarginModeUnsupported = 58,
    IsolatedWithdrawalNotAllowed = 59,
    IsolatedMarginInsufficient = 60,
    LiquidationTooClose = 61,
    LiquidationPriceUnknown = 62,
    BeyondLiquidationPrice = 63,
    FundingRateExceeded = 64,
    FundingPaidExceeded = 65,
    StaleFundingRate = 66,
    LookAheadFundingRate = 67,
}

impl From<RejectReason> for PyRejectReason {
    fn from(r: RejectReason) -> Self {
        match r {
            RejectReason::ZeroQuantity => Self::ZeroQuantity,
            RejectReason::KillSwitchHalted => Self::KillSwitchHalted,
            RejectReason::ReduceOnlyRequired => Self::ReduceOnlyRequired,
            RejectReason::OrderQtyExceeded => Self::OrderQtyExceeded,
            RejectReason::PositionLimitExceeded => Self::PositionLimitExceeded,
            RejectReason::MaxOpenOrdersExceeded => Self::MaxOpenOrdersExceeded,
            RejectReason::ArithmeticOverflow => Self::ArithmeticOverflow,
            RejectReason::OrderNotionalExceeded => Self::OrderNotionalExceeded,
            RejectReason::GrossNotionalExceeded => Self::GrossNotionalExceeded,
            RejectReason::NetNotionalExceeded => Self::NetNotionalExceeded,
            RejectReason::LeverageExceeded => Self::LeverageExceeded,
            RejectReason::RateLimitExceeded => Self::RateLimitExceeded,
            RejectReason::OtrLimitExceeded => Self::OtrLimitExceeded,
            RejectReason::PriceBandExceeded => Self::PriceBandExceeded,
            RejectReason::CircuitBreakerTripped => Self::CircuitBreakerTripped,
            RejectReason::StaleMarketData => Self::StaleMarketData,
            RejectReason::LookAheadMarketData => Self::LookAheadMarketData,
            RejectReason::ShortLocateInsufficient => Self::ShortLocateInsufficient,
            RejectReason::InsufficientCollateral => Self::InsufficientCollateral,
            RejectReason::InsufficientCash => Self::InsufficientCash,
            RejectReason::GreeksLimitExceeded => Self::GreeksLimitExceeded,
            RejectReason::ConcentrationLimitExceeded => Self::ConcentrationLimitExceeded,
            RejectReason::StressBudgetExceeded => Self::StressBudgetExceeded,
            RejectReason::FeeUncertified => Self::FeeUncertified,
            RejectReason::InvalidState => Self::InvalidState,
            RejectReason::InstrumentRestricted => Self::InstrumentRestricted,
            RejectReason::LeverageAboveMaximum => Self::LeverageAboveMaximum,
            RejectReason::InstrumentPoolUnassigned => Self::InstrumentPoolUnassigned,
            RejectReason::PoolValuationMissing => Self::PoolValuationMissing,
            RejectReason::CollateralPoolMismatch => Self::CollateralPoolMismatch,
            RejectReason::ActionQuotaExceeded => Self::ActionQuotaExceeded,
            RejectReason::OpenOrderLimitExceeded => Self::OpenOrderLimitExceeded,
            RejectReason::ProtectiveOrderLimitExceeded => Self::ProtectiveOrderLimitExceeded,
            RejectReason::OraclePriceMissing => Self::OraclePriceMissing,
            RejectReason::MarkPriceMissing => Self::MarkPriceMissing,
            RejectReason::LookAheadOraclePrice => Self::LookAheadOraclePrice,
            RejectReason::LookAheadMarkPrice => Self::LookAheadMarkPrice,
            RejectReason::StaleOraclePrice => Self::StaleOraclePrice,
            RejectReason::StaleMarkPrice => Self::StaleMarkPrice,
            RejectReason::MarkOracleBandExceeded => Self::MarkOracleBandExceeded,
            RejectReason::OracleBandExceeded => Self::OracleBandExceeded,
            RejectReason::MarkBandExceeded => Self::MarkBandExceeded,
            RejectReason::ReduceOnlySessionClosed => Self::ReduceOnlySessionClosed,
            RejectReason::ReduceOnlyVenueNotice => Self::ReduceOnlyVenueNotice,
            RejectReason::ReduceOnlyRulesExpired => Self::ReduceOnlyRulesExpired,
            RejectReason::ReduceOnlyHostDefined => Self::ReduceOnlyHostDefined,
            RejectReason::OpenInterestCapExceeded => Self::OpenInterestCapExceeded,
            RejectReason::OpenInterestDataUnavailable => Self::OpenInterestDataUnavailable,
            RejectReason::OpenInterestDataFromFuture => Self::OpenInterestDataFromFuture,
            RejectReason::MarginModeInUse => Self::MarginModeInUse,
            RejectReason::MarginModeUnsupported => Self::MarginModeUnsupported,
            RejectReason::IsolatedWithdrawalNotAllowed => Self::IsolatedWithdrawalNotAllowed,
            RejectReason::IsolatedMarginInsufficient => Self::IsolatedMarginInsufficient,
            RejectReason::LiquidationTooClose => Self::LiquidationTooClose,
            RejectReason::LiquidationPriceUnknown => Self::LiquidationPriceUnknown,
            RejectReason::BeyondLiquidationPrice => Self::BeyondLiquidationPrice,
            RejectReason::FundingRateExceeded => Self::FundingRateExceeded,
            RejectReason::FundingPaidExceeded => Self::FundingPaidExceeded,
            RejectReason::StaleFundingRate => Self::StaleFundingRate,
            RejectReason::LookAheadFundingRate => Self::LookAheadFundingRate,
        }
    }
}

impl From<PyRejectReason> for RejectReason {
    fn from(r: PyRejectReason) -> Self {
        match r {
            PyRejectReason::ZeroQuantity => Self::ZeroQuantity,
            PyRejectReason::KillSwitchHalted => Self::KillSwitchHalted,
            PyRejectReason::ReduceOnlyRequired => Self::ReduceOnlyRequired,
            PyRejectReason::OrderQtyExceeded => Self::OrderQtyExceeded,
            PyRejectReason::PositionLimitExceeded => Self::PositionLimitExceeded,
            PyRejectReason::MaxOpenOrdersExceeded => Self::MaxOpenOrdersExceeded,
            PyRejectReason::ArithmeticOverflow => Self::ArithmeticOverflow,
            PyRejectReason::OrderNotionalExceeded => Self::OrderNotionalExceeded,
            PyRejectReason::GrossNotionalExceeded => Self::GrossNotionalExceeded,
            PyRejectReason::NetNotionalExceeded => Self::NetNotionalExceeded,
            PyRejectReason::LeverageExceeded => Self::LeverageExceeded,
            PyRejectReason::RateLimitExceeded => Self::RateLimitExceeded,
            PyRejectReason::OtrLimitExceeded => Self::OtrLimitExceeded,
            PyRejectReason::PriceBandExceeded => Self::PriceBandExceeded,
            PyRejectReason::CircuitBreakerTripped => Self::CircuitBreakerTripped,
            PyRejectReason::StaleMarketData => Self::StaleMarketData,
            PyRejectReason::LookAheadMarketData => Self::LookAheadMarketData,
            PyRejectReason::ShortLocateInsufficient => Self::ShortLocateInsufficient,
            PyRejectReason::InsufficientCollateral => Self::InsufficientCollateral,
            PyRejectReason::InsufficientCash => Self::InsufficientCash,
            PyRejectReason::GreeksLimitExceeded => Self::GreeksLimitExceeded,
            PyRejectReason::ConcentrationLimitExceeded => Self::ConcentrationLimitExceeded,
            PyRejectReason::StressBudgetExceeded => Self::StressBudgetExceeded,
            PyRejectReason::FeeUncertified => Self::FeeUncertified,
            PyRejectReason::InvalidState => Self::InvalidState,
            PyRejectReason::InstrumentRestricted => Self::InstrumentRestricted,
            PyRejectReason::LeverageAboveMaximum => Self::LeverageAboveMaximum,
            PyRejectReason::InstrumentPoolUnassigned => Self::InstrumentPoolUnassigned,
            PyRejectReason::PoolValuationMissing => Self::PoolValuationMissing,
            PyRejectReason::CollateralPoolMismatch => Self::CollateralPoolMismatch,
            PyRejectReason::ActionQuotaExceeded => Self::ActionQuotaExceeded,
            PyRejectReason::OpenOrderLimitExceeded => Self::OpenOrderLimitExceeded,
            PyRejectReason::ProtectiveOrderLimitExceeded => Self::ProtectiveOrderLimitExceeded,
            PyRejectReason::OraclePriceMissing => Self::OraclePriceMissing,
            PyRejectReason::MarkPriceMissing => Self::MarkPriceMissing,
            PyRejectReason::LookAheadOraclePrice => Self::LookAheadOraclePrice,
            PyRejectReason::LookAheadMarkPrice => Self::LookAheadMarkPrice,
            PyRejectReason::StaleOraclePrice => Self::StaleOraclePrice,
            PyRejectReason::StaleMarkPrice => Self::StaleMarkPrice,
            PyRejectReason::MarkOracleBandExceeded => Self::MarkOracleBandExceeded,
            PyRejectReason::OracleBandExceeded => Self::OracleBandExceeded,
            PyRejectReason::MarkBandExceeded => Self::MarkBandExceeded,
            PyRejectReason::ReduceOnlySessionClosed => Self::ReduceOnlySessionClosed,
            PyRejectReason::ReduceOnlyVenueNotice => Self::ReduceOnlyVenueNotice,
            PyRejectReason::ReduceOnlyRulesExpired => Self::ReduceOnlyRulesExpired,
            PyRejectReason::ReduceOnlyHostDefined => Self::ReduceOnlyHostDefined,
            PyRejectReason::OpenInterestCapExceeded => Self::OpenInterestCapExceeded,
            PyRejectReason::OpenInterestDataUnavailable => Self::OpenInterestDataUnavailable,
            PyRejectReason::OpenInterestDataFromFuture => Self::OpenInterestDataFromFuture,
            PyRejectReason::MarginModeInUse => Self::MarginModeInUse,
            PyRejectReason::MarginModeUnsupported => Self::MarginModeUnsupported,
            PyRejectReason::IsolatedWithdrawalNotAllowed => Self::IsolatedWithdrawalNotAllowed,
            PyRejectReason::IsolatedMarginInsufficient => Self::IsolatedMarginInsufficient,
            PyRejectReason::LiquidationTooClose => Self::LiquidationTooClose,
            PyRejectReason::LiquidationPriceUnknown => Self::LiquidationPriceUnknown,
            PyRejectReason::BeyondLiquidationPrice => Self::BeyondLiquidationPrice,
            PyRejectReason::FundingRateExceeded => Self::FundingRateExceeded,
            PyRejectReason::FundingPaidExceeded => Self::FundingPaidExceeded,
            PyRejectReason::StaleFundingRate => Self::StaleFundingRate,
            PyRejectReason::LookAheadFundingRate => Self::LookAheadFundingRate,
        }
    }
}

#[pymethods]
impl PyRejectReason {
    fn __repr__(&self) -> String {
        format!("RejectReason.{:?}", RejectReason::from(*self))
    }

    fn __str__(&self) -> String {
        format!("{:?}", RejectReason::from(*self))
    }
}

#[pyclass(
    name = "CommitOutcome",
    module = "risk_rs._risk_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PyCommitOutcome {
    Committed = 0,
    RolledBackStale = 1,
    RolledBackResizeTargetMissing = 2,
    RolledBackDuplicateOrderId = 3,
}

impl From<CommitOutcome> for PyCommitOutcome {
    fn from(o: CommitOutcome) -> Self {
        match o {
            CommitOutcome::Committed => Self::Committed,
            CommitOutcome::RolledBackStale => Self::RolledBackStale,
            CommitOutcome::RolledBackResizeTargetMissing => Self::RolledBackResizeTargetMissing,
            CommitOutcome::RolledBackDuplicateOrderId => Self::RolledBackDuplicateOrderId,
        }
    }
}

#[pymethods]
impl PyCommitOutcome {
    fn __repr__(&self) -> &'static str {
        match self {
            PyCommitOutcome::Committed => "CommitOutcome.Committed",
            PyCommitOutcome::RolledBackStale => "CommitOutcome.RolledBackStale",
            PyCommitOutcome::RolledBackResizeTargetMissing => {
                "CommitOutcome.RolledBackResizeTargetMissing"
            }
            PyCommitOutcome::RolledBackDuplicateOrderId => {
                "CommitOutcome.RolledBackDuplicateOrderId"
            }
        }
    }

    fn __str__(&self) -> &'static str {
        self.__repr__()
    }
}

// ---------------------------------------------------------------------------
// RiskVerdict (truthiness explicitly forbidden!)
// ---------------------------------------------------------------------------

#[pyclass(
    name = "RiskVerdict",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyRiskVerdict {
    pub(crate) inner: RiskVerdict,
}

impl From<RiskVerdict> for PyRiskVerdict {
    fn from(v: RiskVerdict) -> Self {
        Self { inner: v }
    }
}

impl From<Result<(), RejectReason>> for PyRiskVerdict {
    fn from(res: Result<(), RejectReason>) -> Self {
        match res {
            Ok(()) => Self {
                inner: RiskVerdict::Approved,
            },
            Err(r) => Self {
                inner: RiskVerdict::Rejected(r),
            },
        }
    }
}

#[pymethods]
impl PyRiskVerdict {
    #[new]
    #[pyo3(signature = (approved, reason = None))]
    fn new(approved: bool, reason: Option<PyRejectReason>) -> PyResult<Self> {
        match (approved, reason) {
            (true, None) => Ok(Self {
                inner: RiskVerdict::Approved,
            }),
            (false, Some(r)) => Ok(Self {
                inner: RiskVerdict::Rejected(r.into()),
            }),
            (true, Some(_)) => Err(PyValueError::new_err(
                "approved=True cannot carry a RejectReason",
            )),
            (false, None) => Err(PyValueError::new_err(
                "approved=False requires a RejectReason",
            )),
        }
    }

    #[staticmethod]
    fn approved_verdict() -> Self {
        Self {
            inner: RiskVerdict::Approved,
        }
    }

    #[staticmethod]
    fn rejected(reason: PyRejectReason) -> Self {
        Self {
            inner: RiskVerdict::Rejected(reason.into()),
        }
    }

    #[getter]
    fn approved(&self) -> bool {
        self.inner.is_approved()
    }

    #[getter]
    fn reason(&self) -> Option<PyRejectReason> {
        match self.inner {
            RiskVerdict::Approved => None,
            RiskVerdict::Rejected(r) => Some(r.into()),
        }
    }

    fn is_approved(&self) -> bool {
        self.inner.is_approved()
    }

    fn __bool__(&self) -> PyResult<bool> {
        Err(PyTypeError::new_err(
            "RiskVerdict is not truth-testable; check verdict.approved or verdict.is_approved()",
        ))
    }

    fn __repr__(&self) -> String {
        match self.inner {
            RiskVerdict::Approved => "RiskVerdict(approved=True, reason=None)".to_string(),
            RiskVerdict::Rejected(r) => {
                format!("RiskVerdict(approved=False, reason=RejectReason.{r:?})")
            }
        }
    }

    fn __str__(&self) -> String {
        self.__repr__()
    }
}

// ---------------------------------------------------------------------------
// ScopeKey, RiskContext, Input & Config Structs
// ---------------------------------------------------------------------------

#[pyclass(
    name = "ScopeKey",
    module = "risk_rs._risk_rs",
    eq,
    ord,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PyScopeKey {
    pub(crate) inner: ScopeKey,
}

#[pymethods]
impl PyScopeKey {
    #[classattr]
    #[allow(non_snake_case)]
    fn GLOBAL() -> Self {
        Self {
            inner: ScopeKey::Global,
        }
    }

    #[staticmethod]
    fn global_scope() -> Self {
        Self {
            inner: ScopeKey::Global,
        }
    }

    #[staticmethod]
    fn venue(id: u64) -> Self {
        Self {
            inner: ScopeKey::Venue(VenueId(id)),
        }
    }

    #[staticmethod]
    fn account(id: u64) -> Self {
        Self {
            inner: ScopeKey::Account(AccountId(id)),
        }
    }

    #[staticmethod]
    fn strategy(id: u64) -> Self {
        Self {
            inner: ScopeKey::Strategy(StrategyId(id)),
        }
    }

    #[staticmethod]
    fn underlying(id: u64) -> Self {
        Self {
            inner: ScopeKey::Underlying(UnderlyingId(id)),
        }
    }

    #[staticmethod]
    fn instrument(id: u64) -> Self {
        Self {
            inner: ScopeKey::Instrument(InstrumentId(id)),
        }
    }

    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            ScopeKey::Global => "Global",
            ScopeKey::Venue(_) => "Venue",
            ScopeKey::Account(_) => "Account",
            ScopeKey::Strategy(_) => "Strategy",
            ScopeKey::Underlying(_) => "Underlying",
            ScopeKey::Instrument(_) => "Instrument",
        }
    }

    #[getter]
    fn id(&self) -> Option<u64> {
        match self.inner {
            ScopeKey::Global => None,
            ScopeKey::Venue(v) => Some(v.0),
            ScopeKey::Account(a) => Some(a.0),
            ScopeKey::Strategy(s) => Some(s.0),
            ScopeKey::Underlying(u) => Some(u.0),
            ScopeKey::Instrument(i) => Some(i.0),
        }
    }

    fn __repr__(&self) -> String {
        match self.inner {
            ScopeKey::Global => "ScopeKey.global_scope()".to_string(),
            ScopeKey::Venue(v) => format!("ScopeKey.venue({})", v.0),
            ScopeKey::Account(a) => format!("ScopeKey.account({})", a.0),
            ScopeKey::Strategy(s) => format!("ScopeKey.strategy({})", s.0),
            ScopeKey::Underlying(u) => format!("ScopeKey.underlying({})", u.0),
            ScopeKey::Instrument(i) => format!("ScopeKey.instrument({})", i.0),
        }
    }

    fn __str__(&self) -> String {
        self.__repr__()
    }
}

#[pyclass(
    name = "RiskContext",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyRiskContext {
    pub(crate) inner: RiskContext,
}

#[pymethods]
impl PyRiskContext {
    #[new]
    fn new(venue: u64, account: u64, strategy: u64, underlying: u64, instrument: u64) -> Self {
        Self {
            inner: RiskContext {
                venue: VenueId(venue),
                account: AccountId(account),
                strategy: StrategyId(strategy),
                underlying: UnderlyingId(underlying),
                instrument: InstrumentId(instrument),
            },
        }
    }

    #[getter]
    fn venue(&self) -> u64 {
        self.inner.venue.0
    }

    #[getter]
    fn account(&self) -> u64 {
        self.inner.account.0
    }

    #[getter]
    fn strategy(&self) -> u64 {
        self.inner.strategy.0
    }

    #[getter]
    fn underlying(&self) -> u64 {
        self.inner.underlying.0
    }

    #[getter]
    fn instrument(&self) -> u64 {
        self.inner.instrument.0
    }

    fn scope_chain(&self) -> Vec<PyScopeKey> {
        self.inner
            .scope_chain()
            .into_iter()
            .map(|s| PyScopeKey { inner: s })
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "RiskContext(venue={}, account={}, strategy={}, underlying={}, instrument={})",
            self.inner.venue.0,
            self.inner.account.0,
            self.inner.strategy.0,
            self.inner.underlying.0,
            self.inner.instrument.0
        )
    }
}

#[pyclass(
    name = "OrderLimits",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOrderLimits {
    pub(crate) inner: OrderLimits,
}

#[pymethods]
impl PyOrderLimits {
    #[new]
    #[pyo3(signature = (max_order_qty = None, max_position_abs = None, max_open_orders = None))]
    fn new(
        max_order_qty: Option<u64>,
        max_position_abs: Option<i128>,
        max_open_orders: Option<u32>,
    ) -> Self {
        Self {
            inner: OrderLimits {
                max_order_qty,
                max_position_abs,
                max_open_orders,
            },
        }
    }

    #[getter]
    fn max_order_qty(&self) -> Option<u64> {
        self.inner.max_order_qty
    }

    #[getter]
    fn max_position_abs(&self) -> Option<i128> {
        self.inner.max_position_abs
    }

    #[getter]
    fn max_open_orders(&self) -> Option<u32> {
        self.inner.max_open_orders
    }

    fn __repr__(&self) -> String {
        format!(
            "OrderLimits(max_order_qty={:?}, max_position_abs={:?}, max_open_orders={:?})",
            self.inner.max_order_qty, self.inner.max_position_abs, self.inner.max_open_orders
        )
    }
}

#[pyclass(
    name = "OrderCheckInput",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOrderCheckInput {
    pub(crate) inner: OrderCheckInput,
}

#[pymethods]
impl PyOrderCheckInput {
    #[new]
    #[pyo3(signature = (instrument_id, side, qty, current_position = 0, open_orders = 0, resting_reducing = 0))]
    fn new(
        instrument_id: u64,
        side: PySide,
        qty: u64,
        current_position: i128,
        open_orders: u32,
        resting_reducing: u64,
    ) -> Self {
        Self {
            inner: OrderCheckInput {
                instrument_id,
                side: side.into(),
                qty,
                current_position,
                open_orders,
                resting_reducing,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn qty(&self) -> u64 {
        self.inner.qty
    }

    #[getter]
    fn current_position(&self) -> i128 {
        self.inner.current_position
    }

    #[getter]
    fn open_orders(&self) -> u32 {
        self.inner.open_orders
    }

    #[getter]
    fn resting_reducing(&self) -> u64 {
        self.inner.resting_reducing
    }
}

#[pyclass(
    name = "OrderShape",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOrderShape {
    pub(crate) inner: OrderShape,
}

#[pymethods]
impl PyOrderShape {
    #[new]
    #[pyo3(signature = (side, qty_lots, limit_price_ticks, reduce_only = false, trigger = false))]
    fn new(
        side: PySide,
        qty_lots: u64,
        limit_price_ticks: u128,
        reduce_only: bool,
        trigger: bool,
    ) -> Self {
        Self {
            inner: OrderShape {
                side: side.into(),
                qty_lots,
                limit_price_ticks,
                reduce_only,
                trigger,
            },
        }
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn qty_lots(&self) -> u64 {
        self.inner.qty_lots
    }

    #[getter]
    fn limit_price_ticks(&self) -> u128 {
        self.inner.limit_price_ticks
    }

    #[getter]
    fn reduce_only(&self) -> bool {
        self.inner.reduce_only
    }

    #[getter]
    fn trigger(&self) -> bool {
        self.inner.trigger
    }
}

#[pyclass(
    name = "NewOrderInput",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyNewOrderInput {
    pub(crate) inner: NewOrderInput,
}

#[pymethods]
impl PyNewOrderInput {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        kind,
        side,
        qty_lots,
        limit_price_ticks,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
        mark_price_ticks = 0,
        index_price_ticks = 0,
        tick_size = 1,
        is_cancel = false,
        reduce_only = false,
        trigger = false,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        kind: PyInstrumentKind,
        side: PySide,
        qty_lots: u64,
        limit_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        tick_size: u128,
        is_cancel: bool,
        reduce_only: bool,
        trigger: bool,
    ) -> Self {
        Self {
            inner: NewOrderInput {
                instrument_id: InstrumentId(instrument_id),
                kind: kind.into(),
                side: side.into(),
                qty_lots,
                limit_price_ticks,
                lot_size,
                contract_num,
                contract_den,
                mark_price_ticks,
                index_price_ticks,
                tick_size,
                is_cancel,
                reduce_only,
                trigger,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id.0
    }

    #[getter]
    fn kind(&self) -> PyInstrumentKind {
        self.inner.kind.into()
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn qty_lots(&self) -> u64 {
        self.inner.qty_lots
    }

    #[getter]
    fn limit_price_ticks(&self) -> u128 {
        self.inner.limit_price_ticks
    }

    #[getter]
    fn lot_size(&self) -> u128 {
        self.inner.lot_size
    }

    #[getter]
    fn contract_num(&self) -> u128 {
        self.inner.contract_num
    }

    #[getter]
    fn contract_den(&self) -> u128 {
        self.inner.contract_den
    }

    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.inner.mark_price_ticks
    }

    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }

    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }

    #[getter]
    fn is_cancel(&self) -> bool {
        self.inner.is_cancel
    }

    #[getter]
    fn reduce_only(&self) -> bool {
        self.inner.reduce_only
    }

    #[getter]
    fn trigger(&self) -> bool {
        self.inner.trigger
    }

    #[getter]
    fn is_protective(&self) -> bool {
        self.inner.is_protective()
    }
}

#[pyclass(
    name = "PositionEntry",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyPositionEntry {
    pub(crate) inner: PositionEntry,
}

#[pymethods]
impl PyPositionEntry {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        kind,
        position_lots,
        basis_quanta,
        mark_price_ticks,
        index_price_ticks = 0,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
        tick_size = 1,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        kind: PyInstrumentKind,
        position_lots: i64,
        basis_quanta: i128,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        tick_size: u128,
    ) -> Self {
        Self {
            inner: PositionEntry {
                instrument_id: InstrumentId(instrument_id),
                kind: kind.into(),
                position_lots,
                basis_quanta,
                mark_price_ticks,
                index_price_ticks,
                lot_size,
                contract_num,
                contract_den,
                tick_size,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id.0
    }

    #[getter]
    fn kind(&self) -> PyInstrumentKind {
        self.inner.kind.into()
    }

    #[getter]
    fn position_lots(&self) -> i64 {
        self.inner.position_lots
    }

    #[getter]
    fn basis_quanta(&self) -> i128 {
        self.inner.basis_quanta
    }

    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.inner.mark_price_ticks
    }

    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }

    #[getter]
    fn lot_size(&self) -> u128 {
        self.inner.lot_size
    }

    #[getter]
    fn contract_num(&self) -> u128 {
        self.inner.contract_num
    }

    #[getter]
    fn contract_den(&self) -> u128 {
        self.inner.contract_den
    }

    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }
}

#[pyclass(
    name = "TimedPrice",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyTimedPrice {
    pub(crate) inner: TimedPrice,
}

#[pymethods]
impl PyTimedPrice {
    #[new]
    fn new(price_ticks: u128, timestamp: u64) -> Self {
        Self {
            inner: TimedPrice {
                price_ticks,
                timestamp: TimestampNs(timestamp),
            },
        }
    }

    #[getter]
    fn price_ticks(&self) -> u128 {
        self.inner.price_ticks
    }

    #[getter]
    fn timestamp(&self) -> u64 {
        self.inner.timestamp.0
    }
}

#[pyclass(
    name = "ReferenceQuote",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyReferenceQuote {
    pub(crate) inner: ReferenceQuote,
}

#[pymethods]
impl PyReferenceQuote {
    #[new]
    #[pyo3(signature = (
        index_ticks,
        timestamp,
        mark_ticks = None,
        best_bid_ticks = None,
        best_ask_ticks = None,
        oracle_price = None,
        mark_price = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        index_ticks: u128,
        timestamp: u64,
        mark_ticks: Option<u128>,
        best_bid_ticks: Option<u128>,
        best_ask_ticks: Option<u128>,
        oracle_price: Option<PyTimedPrice>,
        mark_price: Option<PyTimedPrice>,
    ) -> Self {
        Self {
            inner: ReferenceQuote {
                index_ticks,
                mark_ticks,
                best_bid_ticks,
                best_ask_ticks,
                timestamp: TimestampNs(timestamp),
                oracle_price: oracle_price.map(|p| p.inner),
                mark_price: mark_price.map(|p| p.inner),
            },
        }
    }

    #[getter]
    fn index_ticks(&self) -> u128 {
        self.inner.index_ticks
    }

    #[getter]
    fn mark_ticks(&self) -> Option<u128> {
        self.inner.mark_ticks
    }

    #[getter]
    fn best_bid_ticks(&self) -> Option<u128> {
        self.inner.best_bid_ticks
    }

    #[getter]
    fn best_ask_ticks(&self) -> Option<u128> {
        self.inner.best_ask_ticks
    }

    #[getter]
    fn timestamp(&self) -> u64 {
        self.inner.timestamp.0
    }

    #[getter]
    fn oracle_price(&self) -> Option<PyTimedPrice> {
        self.inner.oracle_price.map(|inner| PyTimedPrice { inner })
    }

    #[getter]
    fn mark_price(&self) -> Option<PyTimedPrice> {
        self.inner.mark_price.map(|inner| PyTimedPrice { inner })
    }
}

#[pyclass(
    name = "OtrConfig",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOtrConfig {
    pub(crate) inner: OtrConfig,
}

#[pymethods]
impl PyOtrConfig {
    #[new]
    #[pyo3(signature = (free_allowance = 0, max_ratio = 1, exempt_reduce_only = false))]
    fn new(free_allowance: u64, max_ratio: u64, exempt_reduce_only: bool) -> Self {
        Self {
            inner: OtrConfig {
                free_allowance,
                max_ratio,
                exempt_reduce_only,
            },
        }
    }

    #[getter]
    fn free_allowance(&self) -> u64 {
        self.inner.free_allowance
    }

    #[getter]
    fn max_ratio(&self) -> u64 {
        self.inner.max_ratio
    }

    #[getter]
    fn exempt_reduce_only(&self) -> bool {
        self.inner.exempt_reduce_only
    }
}

#[pyclass(
    name = "OpenOrderSchedule",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOpenOrderSchedule {
    pub(crate) inner: OpenOrderSchedule,
}

#[pymethods]
impl PyOpenOrderSchedule {
    #[new]
    fn new(base: u32, volume_step: u128, cap: u32) -> Self {
        Self {
            inner: OpenOrderSchedule {
                base,
                volume_step,
                cap,
            },
        }
    }

    #[getter]
    fn base(&self) -> u32 {
        self.inner.base
    }

    #[getter]
    fn volume_step(&self) -> u128 {
        self.inner.volume_step
    }

    #[getter]
    fn cap(&self) -> u32 {
        self.inner.cap
    }

    fn limit_at(&self, traded_volume: u128) -> PyResult<u32> {
        self.inner.limit_at(traded_volume).map_err(risk_error_to_py)
    }
}

#[pyclass(
    name = "OpenOrderLimit",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyOpenOrderLimit {
    pub(crate) inner: OpenOrderLimit,
}

#[pymethods]
impl PyOpenOrderLimit {
    #[new]
    #[pyo3(signature = (limit, protective_threshold = None, reserved_slots = 0))]
    fn new(limit: u32, protective_threshold: Option<u32>, reserved_slots: u32) -> Self {
        Self {
            inner: OpenOrderLimit {
                limit,
                protective_threshold,
                reserved_slots,
            },
        }
    }

    #[getter]
    fn limit(&self) -> u32 {
        self.inner.limit
    }

    #[getter]
    fn protective_threshold(&self) -> Option<u32> {
        self.inner.protective_threshold
    }

    #[getter]
    fn reserved_slots(&self) -> u32 {
        self.inner.reserved_slots
    }

    fn ordinary_limit(&self) -> u32 {
        self.inner.ordinary_limit()
    }

    fn protective_limit(&self) -> u32 {
        self.inner.protective_limit()
    }
}

#[pyclass(
    name = "ScopeAggregateThresholds",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyScopeAggregateThresholds {
    pub(crate) inner: ScopeAggregateThresholds,
}

#[pymethods]
impl PyScopeAggregateThresholds {
    #[new]
    #[pyo3(signature = (
        max_open_orders = None,
        max_position_abs = None,
        max_gross_notional = None,
        max_net_notional = None,
        max_leverage_bps = None,
        open_order_limit = None,
    ))]
    fn new(
        max_open_orders: Option<u32>,
        max_position_abs: Option<i128>,
        max_gross_notional: Option<u128>,
        max_net_notional: Option<u128>,
        max_leverage_bps: Option<u32>,
        open_order_limit: Option<PyOpenOrderLimit>,
    ) -> Self {
        Self {
            inner: ScopeAggregateThresholds {
                max_open_orders,
                max_position_abs,
                max_gross_notional,
                max_net_notional,
                max_leverage_bps,
                open_order_limit: open_order_limit.map(|l| l.inner),
            },
        }
    }

    #[getter]
    fn max_open_orders(&self) -> Option<u32> {
        self.inner.max_open_orders
    }

    #[getter]
    fn max_position_abs(&self) -> Option<i128> {
        self.inner.max_position_abs
    }

    #[getter]
    fn max_gross_notional(&self) -> Option<u128> {
        self.inner.max_gross_notional
    }

    #[getter]
    fn max_net_notional(&self) -> Option<u128> {
        self.inner.max_net_notional
    }

    #[getter]
    fn max_leverage_bps(&self) -> Option<u32> {
        self.inner.max_leverage_bps
    }

    #[getter]
    fn open_order_limit(&self) -> Option<PyOpenOrderLimit> {
        self.inner
            .open_order_limit
            .map(|inner| PyOpenOrderLimit { inner })
    }
}

#[pyclass(
    name = "PriceBand",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyPriceBand {
    pub(crate) inner: PriceBand,
}

#[pymethods]
impl PyPriceBand {
    #[new]
    #[pyo3(signature = (adverse_bps = None, passive_bps = None))]
    fn new(adverse_bps: Option<u32>, passive_bps: Option<u32>) -> Self {
        Self {
            inner: PriceBand {
                adverse_bps,
                passive_bps,
            },
        }
    }

    #[getter]
    fn adverse_bps(&self) -> Option<u32> {
        self.inner.adverse_bps
    }

    #[getter]
    fn passive_bps(&self) -> Option<u32> {
        self.inner.passive_bps
    }
}

#[pyclass(
    name = "ReferencePriceLimits",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyReferencePriceLimits {
    pub(crate) inner: ReferencePriceLimits,
}

#[pymethods]
impl PyReferencePriceLimits {
    #[new]
    #[pyo3(signature = (
        oracle_band = None,
        mark_band = None,
        mark_oracle_band_bps = None,
        max_oracle_age_ns = None,
        max_mark_age_ns = None,
    ))]
    fn new(
        oracle_band: Option<PyPriceBand>,
        mark_band: Option<PyPriceBand>,
        mark_oracle_band_bps: Option<u32>,
        max_oracle_age_ns: Option<u64>,
        max_mark_age_ns: Option<u64>,
    ) -> Self {
        Self {
            inner: ReferencePriceLimits {
                oracle_band: oracle_band.map_or_else(PriceBand::default, |b| b.inner),
                mark_band: mark_band.map_or_else(PriceBand::default, |b| b.inner),
                mark_oracle_band_bps,
                max_oracle_age_ns,
                max_mark_age_ns,
            },
        }
    }

    #[getter]
    fn oracle_band(&self) -> PyPriceBand {
        PyPriceBand {
            inner: self.inner.oracle_band,
        }
    }

    #[getter]
    fn mark_band(&self) -> PyPriceBand {
        PyPriceBand {
            inner: self.inner.mark_band,
        }
    }

    #[getter]
    fn mark_oracle_band_bps(&self) -> Option<u32> {
        self.inner.mark_oracle_band_bps
    }

    #[getter]
    fn max_oracle_age_ns(&self) -> Option<u64> {
        self.inner.max_oracle_age_ns
    }

    #[getter]
    fn max_mark_age_ns(&self) -> Option<u64> {
        self.inner.max_mark_age_ns
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    fn validate(&self) -> PyResult<()> {
        self.inner.validate().map_err(risk_error_to_py)
    }
}

#[pyclass(
    name = "ScopeLimits",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyScopeLimits {
    pub(crate) inner: ScopeLimits,
}

#[pymethods]
impl PyScopeLimits {
    #[new]
    #[pyo3(signature = (
        kill_switch = PyKillSwitchMode::Active,
        max_order_qty = None,
        max_order_notional = None,
        price_band_bps = None,
        max_md_age_ns = None,
        aggregates = None,
        otr = None,
        restricted = false,
        reference_prices = None,
        min_liquidation_distance_bps = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        kill_switch: PyKillSwitchMode,
        max_order_qty: Option<u64>,
        max_order_notional: Option<u128>,
        price_band_bps: Option<u32>,
        max_md_age_ns: Option<u64>,
        aggregates: Option<PyScopeAggregateThresholds>,
        otr: Option<PyOtrConfig>,
        restricted: bool,
        reference_prices: Option<PyReferencePriceLimits>,
        min_liquidation_distance_bps: Option<u32>,
    ) -> Self {
        Self {
            inner: ScopeLimits {
                kill_switch: kill_switch.into(),
                max_order_qty,
                max_order_notional,
                price_band_bps,
                max_md_age_ns,
                aggregates: aggregates.map_or_else(ScopeAggregateThresholds::default, |a| a.inner),
                otr: otr.map(|o| o.inner),
                restricted,
                reference_prices: reference_prices
                    .map_or_else(ReferencePriceLimits::default, |r| r.inner),
                min_liquidation_distance_bps,
            },
        }
    }

    fn validate(&self) -> PyResult<()> {
        self.inner.validate().map_err(risk_error_to_py)
    }

    fn has_aggregates(&self) -> bool {
        self.inner.has_aggregates()
    }
}

#[pyclass(
    name = "CompiledScopeRule",
    module = "risk_rs._risk_rs",
    eq,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PyCompiledScopeRule {
    pub(crate) inner: CompiledScopeRule,
}

#[pymethods]
impl PyCompiledScopeRule {
    #[getter]
    fn epoch(&self) -> u64 {
        self.inner.epoch
    }
}

// ---------------------------------------------------------------------------
// Host View / FeeModel / PriceSource / MarginOracle Snapshots & Adapters
// ---------------------------------------------------------------------------

#[pyclass(
    name = "CollateralPool",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyCollateralPool {
    pub(crate) inner: CollateralPool,
}

#[pymethods]
impl PyCollateralPool {
    #[new]
    #[pyo3(signature = (pool_id, asset_id = 0, cash_quantum = 1))]
    fn new(pool_id: u64, asset_id: u64, cash_quantum: u128) -> Self {
        Self {
            inner: CollateralPool {
                id: PoolId(pool_id),
                asset: AssetId(asset_id),
                cash_quantum,
            },
        }
    }

    #[getter]
    fn pool_id(&self) -> u64 {
        self.inner.id.0
    }

    #[getter]
    fn asset_id(&self) -> u64 {
        self.inner.asset.0
    }

    #[getter]
    fn cash_quantum(&self) -> u128 {
        self.inner.cash_quantum
    }

    fn __repr__(&self) -> String {
        format!(
            "CollateralPool(pool_id={}, asset_id={}, cash_quantum={})",
            self.inner.id.0, self.inner.asset.0, self.inner.cash_quantum
        )
    }
}

/// A pool and its valuation as `(numerator, denominator)`.
type PoolRow = (PyCollateralPool, Option<(u128, u128)>);

/// Positions of one instrument by account. An account that the caller did not list is an error.
struct PyPositionsByAccount<'a>(&'a BTreeMap<u64, i64>);

impl PyPositionsByAccount<'_> {
    const MISSING: RiskError =
        RiskError::InvalidInput("position of an account known to the gate is missing");
}

impl AccountExposureView for PyPositionsByAccount<'_> {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(Self::MISSING)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Err(Self::MISSING)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Err(Self::MISSING)
    }
    fn position_lots(&self, account: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        self.0.get(&account.0).copied().ok_or(Self::MISSING)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Err(Self::MISSING)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Err(Self::MISSING)
    }
}

#[pyclass(name = "AccountSnapshot", module = "risk_rs._risk_rs", from_py_object)]
#[derive(Debug, Clone)]
pub(crate) struct PyAccountSnapshot {
    pub(crate) cash_quanta: i128,
    pub(crate) collateral_quanta: i128,
    pub(crate) positions: Vec<PositionEntry>,
    pub(crate) base_balances: BTreeMap<u64, i128>,
    pub(crate) pool: PoolId,
    pub(crate) isolated: BTreeMap<u64, IsolatedMargin>,
    pub(crate) liquidation_prices: Option<PyPrices>,
}

impl PyAccountSnapshot {
    /// The snapshot carries one pool: figures of any other are an error.
    fn for_pool<T>(&self, pool: PoolId, value: T) -> Result<T, RiskError> {
        if pool == self.pool {
            Ok(value)
        } else {
            Err(RiskError::InvalidInput(
                "account snapshot is for another collateral pool",
            ))
        }
    }

    fn position(&self, instrument: InstrumentId) -> Option<&PositionEntry> {
        self.positions
            .iter()
            .find(|p| p.instrument_id == instrument)
            .or_else(|| self.isolated.get(&instrument.0)?.position.as_ref())
    }
}

#[pymethods]
impl PyAccountSnapshot {
    #[new]
    #[pyo3(signature = (cash_quanta = 0, collateral_quanta = 0, positions = None, base_balances = None, pool_id = 0, isolated = None, liquidation_price = None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        cash_quanta: i128,
        collateral_quanta: i128,
        positions: Option<&Bound<'_, PyAny>>,
        base_balances: Option<BTreeMap<u64, i128>>,
        pool_id: u64,
        isolated: Option<BTreeMap<u64, PyIsolatedMargin>>,
        liquidation_price: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut pos_vec = Vec::new();
        if let Some(seq_obj) = positions {
            let seq = seq_obj.cast::<PySequence>()?;
            let len = seq.len()?;
            pos_vec.reserve(len);
            for i in 0..len {
                let item = seq.get_item(i)?.extract::<PyPositionEntry>()?;
                pos_vec.push(item.inner);
            }
        }
        Ok(Self {
            cash_quanta,
            collateral_quanta,
            positions: pos_vec,
            base_balances: base_balances.unwrap_or_default(),
            pool: PoolId(pool_id),
            isolated: isolated
                .unwrap_or_default()
                .into_iter()
                .map(|(instrument, margin)| (instrument, margin.inner))
                .collect(),
            liquidation_prices: liquidation_price.map(PyPrices::new),
        })
    }

    #[getter]
    fn cash_quanta(&self) -> i128 {
        self.cash_quanta
    }

    #[setter]
    fn set_cash_quanta(&mut self, value: i128) {
        self.cash_quanta = value;
    }

    #[getter]
    fn collateral_quanta(&self) -> i128 {
        self.collateral_quanta
    }

    #[setter]
    fn set_collateral_quanta(&mut self, value: i128) {
        self.collateral_quanta = value;
    }

    #[getter]
    fn pool_id(&self) -> u64 {
        self.pool.0
    }

    #[setter]
    fn set_pool_id(&mut self, value: u64) {
        self.pool = PoolId(value);
    }

    fn set_base_balance(&mut self, asset_id: u64, amount: i128) {
        self.base_balances.insert(asset_id, amount);
    }

    fn set_positions(&mut self, positions: Vec<PyPositionEntry>) {
        self.positions = positions.into_iter().map(|p| p.inner).collect();
    }

    fn set_isolated_margin(&mut self, instrument_id: u64, margin: Option<PyIsolatedMargin>) {
        match margin {
            Some(margin) => self.isolated.insert(instrument_id, margin.inner),
            None => self.isolated.remove(&instrument_id),
        };
    }

    #[pyo3(signature = (callable))]
    fn set_liquidation_price(&mut self, callable: Option<Bound<'_, PyAny>>) {
        self.liquidation_prices = callable.map(PyPrices::new);
    }
}

impl AccountExposureView for PyAccountSnapshot {
    fn cash_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.cash_quanta)
    }

    fn collateral_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral_quanta)
    }

    fn base_quanta(&self, _account: AccountId, asset: u64) -> Result<i128, RiskError> {
        Ok(self.base_balances.get(&asset).copied().unwrap_or(0))
    }

    fn position_lots(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self.position(instrument).map_or(0, |p| p.position_lots))
    }

    fn basis_quanta(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        Ok(self.position(instrument).map_or(0, |p| p.basis_quanta))
    }

    fn open_positions(&self, _account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
    }

    fn pool_cash_quanta(&self, _account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.for_pool(pool, self.cash_quanta)
    }

    fn pool_collateral_quanta(&self, _account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        self.for_pool(pool, self.collateral_quanta)
    }

    fn pool_open_positions(
        &self,
        _account: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        self.for_pool(pool, self.positions.as_slice())
    }

    fn isolated_margin(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        self.isolated
            .get(&instrument.0)
            .copied()
            .ok_or(RiskError::InvalidInput(
                "account snapshot has no figures for the isolated instrument",
            ))
    }

    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        self.liquidation_prices.as_ref().map(|p| p as _)
    }
}

struct PyAccountCallbackView<'py> {
    obj: Bound<'py, PyAny>,
    cached_positions: Vec<PositionEntry>,
    /// Pool of `cached_positions`.
    pool: PoolId,
    /// The `liquidation_price` method, if the object has it.
    liquidation_prices: Option<PyPrices>,
    last_err: RefCell<Option<PyErr>>,
}

impl<'py> PyAccountCallbackView<'py> {
    fn new(obj: Bound<'py, PyAny>, account: AccountId, pool: PoolId) -> PyResult<Self> {
        let mut cached_positions = Vec::new();
        // Other pools need the `pool_*` methods: without them the call raises.
        if !pool.is_default() || obj.hasattr("open_positions")? {
            let res = if pool.is_default() {
                obj.call_method1("open_positions", (account.0,))?
            } else {
                obj.call_method1("pool_open_positions", (account.0, pool.0))?
            };
            let seq = res.cast::<PySequence>()?;
            for i in 0..seq.len()? {
                let item = seq.get_item(i)?.extract::<PyPositionEntry>()?;
                cached_positions.push(item.inner);
            }
        }
        let liquidation_prices = obj.getattr_opt("liquidation_price")?.map(PyPrices::new);
        Ok(Self {
            obj,
            cached_positions,
            pool,
            liquidation_prices,
            last_err: RefCell::new(None),
        })
    }

    fn record_err(&self, err: PyErr) -> RiskError {
        let msg = err.to_string();
        if let Ok(mut slot) = self.last_err.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(err);
        }
        RiskError::HostView(msg)
    }

    fn take_err(&self) -> Option<PyErr> {
        self.last_err
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.take())
    }
}

impl AccountExposureView for PyAccountCallbackView<'_> {
    fn cash_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.obj
            .call_method1("cash_quanta", (account.0,))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn collateral_quanta(&self, account: AccountId) -> Result<i128, RiskError> {
        self.obj
            .call_method1("collateral_quanta", (account.0,))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn base_quanta(&self, account: AccountId, asset: u64) -> Result<i128, RiskError> {
        self.obj
            .call_method1("base_quanta", (account.0, asset))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn position_lots(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        self.obj
            .call_method1("position_lots", (account.0, instrument.0))
            .and_then(|v| v.extract::<i64>())
            .map_err(|e| self.record_err(e))
    }

    fn basis_quanta(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        self.obj
            .call_method1("basis_quanta", (account.0, instrument.0))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn open_positions(&self, _account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.cached_positions)
    }

    fn pool_cash_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        if pool.is_default() {
            return self.cash_quanta(account);
        }
        self.obj
            .call_method1("pool_cash_quanta", (account.0, pool.0))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn pool_collateral_quanta(&self, account: AccountId, pool: PoolId) -> Result<i128, RiskError> {
        if pool.is_default() {
            return self.collateral_quanta(account);
        }
        self.obj
            .call_method1("pool_collateral_quanta", (account.0, pool.0))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn pool_open_positions(
        &self,
        _account: AccountId,
        pool: PoolId,
    ) -> Result<&[PositionEntry], RiskError> {
        if pool == self.pool {
            Ok(&self.cached_positions)
        } else {
            Err(RiskError::InvalidInput(
                "positions were read for another collateral pool",
            ))
        }
    }

    fn isolated_margin(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Result<IsolatedMargin, RiskError> {
        self.obj
            .call_method1("isolated_margin", (account.0, instrument.0))
            .and_then(|v| Ok(v.extract::<PyIsolatedMargin>()?.inner))
            .map_err(|e| self.record_err(e))
    }

    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        self.liquidation_prices.as_ref().map(|p| p as _)
    }
}

enum AccountViewHandle<'py> {
    Snapshot(PyAccountSnapshot),
    Callback(PyAccountCallbackView<'py>),
}

impl<'py> AccountViewHandle<'py> {
    fn from_py(obj: &Bound<'py, PyAny>, account: AccountId, pool: PoolId) -> PyResult<Self> {
        if let Ok(snap) = obj.extract::<PyAccountSnapshot>() {
            Ok(Self::Snapshot(snap))
        } else {
            Ok(Self::Callback(PyAccountCallbackView::new(
                obj.clone(),
                account,
                pool,
            )?))
        }
    }

    fn as_dyn(&self) -> &dyn AccountExposureView {
        match self {
            Self::Snapshot(s) => s,
            Self::Callback(c) => c,
        }
    }

    fn take_err(&self) -> Option<PyErr> {
        match self {
            Self::Snapshot(_) => None,
            Self::Callback(c) => c.take_err(),
        }
    }
}

#[pyclass(
    name = "ScopeExposureSnapshot",
    module = "risk_rs._risk_rs",
    from_py_object
)]
#[derive(Debug, Clone, Default)]
pub(crate) struct PyScopeExposureSnapshot {
    positions: BTreeMap<(ScopeKey, InstrumentId), i64>,
    gross_notionals: BTreeMap<ScopeKey, i128>,
    net_notionals: BTreeMap<ScopeKey, i128>,
    equities: BTreeMap<ScopeKey, Option<i128>>,
}

#[pymethods]
impl PyScopeExposureSnapshot {
    #[new]
    #[pyo3(signature = (positions = None, gross_notionals = None, net_notionals = None, equities = None))]
    fn new(
        positions: Option<&Bound<'_, PyAny>>,
        gross_notionals: Option<&Bound<'_, PyAny>>,
        net_notionals: Option<&Bound<'_, PyAny>>,
        equities: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let positions = match positions {
            Some(obj) => extract_unique_map(obj, "positions", |(s, i): (PyScopeKey, u64)| {
                (s.inner, InstrumentId(i))
            })?,
            None => BTreeMap::new(),
        };
        let gross_notionals = match gross_notionals {
            Some(obj) => extract_unique_map(obj, "gross_notionals", |s: PyScopeKey| s.inner)?,
            None => BTreeMap::new(),
        };
        let net_notionals = match net_notionals {
            Some(obj) => extract_unique_map(obj, "net_notionals", |s: PyScopeKey| s.inner)?,
            None => BTreeMap::new(),
        };
        let equities = match equities {
            Some(obj) => extract_unique_map(obj, "equities", |s: PyScopeKey| s.inner)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            positions,
            gross_notionals,
            net_notionals,
            equities,
        })
    }

    fn set_position(&mut self, scope: PyScopeKey, instrument_id: u64, lots: i64) {
        self.positions
            .insert((scope.inner, InstrumentId(instrument_id)), lots);
    }

    fn set_gross_notional(&mut self, scope: PyScopeKey, gross_notional: i128) {
        self.gross_notionals.insert(scope.inner, gross_notional);
    }

    fn set_net_notional(&mut self, scope: PyScopeKey, net_notional: i128) {
        self.net_notionals.insert(scope.inner, net_notional);
    }

    fn set_equity(&mut self, scope: PyScopeKey, equity: Option<i128>) {
        self.equities.insert(scope.inner, equity);
    }
}

impl ScopeExposureView for PyScopeExposureSnapshot {
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        self.positions
            .get(&(scope, instrument))
            .copied()
            .ok_or_else(|| {
                RiskError::HostView(format!(
                    "missing scope position exposure for ({scope:?}, {instrument:?})"
                ))
            })
    }

    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        self.gross_notionals.get(&scope).copied().ok_or_else(|| {
            RiskError::HostView(format!("missing scope gross notional for {scope:?}"))
        })
    }

    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        self.net_notionals
            .get(&scope)
            .copied()
            .ok_or_else(|| RiskError::HostView(format!("missing scope net notional for {scope:?}")))
    }

    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        self.equities
            .get(&scope)
            .copied()
            .ok_or_else(|| RiskError::HostView(format!("missing scope equity for {scope:?}")))
    }
}

struct PyScopeCallbackView<'py> {
    obj: Bound<'py, PyAny>,
    last_err: RefCell<Option<PyErr>>,
}

impl<'py> PyScopeCallbackView<'py> {
    fn new(obj: Bound<'py, PyAny>) -> Self {
        Self {
            obj,
            last_err: RefCell::new(None),
        }
    }

    fn record_err(&self, err: PyErr) -> RiskError {
        let msg = err.to_string();
        if let Ok(mut slot) = self.last_err.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(err);
        }
        RiskError::HostView(msg)
    }

    fn take_err(&self) -> Option<PyErr> {
        self.last_err
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.take())
    }
}

impl ScopeExposureView for PyScopeCallbackView<'_> {
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        self.obj
            .call_method1(
                "scope_position_lots",
                (PyScopeKey { inner: scope }, instrument.0),
            )
            .and_then(|v| v.extract::<i64>())
            .map_err(|e| self.record_err(e))
    }

    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        self.obj
            .call_method1("scope_gross_notional", (PyScopeKey { inner: scope },))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        self.obj
            .call_method1("scope_net_notional", (PyScopeKey { inner: scope },))
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        self.obj
            .call_method1("scope_equity_quanta", (PyScopeKey { inner: scope },))
            .and_then(|v| v.extract::<Option<i128>>())
            .map_err(|e| self.record_err(e))
    }
}

enum ScopeViewHandle<'py> {
    Snapshot(PyScopeExposureSnapshot),
    Callback(PyScopeCallbackView<'py>),
}

impl<'py> ScopeViewHandle<'py> {
    fn from_py(obj: &Bound<'py, PyAny>) -> Self {
        if let Ok(snap) = obj.extract::<PyScopeExposureSnapshot>() {
            Self::Snapshot(snap)
        } else {
            Self::Callback(PyScopeCallbackView::new(obj.clone()))
        }
    }

    fn as_dyn(&self) -> &dyn ScopeExposureView {
        match self {
            Self::Snapshot(s) => s,
            Self::Callback(c) => c,
        }
    }

    fn take_err(&self) -> Option<PyErr> {
        match self {
            Self::Snapshot(_) => None,
            Self::Callback(c) => c.take_err(),
        }
    }
}

#[pyclass(
    name = "StaticPriceSource",
    module = "risk_rs._risk_rs",
    from_py_object
)]
#[derive(Debug, Clone, Default)]
pub(crate) struct PyStaticPriceSource {
    quotes: BTreeMap<InstrumentId, ReferenceQuote>,
}

#[pymethods]
impl PyStaticPriceSource {
    #[new]
    #[pyo3(signature = (quotes = None))]
    fn new(quotes: Option<BTreeMap<u64, PyReferenceQuote>>) -> Self {
        Self {
            quotes: quotes
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| (InstrumentId(k), v.inner))
                .collect(),
        }
    }

    fn set_quote(&mut self, instrument_id: u64, quote: PyReferenceQuote) {
        self.quotes.insert(InstrumentId(instrument_id), quote.inner);
    }

    fn get_quote(&self, instrument_id: u64) -> Option<PyReferenceQuote> {
        self.quotes
            .get(&InstrumentId(instrument_id))
            .copied()
            .map(|inner| PyReferenceQuote { inner })
    }
}

impl PriceSource for PyStaticPriceSource {
    fn quote(&self, instrument: InstrumentId) -> Option<ReferenceQuote> {
        self.quotes.get(&instrument).copied()
    }
}

struct PyPriceSourceCallback<'py> {
    obj: Bound<'py, PyAny>,
    last_err: RefCell<Option<PyErr>>,
}

impl PriceSource for PyPriceSourceCallback<'_> {
    fn quote(&self, instrument: InstrumentId) -> Option<ReferenceQuote> {
        match self
            .obj
            .call_method1("quote", (instrument.0,))
            .and_then(|v| Ok(v.extract::<Option<PyReferenceQuote>>()?))
        {
            Ok(q) => q.map(|x| x.inner),
            Err(e) => {
                if let Ok(mut slot) = self.last_err.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = Some(e);
                }
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fee Models
// ---------------------------------------------------------------------------

#[pyclass(
    name = "ZeroFeeModel",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) struct PyZeroFeeModel;

#[pymethods]
impl PyZeroFeeModel {
    #[new]
    fn new() -> Self {
        Self
    }

    fn max_fee_order(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> PyResult<i128> {
        ZeroFeeModel
            .max_fee_order(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
                qty_lots,
                index_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn sell_fee_bound(&self, instrument_id: u64) -> PySellFeeBound {
        ZeroFeeModel
            .sell_fee_bound(InstrumentId(instrument_id))
            .into()
    }
}

#[pyclass(
    name = "ProportionalFeeModel",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyProportionalFeeModel {
    pub(crate) inner: ProportionalFeeModel,
}

#[pymethods]
impl PyProportionalFeeModel {
    #[new]
    #[pyo3(signature = (
        max_rate_bps,
        flat_per_fill_quanta = 0,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
        cash_quantum = 1,
        truncate_whole_order = false,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        max_rate_bps: u32,
        flat_per_fill_quanta: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        cash_quantum: u128,
        truncate_whole_order: bool,
    ) -> Self {
        Self {
            inner: ProportionalFeeModel {
                max_rate_bps,
                flat_per_fill_quanta,
                lot_size,
                contract_num,
                contract_den,
                cash_quantum,
                truncate_whole_order,
            },
        }
    }

    fn max_fee_order(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_order(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
                qty_lots,
                index_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_per_lot_index_independent(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
        index_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_per_lot_at_index(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
                index_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn sell_fee_bound(&self, instrument_id: u64) -> PySellFeeBound {
        self.inner
            .sell_fee_bound(InstrumentId(instrument_id))
            .into()
    }
}

#[pyclass(
    name = "UnderlyingCappedFeeModel",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyUnderlyingCappedFeeModel {
    pub(crate) inner: UnderlyingCappedFeeModel,
}

#[pymethods]
impl PyUnderlyingCappedFeeModel {
    #[new]
    #[pyo3(signature = (
        rate_bps,
        cap_bps,
        flat_per_fill_quanta = 0,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
        cash_quantum = 1,
        truncate_whole_order = false,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        rate_bps: u32,
        cap_bps: u32,
        flat_per_fill_quanta: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        cash_quantum: u128,
        truncate_whole_order: bool,
    ) -> Self {
        Self {
            inner: UnderlyingCappedFeeModel {
                rate_bps,
                cap_bps,
                flat_per_fill_quanta,
                lot_size,
                contract_num,
                contract_den,
                cash_quantum,
                truncate_whole_order,
            },
        }
    }

    fn max_fee_order(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_order(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
                qty_lots,
                index_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_per_lot_index_independent(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument_id: u64,
        side: PySide,
        price_ticks: u128,
        index_ticks: u128,
    ) -> PyResult<i128> {
        self.inner
            .max_fee_per_lot_at_index(
                InstrumentId(instrument_id),
                side.into(),
                price_ticks,
                index_ticks,
            )
            .map_err(risk_error_to_py)
    }

    fn sell_fee_bound(&self, instrument_id: u64) -> PySellFeeBound {
        self.inner
            .sell_fee_bound(InstrumentId(instrument_id))
            .into()
    }
}

struct PyFeeModelCallback<'py> {
    obj: Bound<'py, PyAny>,
    last_err: RefCell<Option<PyErr>>,
}

impl<'py> PyFeeModelCallback<'py> {
    fn new(obj: Bound<'py, PyAny>) -> Self {
        Self {
            obj,
            last_err: RefCell::new(None),
        }
    }

    fn record_err(&self, err: PyErr) -> RiskError {
        let msg = err.to_string();
        if let Ok(mut slot) = self.last_err.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(err);
        }
        RiskError::FeeModel(msg)
    }

    fn take_err(&self) -> Option<PyErr> {
        self.last_err
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.take())
    }
}

impl FeeModel for PyFeeModelCallback<'_> {
    fn max_fee_order(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.obj
            .call_method1(
                "max_fee_order",
                (
                    instrument.0,
                    PySide::from(side),
                    price_ticks,
                    qty_lots,
                    index_ticks,
                ),
            )
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.obj
            .call_method1(
                "max_fee_per_lot_index_independent",
                (instrument.0, PySide::from(side), price_ticks),
            )
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.obj
            .call_method1(
                "max_fee_per_lot_at_index",
                (instrument.0, PySide::from(side), price_ticks, index_ticks),
            )
            .and_then(|v| v.extract::<i128>())
            .map_err(|e| self.record_err(e))
    }

    fn sell_fee_bound(&self, instrument: InstrumentId) -> SellFeeBound {
        match self
            .obj
            .call_method1("sell_fee_bound", (instrument.0,))
            .and_then(|v| Ok(v.extract::<PySellFeeBound>()?))
        {
            Ok(b) => b.into(),
            Err(e) => {
                let _ = self.record_err(e);
                SellFeeBound::NonIncreasing
            }
        }
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        instrument: InstrumentId,
        side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        self.obj
            .call_method1(
                "certified_max_loss_plus_fee_per_lot",
                (
                    instrument.0,
                    PySide::from(side),
                    limit_ticks,
                    mark_ticks,
                    index_ticks,
                ),
            )
            .and_then(|v| v.extract::<Option<i128>>())
            .map_err(|e| self.record_err(e))
    }
}

enum FeeModelHandle<'py> {
    Zero(ZeroFeeModel),
    Proportional(ProportionalFeeModel),
    UnderlyingCapped(UnderlyingCappedFeeModel),
    Callback(PyFeeModelCallback<'py>),
}

impl<'py> FeeModelHandle<'py> {
    fn from_py(obj: &Bound<'py, PyAny>) -> Self {
        if obj.extract::<PyZeroFeeModel>().is_ok() {
            Self::Zero(ZeroFeeModel)
        } else if let Ok(p) = obj.extract::<PyProportionalFeeModel>() {
            Self::Proportional(p.inner)
        } else if let Ok(u) = obj.extract::<PyUnderlyingCappedFeeModel>() {
            Self::UnderlyingCapped(u.inner)
        } else {
            Self::Callback(PyFeeModelCallback::new(obj.clone()))
        }
    }

    fn as_dyn(&self) -> &dyn FeeModel {
        match self {
            Self::Zero(z) => z,
            Self::Proportional(p) => p,
            Self::UnderlyingCapped(u) => u,
            Self::Callback(c) => c,
        }
    }

    fn take_err(&self) -> Option<PyErr> {
        match self {
            Self::Callback(c) => c.take_err(),
            _ => None,
        }
    }
}

#[cfg(feature = "margin")]
enum OracleHandle<'py> {
    MarginRs(risk_portfolio::MarginRsOracle),
    Callback(PyMarginOracleCallback<'py>),
}

#[cfg(not(feature = "margin"))]
enum OracleHandle<'py> {
    Callback(PyMarginOracleCallback<'py>),
}

struct PyMarginOracleCallback<'py> {
    obj: Bound<'py, PyAny>,
    last_err: RefCell<Option<PyErr>>,
}

impl<'py> PyMarginOracleCallback<'py> {
    fn new(obj: Bound<'py, PyAny>) -> Self {
        Self {
            obj,
            last_err: RefCell::new(None),
        }
    }

    fn record_err(&self, err: PyErr) -> RiskError {
        let msg = err.to_string();
        if let Ok(mut slot) = self.last_err.try_borrow_mut()
            && slot.is_none()
        {
            *slot = Some(err);
        }
        RiskError::MarginOracle(msg)
    }

    fn take_err(&self) -> Option<PyErr> {
        self.last_err
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.take())
    }
}

#[pyclass(
    name = "RestingOrderExposure",
    module = "risk_rs._risk_rs",
    from_py_object
)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct PyRestingOrderExposure {
    pub(crate) inner: RestingOrderExposure,
}

#[pymethods]
impl PyRestingOrderExposure {
    #[new]
    #[pyo3(signature = (
        instrument_id,
        kind,
        side,
        qty_lots,
        limit_price_ticks,
        mark_price_ticks,
        index_price_ticks,
        lot_size = 1,
        contract_num = 1,
        contract_den = 1,
        tick_size = 1,
        frag_loss_quanta = 0,
        raw_loss_quanta = 0,
        res_excluded = false,
        res_quanta = 0,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        kind: PyInstrumentKind,
        side: PySide,
        qty_lots: u64,
        limit_price_ticks: u128,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        tick_size: u128,
        frag_loss_quanta: i128,
        raw_loss_quanta: i128,
        res_excluded: bool,
        res_quanta: i128,
    ) -> Self {
        Self {
            inner: RestingOrderExposure {
                instrument_id: InstrumentId(instrument_id),
                kind: kind.into(),
                side: side.into(),
                qty_lots,
                limit_price_ticks,
                mark_price_ticks,
                index_price_ticks,
                lot_size,
                contract_num,
                contract_den,
                tick_size,
                frag_loss_quanta,
                raw_loss_quanta,
                res_excluded,
                res_quanta,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id.0
    }

    #[getter]
    fn kind(&self) -> PyInstrumentKind {
        self.inner.kind.into()
    }

    #[getter]
    fn side(&self) -> PySide {
        self.inner.side.into()
    }

    #[getter]
    fn qty_lots(&self) -> u64 {
        self.inner.qty_lots
    }

    #[getter]
    fn limit_price_ticks(&self) -> u128 {
        self.inner.limit_price_ticks
    }

    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.inner.mark_price_ticks
    }

    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }
}

#[pyclass(name = "MarginResult", module = "risk_rs._risk_rs", eq, from_py_object)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PyMarginResult {
    pub(crate) inner: MarginResult,
}

#[pymethods]
impl PyMarginResult {
    #[new]
    fn new(
        initial_margin_positions_only: i128,
        maintenance_margin: i128,
        required_with_orders: i128,
    ) -> Self {
        Self {
            inner: MarginResult {
                initial_margin_positions_only,
                maintenance_margin,
                required_with_orders,
            },
        }
    }

    #[getter]
    fn initial_margin_positions_only(&self) -> i128 {
        self.inner.initial_margin_positions_only
    }

    #[getter]
    fn maintenance_margin(&self) -> i128 {
        self.inner.maintenance_margin
    }

    #[getter]
    fn required_with_orders(&self) -> i128 {
        self.inner.required_with_orders
    }

    fn __repr__(&self) -> String {
        format!(
            "MarginResult(initial_margin_positions_only={}, maintenance_margin={}, required_with_orders={})",
            self.inner.initial_margin_positions_only,
            self.inner.maintenance_margin,
            self.inner.required_with_orders
        )
    }
}

impl MarginOracle for PyMarginOracleCallback<'_> {
    fn fill_subset_semantics(&self) -> FillSubsetSemantics {
        match self
            .obj
            .call_method0("fill_subset_semantics")
            .and_then(|v| Ok(v.extract::<PyFillSubsetSemantics>()?))
        {
            Ok(s) => s.into(),
            Err(e) => {
                let _ = self.record_err(e);
                FillSubsetSemantics::WorstCaseFillSubset
            }
        }
    }

    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
        let positions: Vec<PyPositionEntry> = query
            .positions
            .iter()
            .copied()
            .map(|inner| PyPositionEntry { inner })
            .collect();
        let resting: Vec<PyRestingOrderExposure> = query
            .resting_orders
            .iter()
            .copied()
            .map(|inner| PyRestingOrderExposure { inner })
            .collect();
        let candidate = query
            .candidate
            .copied()
            .map(|inner| PyNewOrderInput { inner });
        // A callback gets `leverages` once a leverage is chosen and `pool` for other pools. One that
        // does not take the keyword raises, and the order fails closed.
        let kwargs = if query.leverages.is_empty() && query.pool.id.is_default() {
            None
        } else {
            let kwargs = PyDict::new(self.obj.py());
            if !query.leverages.is_empty() {
                let leverages: Vec<(u64, PyLeverage)> = query
                    .leverages
                    .iter()
                    .map(|e| (e.instrument_id.0, PyLeverage { inner: e.leverage }))
                    .collect();
                kwargs
                    .set_item("leverages", leverages)
                    .map_err(|e| self.record_err(e))?;
            }
            if !query.pool.id.is_default() {
                kwargs
                    .set_item("pool", PyCollateralPool { inner: query.pool })
                    .map_err(|e| self.record_err(e))?;
            }
            Some(kwargs)
        };
        self.obj
            .call_method(
                "evaluate_margin",
                (
                    query.account.0,
                    query.collateral_quanta,
                    PyFeeTreatment::from(query.fee_treatment),
                    positions,
                    resting,
                    candidate,
                ),
                kwargs.as_ref(),
            )
            .and_then(|v| Ok(v.extract::<PyMarginResult>()?))
            .map(|r| r.inner)
            .map_err(|e| self.record_err(e))
    }
}

impl<'py> OracleHandle<'py> {
    fn from_py(obj: &Bound<'py, PyAny>) -> Self {
        #[cfg(feature = "margin")]
        if let Ok(m) = obj.extract::<crate::portfolio::PyMarginRsOracle>() {
            return Self::MarginRs(m.inner.clone());
        }
        Self::Callback(PyMarginOracleCallback::new(obj.clone()))
    }

    fn as_dyn(&self) -> &dyn MarginOracle {
        match self {
            #[cfg(feature = "margin")]
            Self::MarginRs(m) => m,
            Self::Callback(c) => c,
        }
    }

    fn take_err(&self) -> Option<PyErr> {
        match self {
            #[cfg(feature = "margin")]
            Self::MarginRs(_) => None,
            Self::Callback(c) => c.take_err(),
        }
    }
}

// ---------------------------------------------------------------------------
// PreTradeGate, HierarchicalGate, ScopeOrderLedger
// ---------------------------------------------------------------------------

#[pyclass(name = "PreTradeGate", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyPreTradeGate {
    inner: PreTradeGate,
}

#[pymethods]
impl PyPreTradeGate {
    #[new]
    fn new() -> Self {
        Self {
            inner: PreTradeGate::new(),
        }
    }

    fn set_global_mode(&mut self, mode: PyKillSwitchMode) {
        self.inner.set_global_mode(mode.into());
    }

    #[getter]
    fn global_mode(&self) -> PyKillSwitchMode {
        self.inner.global_mode().into()
    }

    fn set_instrument_mode(&mut self, instrument_id: u64, mode: PyKillSwitchMode) {
        self.inner.set_instrument_mode(instrument_id, mode.into());
    }

    fn set_limits(&mut self, instrument_id: u64, limits: PyOrderLimits) {
        self.inner.set_limits(instrument_id, limits.inner);
    }

    fn evaluate(&self, input: &PyOrderCheckInput) -> PyRiskVerdict {
        self.inner.evaluate(&input.inner).into()
    }
}

#[pyclass(name = "ScopeOrderLedger", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyScopeOrderLedger {
    pub(crate) inner: ScopeOrderLedger,
}

#[pymethods]
impl PyScopeOrderLedger {
    #[new]
    fn new() -> Self {
        Self {
            inner: ScopeOrderLedger::new(),
        }
    }

    #[staticmethod]
    fn with_capacity(sparse_scopes: usize, inst_exposures: usize) -> PyResult<Self> {
        validate_table_capacity("sparse_scopes", sparse_scopes, 0, 2, MAX_HASH_BUCKETS)?;
        validate_table_capacity("inst_exposures", inst_exposures, 0, 2, MAX_HASH_BUCKETS)?;
        Ok(Self {
            inner: ScopeOrderLedger::with_capacity(sparse_scopes, inst_exposures),
        })
    }

    fn open_orders(&self, scope: PyScopeKey) -> u32 {
        self.inner.open_orders(scope.inner)
    }

    fn otr_stats(&self, scope: PyScopeKey) -> (u64, u64) {
        self.inner.otr_stats(scope.inner)
    }

    fn resting_lots(&self, scope: PyScopeKey, instrument_id: u64) -> (u64, u64) {
        self.inner
            .resting_lots(scope.inner, InstrumentId(instrument_id))
    }

    fn resting_notionals(&self, scope: PyScopeKey, instrument_id: u64) -> (u128, u128) {
        self.inner
            .resting_notionals(scope.inner, InstrumentId(instrument_id))
    }

    fn scope_resting_notionals(&self, scope: PyScopeKey) -> (u128, u128) {
        self.inner.scope_resting_notionals(scope.inner)
    }

    fn scope_resting_gross_notional(&self, scope: PyScopeKey) -> u128 {
        self.inner.scope_resting_gross_notional(scope.inner)
    }

    fn scope_resting_net_notional(&self, scope: PyScopeKey) -> i128 {
        self.inner.scope_resting_net_notional(scope.inner)
    }

    fn record_commit(&mut self, chain: Vec<PyScopeKey>) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_commit(&arr);
        Ok(())
    }

    fn record_commit_order(
        &mut self,
        chain: Vec<PyScopeKey>,
        instrument_id: u64,
        side: PySide,
        qty_lots: u64,
        notional: u128,
    ) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_commit_order(
            &arr,
            InstrumentId(instrument_id),
            side.into(),
            qty_lots,
            notional,
        );
        Ok(())
    }

    fn record_message(&mut self, chain: Vec<PyScopeKey>) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_message(&arr);
        Ok(())
    }

    fn record_fill(&mut self, chain: Vec<PyScopeKey>) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_fill(&arr);
        Ok(())
    }

    fn record_fill_order(
        &mut self,
        chain: Vec<PyScopeKey>,
        instrument_id: u64,
        side: PySide,
        filled_lots: u64,
        filled_notional: u128,
    ) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_fill_order(
            &arr,
            InstrumentId(instrument_id),
            side.into(),
            filled_lots,
            filled_notional,
        );
        Ok(())
    }

    fn record_release(&mut self, chain: Vec<PyScopeKey>) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_release(&arr);
        Ok(())
    }

    fn record_release_order(
        &mut self,
        chain: Vec<PyScopeKey>,
        instrument_id: u64,
        side: PySide,
        remaining_lots: u64,
        remaining_notional: u128,
    ) -> PyResult<()> {
        let arr = scope_chain_array(&chain)?;
        self.inner.record_release_order(
            &arr,
            InstrumentId(instrument_id),
            side.into(),
            remaining_lots,
            remaining_notional,
        );
        Ok(())
    }

    fn reconcile_scope_orders(&self, host_counts: Vec<(PyScopeKey, u32)>) -> PyResult<()> {
        let converted = convert_reconcile_counts(host_counts)?;
        self.inner
            .reconcile_scope_orders(&converted)
            .map_err(risk_error_to_py)
    }
}

#[pyclass(name = "HierarchicalGate", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyHierarchicalGate {
    inner: HierarchicalGate,
}

#[pymethods]
impl PyHierarchicalGate {
    #[new]
    fn new() -> Self {
        Self {
            inner: HierarchicalGate::new(),
        }
    }

    #[staticmethod]
    fn with_sparse_capacities(
        venues: usize,
        accounts: usize,
        strategies: usize,
        underlyings: usize,
        instruments: usize,
    ) -> PyResult<Self> {
        validate_table_capacity("venues", venues, 0, 2, MAX_HASH_BUCKETS)?;
        validate_table_capacity("accounts", accounts, 0, 2, MAX_HASH_BUCKETS)?;
        validate_table_capacity("strategies", strategies, 0, 2, MAX_HASH_BUCKETS)?;
        validate_table_capacity("underlyings", underlyings, 0, 2, MAX_HASH_BUCKETS)?;
        validate_table_capacity("instruments", instruments, 0, 2, MAX_HASH_BUCKETS)?;
        Ok(Self {
            inner: HierarchicalGate::with_sparse_capacities(
                venues,
                accounts,
                strategies,
                underlyings,
                instruments,
            ),
        })
    }

    fn config_epoch(&self) -> u64 {
        self.inner.config_epoch()
    }

    fn set_scope_limits(&mut self, scope: PyScopeKey, limits: PyScopeLimits) -> PyResult<()> {
        self.inner
            .set_scope_limits(scope.inner, limits.inner)
            .map_err(risk_error_to_py)
    }

    /// Activate one reduce-only cause of a market; returns `True` if it was not active.
    fn set_reduce_only_cause(
        &mut self,
        instrument_id: u64,
        cause: PyReduceOnlyCause,
    ) -> PyResult<bool> {
        market::set_cause(&mut self.inner, instrument_id, cause, true)
    }

    /// Clear one reduce-only cause of a market; returns `True` if it was active.
    fn clear_reduce_only_cause(
        &mut self,
        instrument_id: u64,
        cause: PyReduceOnlyCause,
    ) -> PyResult<bool> {
        market::set_cause(&mut self.inner, instrument_id, cause, false)
    }

    /// Set when the rules of a market expire, or remove the expiry with `None`.
    fn set_market_rules_expiry(&mut self, instrument_id: u64, expires_at: Option<u64>) -> bool {
        market::set_expiry(&mut self.inner, instrument_id, expires_at)
    }

    /// Every cause active on a market at `now`, in reporting order.
    fn reduce_only_causes(&self, instrument_id: u64, now: u64) -> Vec<PyReduceOnlyCause> {
        market::causes(&self.inner, instrument_id, now)
    }

    fn compile_rule(&self, ctx: &PyRiskContext) -> PyCompiledScopeRule {
        PyCompiledScopeRule {
            inner: self.inner.compile_rule(&ctx.inner),
        }
    }

    #[pyo3(signature = (
        ctx,
        order,
        current_instrument_position,
        resting_reducing,
        scope_exposure,
        scope_orders,
        quote = None,
        now = 0,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &self,
        ctx: &PyRiskContext,
        order: &PyNewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &Bound<'_, PyAny>,
        scope_orders: &PyScopeOrderLedger,
        quote: Option<PyReferenceQuote>,
        now: u64,
    ) -> PyResult<PyRiskVerdict> {
        let scope_view = ScopeViewHandle::from_py(scope_exposure);
        let verdict = self.inner.evaluate(
            &ctx.inner,
            &order.inner,
            current_instrument_position,
            resting_reducing,
            scope_view.as_dyn(),
            &scope_orders.inner,
            quote.as_ref().map(|q| &q.inner),
            TimestampNs(now),
        );
        if let Some(err) = scope_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        Ok(verdict.into())
    }

    #[pyo3(signature = (
        rule,
        ctx,
        order,
        current_instrument_position,
        resting_reducing,
        scope_exposure,
        scope_orders,
        quote = None,
        now = 0,
        replaces_existing = false,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_compiled(
        &self,
        rule: &PyCompiledScopeRule,
        ctx: &PyRiskContext,
        order: &PyNewOrderInput,
        current_instrument_position: i128,
        resting_reducing: u64,
        scope_exposure: &Bound<'_, PyAny>,
        scope_orders: &PyScopeOrderLedger,
        quote: Option<PyReferenceQuote>,
        now: u64,
        replaces_existing: bool,
    ) -> PyResult<PyRiskVerdict> {
        let scope_view = ScopeViewHandle::from_py(scope_exposure);
        let verdict = self.inner.evaluate_compiled(
            &rule.inner,
            &ctx.inner,
            &order.inner,
            current_instrument_position,
            resting_reducing,
            scope_view.as_dyn(),
            &scope_orders.inner,
            quote.as_ref().map(|q| &q.inner),
            TimestampNs(now),
            replaces_existing,
        );
        if let Some(err) = scope_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        Ok(verdict.into())
    }
}

// ---------------------------------------------------------------------------
// RiskMonitor & Kill-Switch Actions
// ---------------------------------------------------------------------------

#[pyclass(
    name = "RiskMonitorConfig",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyRiskMonitorConfig {
    pub(crate) inner: RiskMonitorConfig,
}

#[pymethods]
impl PyRiskMonitorConfig {
    #[new]
    #[pyo3(signature = (
        scope = None,
        max_intraday_drawdown_quanta = None,
        max_daily_loss_quanta = None,
        max_consecutive_losses = None,
        reject_burst_limit = None,
        reject_burst_window_ns = 60_000_000_000,
        deadman_timeout_ns = None,
        loss_trip_mode = PyKillSwitchMode::ReduceOnly,
        cancel_increasing_on_loss_trip = true,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        scope: Option<PyScopeKey>,
        max_intraday_drawdown_quanta: Option<i128>,
        max_daily_loss_quanta: Option<i128>,
        max_consecutive_losses: Option<u32>,
        reject_burst_limit: Option<u32>,
        reject_burst_window_ns: u64,
        deadman_timeout_ns: Option<u64>,
        loss_trip_mode: PyKillSwitchMode,
        cancel_increasing_on_loss_trip: bool,
    ) -> Self {
        Self {
            inner: RiskMonitorConfig {
                scope: scope.map_or(ScopeKey::Global, |s| s.inner),
                max_intraday_drawdown_quanta,
                max_daily_loss_quanta,
                max_consecutive_losses,
                reject_burst_limit,
                reject_burst_window_ns,
                deadman_timeout_ns,
                loss_trip_mode: loss_trip_mode.into(),
                cancel_increasing_on_loss_trip,
            },
        }
    }
}

#[pyclass(
    name = "RiskAction",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyRiskAction {
    pub(crate) inner: RiskAction,
}

#[pymethods]
impl PyRiskAction {
    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            RiskAction::SetKillSwitch { .. } => "SetKillSwitch",
            RiskAction::CancelAllResting { .. } => "CancelAllResting",
            RiskAction::EmitAlert { .. } => "EmitAlert",
        }
    }

    #[getter]
    fn scope(&self) -> PyScopeKey {
        let s = match self.inner {
            RiskAction::SetKillSwitch { scope, .. }
            | RiskAction::CancelAllResting { scope, .. }
            | RiskAction::EmitAlert { scope, .. } => scope,
        };
        PyScopeKey { inner: s }
    }

    #[getter]
    fn mode(&self) -> Option<PyKillSwitchMode> {
        match self.inner {
            RiskAction::SetKillSwitch { mode, .. } => Some(mode.into()),
            _ => None,
        }
    }

    #[getter]
    fn filter(&self) -> Option<PyKillSwitchActionFilter> {
        match self.inner {
            RiskAction::CancelAllResting { filter, .. } => Some(filter.into()),
            _ => None,
        }
    }

    #[getter]
    fn code(&self) -> Option<&'static str> {
        match self.inner {
            RiskAction::EmitAlert { code, .. } => Some(code),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

fn collect_monitor_actions(
    out: &[Option<RiskAction>; RISK_MONITOR_MAX_ACTIONS],
    count: usize,
) -> Vec<PyRiskAction> {
    out.iter()
        .take(count)
        .flatten()
        .copied()
        .map(|inner| PyRiskAction { inner })
        .collect()
}

#[pyclass(name = "RiskMonitor", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyRiskMonitor {
    inner: RiskMonitor,
}

#[pymethods]
impl PyRiskMonitor {
    #[new]
    #[pyo3(signature = (config, initial_equity, now = 0))]
    fn new(config: PyRiskMonitorConfig, initial_equity: i128, now: u64) -> Self {
        Self {
            inner: RiskMonitor::new(config.inner, initial_equity, TimestampNs(now)),
        }
    }

    #[staticmethod]
    #[pyo3(signature = (config, initial_equity, now, max_prealloc_runs))]
    fn with_preallocated_reject_window(
        config: PyRiskMonitorConfig,
        initial_equity: i128,
        now: u64,
        max_prealloc_runs: usize,
    ) -> PyResult<Self> {
        validate_slice_capacity("max_prealloc_runs", max_prealloc_runs, 16, MAX_SLICE_ITEMS)?;
        Ok(Self {
            inner: RiskMonitor::with_preallocated_reject_window(
                config.inner,
                initial_equity,
                TimestampNs(now),
                max_prealloc_runs,
            ),
        })
    }

    fn reserve_reject_window(&mut self, additional: usize) -> PyResult<()> {
        validate_slice_capacity("additional", additional, 16, MAX_SLICE_ITEMS)?;
        self.inner.reserve_reject_window(additional);
        Ok(())
    }

    fn current_mode(&self) -> PyKillSwitchMode {
        self.inner.current_mode().into()
    }

    fn on_equity_update(&mut self, equity: i128) -> Vec<PyRiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.inner.on_equity_update_into(equity, &mut out);
        collect_monitor_actions(&out, count)
    }

    fn on_trade_pnl(&mut self, realized_pnl: i128) -> Vec<PyRiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.inner.on_trade_pnl_into(realized_pnl, &mut out);
        collect_monitor_actions(&out, count)
    }

    fn on_reject(&mut self, now: u64) -> Vec<PyRiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.inner.on_reject_into(TimestampNs(now), &mut out);
        collect_monitor_actions(&out, count)
    }

    fn on_heartbeat(&mut self, now: u64) {
        self.inner.on_heartbeat(TimestampNs(now));
    }

    fn check_deadman(&mut self, now: u64) -> Vec<PyRiskAction> {
        let mut out = [None; RISK_MONITOR_MAX_ACTIONS];
        let count = self.inner.check_deadman_into(TimestampNs(now), &mut out);
        collect_monitor_actions(&out, count)
    }

    fn start_session(&mut self, equity: i128) {
        self.inner.start_session(equity);
    }

    fn rearm(&mut self) -> Option<PyRiskAction> {
        self.inner.rearm().map(|inner| PyRiskAction { inner })
    }

    fn apply_cash_flow(&mut self, amount: i128) -> PyResult<()> {
        self.inner.apply_cash_flow(amount).map_err(risk_error_to_py)
    }
}

// ---------------------------------------------------------------------------
// Rate Limiters, BorrowTracker, LuldBreaker, Stateless Helpers
// ---------------------------------------------------------------------------

#[pyclass(name = "ScaledTokenBucket", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyScaledTokenBucket {
    inner: ScaledTokenBucket,
}

#[pymethods]
impl PyScaledTokenBucket {
    #[new]
    #[pyo3(signature = (capacity, rate_per_sec, initial_ts = 0, exempt_cancels = true))]
    fn new(
        capacity: u64,
        rate_per_sec: u64,
        initial_ts: u64,
        exempt_cancels: bool,
    ) -> PyResult<Self> {
        ScaledTokenBucket::new(
            capacity,
            rate_per_sec,
            TimestampNs(initial_ts),
            exempt_cancels,
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    fn refill(&mut self, now: u64) -> PyResult<()> {
        self.inner
            .refill(TimestampNs(now))
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (now, cost = 1, is_cancel = false))]
    fn try_consume(&mut self, now: u64, cost: u64, is_cancel: bool) -> PyResult<bool> {
        self.inner
            .try_consume(TimestampNs(now), cost, is_cancel)
            .map_err(risk_error_to_py)
    }

    fn scaled_tokens(&self) -> u128 {
        self.inner.scaled_tokens()
    }

    fn whole_tokens(&self) -> u64 {
        self.inner.whole_tokens()
    }
}

#[pyclass(name = "RingSlidingWindow", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyRingSlidingWindow {
    inner: RingSlidingWindow,
}

#[pymethods]
impl PyRingSlidingWindow {
    #[new]
    #[pyo3(signature = (max_commands, window_ns, exempt_cancels = true))]
    fn new(max_commands: usize, window_ns: u64, exempt_cancels: bool) -> PyResult<Self> {
        validate_slice_capacity(
            "max_commands",
            max_commands,
            std::mem::size_of::<TimestampNs>(),
            MAX_SLICE_ITEMS,
        )?;
        RingSlidingWindow::new(max_commands, window_ns, exempt_cancels)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (now, is_cancel = false))]
    fn check_and_record(&mut self, now: u64, is_cancel: bool) -> bool {
        self.inner.check_and_record(TimestampNs(now), is_cancel)
    }

    fn current_count(&self) -> usize {
        self.inner.current_count()
    }
}

#[pyclass(name = "BucketedSlidingWindow", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyBucketedSlidingWindow {
    inner: BucketedSlidingWindow,
}

#[pymethods]
impl PyBucketedSlidingWindow {
    #[new]
    #[pyo3(signature = (max_commands, window_ns, num_buckets, exempt_cancels = true))]
    fn new(
        max_commands: u64,
        window_ns: u64,
        num_buckets: usize,
        exempt_cancels: bool,
    ) -> PyResult<Self> {
        let slots = num_buckets
            .checked_add(1)
            .ok_or_else(|| PyValueError::new_err("num_buckets capacity overflow"))?;
        validate_slice_capacity(
            "num_buckets",
            slots,
            2 * std::mem::size_of::<u64>(),
            MAX_SLICE_ITEMS,
        )?;
        BucketedSlidingWindow::new(max_commands, window_ns, num_buckets, exempt_cancels)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (now, is_cancel = false))]
    fn check_and_record(&mut self, now: u64, is_cancel: bool) -> bool {
        self.inner.check_and_record(TimestampNs(now), is_cancel)
    }
}

#[pyclass(name = "BorrowTracker", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone, Default)]
pub(crate) struct PyBorrowTracker {
    inner: BorrowTracker,
}

#[pymethods]
impl PyBorrowTracker {
    #[new]
    fn new() -> Self {
        Self {
            inner: BorrowTracker::new(),
        }
    }

    fn set_allocated_borrow(&mut self, account: u64, asset: u64, qty: u64) {
        self.inner
            .set_allocated_borrow(AccountId(account), AssetId(asset), qty);
    }

    fn allocated_borrow(&self, account: u64, asset: u64) -> u64 {
        self.inner
            .allocated_borrow(AccountId(account), AssetId(asset))
    }

    fn check_short_locate(
        &self,
        account: u64,
        asset: u64,
        current_position: i128,
        resting_short_sells: u64,
        sell_qty: u64,
    ) -> PyRiskVerdict {
        self.inner
            .check_short_locate(
                AccountId(account),
                AssetId(asset),
                current_position,
                resting_short_sells,
                sell_qty,
            )
            .into()
    }
}

#[pyclass(name = "LuldBreaker", module = "risk_rs._risk_rs")]
#[derive(Debug, Clone)]
pub(crate) struct PyLuldBreaker {
    inner: LuldBreaker,
}

#[pymethods]
impl PyLuldBreaker {
    #[new]
    #[pyo3(signature = (threshold_bps, window_ns, cooldown_ns, initial_price_ticks, now = 0))]
    fn new(
        threshold_bps: u32,
        window_ns: u64,
        cooldown_ns: u64,
        initial_price_ticks: u128,
        now: u64,
    ) -> PyResult<Self> {
        LuldBreaker::new(
            threshold_bps,
            window_ns,
            cooldown_ns,
            initial_price_ticks,
            TimestampNs(now),
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    fn is_halted(&self, now: u64) -> bool {
        self.inner.is_halted(TimestampNs(now))
    }

    fn observe_price(&mut self, price_ticks: u128, now: u64) -> PyRiskVerdict {
        self.inner
            .observe_price(price_ticks, TimestampNs(now))
            .into()
    }
}

#[pyfunction]
#[pyo3(name = "check_otr", signature = (order_messages, fills, cfg, is_cancel = false, is_reduce_only = false))]
fn py_check_otr(
    order_messages: u64,
    fills: u64,
    cfg: &PyOtrConfig,
    is_cancel: bool,
    is_reduce_only: bool,
) -> bool {
    check_otr(order_messages, fills, &cfg.inner, is_cancel, is_reduce_only)
}

#[pyfunction]
#[pyo3(name = "is_risk_reducing_input")]
fn py_is_risk_reducing_input(input: &PyOrderCheckInput) -> bool {
    is_risk_reducing_input(&input.inner)
}

#[pyfunction]
#[pyo3(name = "is_per_instrument_reducing")]
fn py_is_per_instrument_reducing(
    kind: PyInstrumentKind,
    side: PySide,
    qty_lots: u64,
    current_position: i128,
    resting_reducing: u64,
) -> bool {
    is_per_instrument_reducing(
        kind.into(),
        side.into(),
        qty_lots,
        current_position,
        resting_reducing,
    )
}

#[pyfunction]
#[pyo3(name = "compute_order_notional")]
fn py_compute_order_notional(order: &PyNewOrderInput) -> PyResult<u128> {
    match compute_order_notional(&order.inner) {
        Ok(v) => Ok(v),
        Err(RejectReason::ArithmeticOverflow) => {
            Err(risk_error_to_py(RiskError::ArithmeticOverflow))
        }
        Err(r) => Err(PyValueError::new_err(format!(
            "order notional error: {r:?}"
        ))),
    }
}

#[pyfunction]
#[pyo3(name = "check_price_band_and_freshness", signature = (side, limit_price_ticks, quote, now, max_md_age_ns = None, price_band_bps = None))]
fn py_check_price_band_and_freshness(
    side: PySide,
    limit_price_ticks: u128,
    quote: &PyReferenceQuote,
    now: u64,
    max_md_age_ns: Option<u64>,
    price_band_bps: Option<u32>,
) -> PyRiskVerdict {
    check_price_band_and_freshness(
        side.into(),
        limit_price_ticks,
        &quote.inner,
        TimestampNs(now),
        max_md_age_ns,
        price_band_bps,
    )
    .into()
}

#[pyfunction]
#[pyo3(name = "check_reference_prices", signature = (side, limit_price_ticks, quote, now, limits, max_md_age_ns = None))]
fn py_check_reference_prices(
    side: PySide,
    limit_price_ticks: u128,
    quote: Option<PyReferenceQuote>,
    now: u64,
    limits: &PyReferencePriceLimits,
    max_md_age_ns: Option<u64>,
) -> PyRiskVerdict {
    check_reference_prices(
        side.into(),
        limit_price_ticks,
        quote.as_ref().map(|q| &q.inner),
        TimestampNs(now),
        &limits.inner,
        max_md_age_ns,
    )
    .into()
}

#[pyfunction]
#[pyo3(name = "check_account_position_limit")]
fn py_check_account_position_limit(
    account_exposure: &Bound<'_, PyAny>,
    account: u64,
    instrument_id: u64,
    side: PySide,
    qty_lots: u64,
    max_position_abs: i128,
) -> PyResult<PyRiskVerdict> {
    let acct_view =
        AccountViewHandle::from_py(account_exposure, AccountId(account), PoolId::DEFAULT)?;
    let res = check_account_position_limit(
        acct_view.as_dyn(),
        AccountId(account),
        InstrumentId(instrument_id),
        side.into(),
        qty_lots,
        max_position_abs,
    );
    if let Some(err) = acct_view.take_err() {
        return Err(HostViewError::new_err(err.to_string()));
    }
    Ok(res.into())
}

// ---------------------------------------------------------------------------
// LinearMarginTier, LinearTierTable, AdmissionGateConfig, Tokens, Hold, AdmissionGate
// ---------------------------------------------------------------------------

#[pyclass(
    name = "LinearMarginTier",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyLinearMarginTier {
    pub(crate) inner: LinearMarginTier,
}

#[pymethods]
impl PyLinearMarginTier {
    #[new]
    fn new(floor_notional: u128, im_bps: u32, mm_bps: u32) -> Self {
        Self {
            inner: LinearMarginTier {
                floor_notional,
                im_bps,
                mm_bps,
            },
        }
    }

    #[getter]
    fn floor_notional(&self) -> u128 {
        self.inner.floor_notional
    }

    #[getter]
    fn im_bps(&self) -> u32 {
        self.inner.im_bps
    }

    #[getter]
    fn mm_bps(&self) -> u32 {
        self.inner.mm_bps
    }
}

#[pyclass(
    name = "MarginRate",
    module = "risk_rs._risk_rs",
    eq,
    ord,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PyMarginRate {
    pub(crate) inner: MarginRate,
}

#[pymethods]
impl PyMarginRate {
    #[new]
    fn new(num: u64, den: u64) -> PyResult<Self> {
        MarginRate::new(num, den)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[staticmethod]
    fn from_bps(bps: u32) -> PyResult<Self> {
        MarginRate::from_bps(bps)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[getter]
    fn num(&self) -> u64 {
        self.inner.num()
    }

    #[getter]
    fn den(&self) -> u64 {
        self.inner.den()
    }

    fn as_bps(&self) -> Option<u32> {
        self.inner.as_bps()
    }

    fn __repr__(&self) -> String {
        format!("MarginRate({}, {})", self.inner.num(), self.inner.den())
    }
}

#[pyclass(
    name = "Leverage",
    module = "risk_rs._risk_rs",
    eq,
    ord,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PyLeverage {
    pub(crate) inner: Leverage,
}

#[pymethods]
impl PyLeverage {
    #[new]
    #[pyo3(signature = (num, den = 1))]
    fn new(num: u64, den: u64) -> PyResult<Self> {
        Leverage::new(num, den)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[getter]
    fn num(&self) -> u64 {
        self.inner.num()
    }

    #[getter]
    fn den(&self) -> u64 {
        self.inner.den()
    }

    fn initial_rate(&self) -> PyMarginRate {
        PyMarginRate {
            inner: self.inner.initial_rate(),
        }
    }

    fn __repr__(&self) -> String {
        format!("Leverage({}, {})", self.inner.num(), self.inner.den())
    }
}

#[pyclass(
    name = "RationalMarginTier",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyRationalMarginTier {
    pub(crate) inner: RationalMarginTier,
}

#[pymethods]
impl PyRationalMarginTier {
    #[new]
    fn new(
        floor_notional: u128,
        initial_rate: PyMarginRate,
        maintenance_rate: PyMarginRate,
    ) -> Self {
        Self {
            inner: RationalMarginTier {
                floor_notional,
                initial_rate: initial_rate.inner,
                maintenance_rate: maintenance_rate.inner,
            },
        }
    }

    #[staticmethod]
    fn from_max_leverage(
        floor_notional: u128,
        max_leverage: PyLeverage,
        maintenance_fraction: PyMarginRate,
    ) -> PyResult<Self> {
        RationalMarginTier::from_max_leverage(
            floor_notional,
            max_leverage.inner,
            maintenance_fraction.inner,
        )
        .map(|inner| Self { inner })
        .map_err(risk_error_to_py)
    }

    #[getter]
    fn floor_notional(&self) -> u128 {
        self.inner.floor_notional
    }

    #[getter]
    fn initial_rate(&self) -> PyMarginRate {
        PyMarginRate {
            inner: self.inner.initial_rate,
        }
    }

    #[getter]
    fn maintenance_rate(&self) -> PyMarginRate {
        PyMarginRate {
            inner: self.inner.maintenance_rate,
        }
    }
}

#[pyclass(
    name = "LinearTierTable",
    module = "risk_rs._risk_rs",
    eq,
    from_py_object
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PyLinearTierTable {
    pub(crate) inner: LinearTierTable,
}

#[pymethods]
impl PyLinearTierTable {
    #[new]
    #[pyo3(signature = (tiers, cash_quantum = 1))]
    fn new(tiers: Vec<PyLinearMarginTier>, cash_quantum: u128) -> PyResult<Self> {
        let raw: Vec<LinearMarginTier> = tiers.into_iter().map(|t| t.inner).collect();
        LinearTierTable::new(raw, cash_quantum)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[staticmethod]
    #[pyo3(signature = (tiers, cash_quantum = 1))]
    fn from_rational(tiers: Vec<PyRationalMarginTier>, cash_quantum: u128) -> PyResult<Self> {
        LinearTierTable::from_rational(tiers.into_iter().map(|t| t.inner).collect(), cash_quantum)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    #[staticmethod]
    #[pyo3(signature = (im_bps, mm_bps, cash_quantum = 1))]
    fn flat(im_bps: u32, mm_bps: u32, cash_quantum: u128) -> PyResult<Self> {
        LinearTierTable::flat(im_bps, mm_bps, cash_quantum)
            .map(|inner| Self { inner })
            .map_err(risk_error_to_py)
    }

    fn cash_quantum(&self) -> u128 {
        self.inner.cash_quantum()
    }

    fn tiers(&self) -> Vec<PyLinearMarginTier> {
        self.inner
            .tiers()
            .iter()
            .copied()
            .map(|inner| PyLinearMarginTier { inner })
            .collect()
    }

    fn rational_tiers(&self) -> Vec<PyRationalMarginTier> {
        self.inner
            .rational_tiers()
            .iter()
            .copied()
            .map(|inner| PyRationalMarginTier { inner })
            .collect()
    }

    fn rate_denominator(&self) -> u128 {
        self.inner.rate_denominator()
    }

    fn margin_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> PyResult<(i128, i128)> {
        self.inner
            .margin_for_lots(lots, mark_ticks, lot_size, contract_num, contract_den)
            .map_err(risk_error_to_py)
    }

    /// `(initial_margin, maintenance_margin)` under a chosen leverage; maintenance stays tiered.
    fn margin_for_lots_at(
        &self,
        leverage: Option<PyLeverage>,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> PyResult<(i128, i128)> {
        self.inner
            .margin_for_lots_at(
                leverage.map(|l| l.inner),
                lots,
                mark_ticks,
                lot_size,
                contract_num,
                contract_den,
            )
            .map_err(risk_error_to_py)
    }

    /// Maximum leverage of the tier that the notional falls in.
    fn max_leverage_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> PyResult<PyLeverage> {
        self.inner
            .max_leverage_for_lots(lots, mark_ticks, lot_size, contract_num, contract_den)
            .map(|inner| PyLeverage { inner })
            .map_err(risk_error_to_py)
    }

    fn im_for_lots(
        &self,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> PyResult<i128> {
        self.inner
            .im_for_lots(lots, mark_ticks, lot_size, contract_num, contract_den)
            .map_err(risk_error_to_py)
    }
}

#[pyclass(
    name = "AdmissionGateConfig",
    module = "risk_rs._risk_rs",
    eq,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PyAdmissionGateConfig {
    pub(crate) inner: AdmissionGateConfig,
}

#[pymethods]
impl PyAdmissionGateConfig {
    #[new]
    #[pyo3(signature = (
        fill_subset_semantics = PyFillSubsetSemantics::WorstCaseFillSubset,
        fee_treatment = PyFeeTreatment::RestingFeesIncluded,
        option_buyback_policy = None,
        cash_quantum = 1,
        enable_privileged_cap = true,
        initial_order_capacity = 256,
        logical_gate_id = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        fill_subset_semantics: PyFillSubsetSemantics,
        fee_treatment: PyFeeTreatment,
        option_buyback_policy: Option<PyOptionBuybackPolicy>,
        cash_quantum: u128,
        enable_privileged_cap: bool,
        initial_order_capacity: usize,
        logical_gate_id: Option<u64>,
    ) -> PyResult<Self> {
        validate_table_capacity(
            "initial_order_capacity",
            initial_order_capacity,
            0,
            4,
            MAX_HASH_BUCKETS,
        )?;
        Ok(Self {
            inner: AdmissionGateConfig {
                fill_subset_semantics: fill_subset_semantics.into(),
                fee_treatment: fee_treatment.into(),
                option_buyback_policy: option_buyback_policy
                    .map_or(OptionBuybackPolicy::CollateralDelta, |p| p.inner),
                cash_quantum,
                enable_privileged_cap,
                initial_order_capacity,
                logical_gate_id,
            },
        })
    }

    #[getter]
    fn fill_subset_semantics(&self) -> PyFillSubsetSemantics {
        self.inner.fill_subset_semantics.into()
    }

    #[getter]
    fn fee_treatment(&self) -> PyFeeTreatment {
        self.inner.fee_treatment.into()
    }

    #[getter]
    fn cash_quantum(&self) -> u128 {
        self.inner.cash_quantum
    }

    #[getter]
    fn enable_privileged_cap(&self) -> bool {
        self.inner.enable_privileged_cap
    }

    #[getter]
    fn initial_order_capacity(&self) -> usize {
        self.inner.initial_order_capacity
    }

    #[getter]
    fn logical_gate_id(&self) -> Option<u64> {
        self.inner.logical_gate_id
    }

    fn validate(&self) -> PyResult<()> {
        self.inner.validate().map_err(risk_error_to_py)
    }
}

#[pyclass(
    name = "HoldToken",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyHoldToken {
    pub(crate) inner: HoldToken,
}

#[pymethods]
impl PyHoldToken {
    #[getter]
    fn gate_id(&self) -> u64 {
        self.inner.gate_id()
    }

    #[getter]
    fn raw_token(&self) -> u64 {
        self.inner.raw_token()
    }

    fn __repr__(&self) -> String {
        format!(
            "HoldToken(gate_id={}, raw_token={})",
            self.inner.gate_id(),
            self.inner.raw_token()
        )
    }
}

#[pyclass(
    name = "ReplayToken",
    module = "risk_rs._risk_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PyReplayToken {
    pub(crate) inner: ReplayToken,
}

#[pymethods]
impl PyReplayToken {
    #[new]
    fn new(logical_gate_id: Option<u64>, raw_token: u64) -> Self {
        Self {
            inner: ReplayToken::from_parts(logical_gate_id, raw_token),
        }
    }

    #[staticmethod]
    fn from_parts(logical_gate_id: Option<u64>, raw_token: u64) -> Self {
        Self {
            inner: ReplayToken::from_parts(logical_gate_id, raw_token),
        }
    }

    #[getter]
    fn logical_gate_id(&self) -> Option<u64> {
        self.inner.logical_gate_id()
    }

    #[getter]
    fn raw_token(&self) -> u64 {
        self.inner.raw_token()
    }

    fn __repr__(&self) -> String {
        format!(
            "ReplayToken(logical_gate_id={:?}, raw_token={})",
            self.inner.logical_gate_id(),
            self.inner.raw_token()
        )
    }
}

#[pyclass(name = "PrivilegedCap", module = "risk_rs._risk_rs")]
#[derive(Debug)]
pub(crate) struct PyPrivilegedCap {
    pub(crate) inner: PrivilegedCap,
    pub(crate) issued_gate_id: u64,
}

#[pymethods]
impl PyPrivilegedCap {
    #[getter]
    fn gate_id(&self) -> u64 {
        self.issued_gate_id
    }

    fn __copy__(&self) -> PyResult<()> {
        Err(PyTypeError::new_err("PrivilegedCap cannot be copied"))
    }

    fn __deepcopy__(&self, memo: &Bound<'_, PyAny>) -> PyResult<()> {
        let _ = memo;
        Err(PyTypeError::new_err("PrivilegedCap cannot be deep-copied"))
    }

    fn __reduce__(&self) -> PyResult<()> {
        Err(PyTypeError::new_err("PrivilegedCap cannot be pickled"))
    }

    fn __repr__(&self) -> String {
        format!("PrivilegedCap(gate_id={})", self.issued_gate_id)
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingRollbackEntry {
    pslot: usize,
    raw_token: u64,
}

#[derive(Debug)]
struct PendingRollbackQueue {
    entries: Vec<PendingRollbackEntry>,
    capacity: usize,
}

impl PendingRollbackQueue {
    fn try_new(capacity: usize) -> PyResult<Self> {
        let mut entries = Vec::new();
        entries
            .try_reserve(capacity)
            .map_err(|e| PyValueError::new_err(format!("pending_holds allocation failed: {e}")))?;
        Ok(Self { entries, capacity })
    }

    fn push(&mut self, entry: PendingRollbackEntry) {
        if self.entries.len() < self.capacity {
            self.entries.push(entry);
        }
    }
}

#[derive(Debug)]
struct HoldSlotEntry {
    hold: AdmissionHold,
    raw_token: u64,
    settled_flag: Arc<AtomicBool>,
}

#[derive(Debug)]
struct GateCore {
    inner: AdmissionGate,
    logical_gate_id: Option<u64>,
    hold_slots: Vec<Option<HoldSlotEntry>>,
    max_pending_holds: usize,
    active_holds: usize,
    pending_rollbacks: Arc<Mutex<PendingRollbackQueue>>,
    closed: bool,
}

impl GateCore {
    fn find_free_slot(&self) -> Option<usize> {
        if self.active_holds >= self.max_pending_holds {
            return None;
        }
        self.hold_slots.iter().position(Option::is_none)
    }

    fn rollback_slot_inner(&mut self, pslot: usize, raw_token: u64) -> bool {
        if let Some(slot_opt) = self.hold_slots.get_mut(pslot)
            && let Some(entry) = slot_opt.as_ref()
            && entry.raw_token == raw_token
            && let Some(entry) = slot_opt.take()
        {
            entry.settled_flag.store(true, Ordering::Release);
            self.active_holds = self.active_holds.saturating_sub(1);
            self.inner.rollback(entry.hold);
            return true;
        }
        false
    }

    fn rollback_by_raw_token(&mut self, raw_token: u64) -> bool {
        for idx in 0..self.hold_slots.len() {
            if let Some(entry) = self.hold_slots[idx].as_ref()
                && entry.raw_token == raw_token
                && let Some(entry) = self.hold_slots[idx].take()
            {
                entry.settled_flag.store(true, Ordering::Release);
                self.active_holds = self.active_holds.saturating_sub(1);
                self.inner.rollback(entry.hold);
                return true;
            }
        }
        false
    }

    fn drain_pending_rollbacks(&mut self) {
        let mut drained: Option<Vec<PendingRollbackEntry>> = None;
        if let Ok(mut q) = self.pending_rollbacks.lock()
            && !q.entries.is_empty()
        {
            drained = Some(std::mem::take(&mut q.entries));
        }
        if let Some(entries) = drained {
            for entry in entries {
                self.rollback_slot_inner(entry.pslot, entry.raw_token);
            }
        }
    }

    fn close_all(&mut self) {
        self.drain_pending_rollbacks();
        for slot_opt in &mut self.hold_slots {
            if let Some(entry) = slot_opt.take() {
                entry.settled_flag.store(true, Ordering::Release);
                self.active_holds = self.active_holds.saturating_sub(1);
                self.inner.rollback(entry.hold);
            }
        }
        self.closed = true;
    }
}

impl Drop for GateCore {
    fn drop(&mut self) {
        self.close_all();
    }
}

#[pyclass(name = "Hold", module = "risk_rs._risk_rs")]
pub(crate) struct PyHold {
    gate: Py<PyAdmissionGate>,
    pending_rollbacks: Arc<Mutex<PendingRollbackQueue>>,
    settled_flag: Arc<AtomicBool>,
    pslot: usize,
    hold_token: HoldToken,
    replay_token: ReplayToken,
    instrument_id: u64,
    reserved_cash: i128,
    reserved_base: u128,
    is_resize: bool,
    pool_id: u64,
}

impl PyHold {
    fn finalize_unsettled(&mut self, py: Python<'_>) {
        if self.settled_flag.swap(true, Ordering::AcqRel) {
            return;
        }
        let prev_err = PyErr::take(py);
        match self.gate.try_borrow_mut(py) {
            Ok(mut gate_guard) => {
                if !gate_guard.core.closed {
                    gate_guard.core.drain_pending_rollbacks();
                    let rolled_back = gate_guard
                        .core
                        .rollback_slot_inner(self.pslot, self.hold_token.raw_token());
                    drop(gate_guard);
                    if rolled_back {
                        let _ = PyErr::warn(
                            py,
                            &py.get_type::<PyResourceWarning>(),
                            c"unsettled Hold garbage-collected; rolled back automatically",
                            1,
                        );
                    }
                }
            }
            Err(_) => {
                if let Ok(mut q) = self.pending_rollbacks.lock() {
                    q.push(PendingRollbackEntry {
                        pslot: self.pslot,
                        raw_token: self.hold_token.raw_token(),
                    });
                }
                let _ = PyErr::warn(
                    py,
                    &py.get_type::<PyResourceWarning>(),
                    c"unsettled Hold garbage-collected while AdmissionGate was borrowed; queued for rollback",
                    1,
                );
            }
        }
        let _ = PyErr::take(py);
        if let Some(err) = prev_err {
            err.restore(py);
        }
    }
}

impl Drop for PyHold {
    fn drop(&mut self) {
        if self.settled_flag.load(Ordering::Acquire) {
            return;
        }
        Python::attach(|py| self.finalize_unsettled(py));
    }
}

#[pymethods]
impl PyHold {
    #[getter]
    fn token(&self) -> PyHoldToken {
        PyHoldToken {
            inner: self.hold_token,
        }
    }

    #[getter]
    fn replay_token(&self) -> PyReplayToken {
        PyReplayToken {
            inner: self.replay_token,
        }
    }

    #[getter]
    fn raw_token(&self) -> u64 {
        self.hold_token.raw_token()
    }

    #[getter]
    fn gate_id(&self) -> u64 {
        self.hold_token.gate_id()
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.instrument_id
    }

    #[getter]
    fn pool_id(&self) -> u64 {
        self.pool_id
    }

    #[getter]
    fn reserved_cash(&self) -> i128 {
        self.reserved_cash
    }

    #[getter]
    fn reserved_base(&self) -> u128 {
        self.reserved_base
    }

    #[getter]
    fn is_resize(&self) -> bool {
        self.is_resize
    }

    #[getter]
    fn approved(&self) -> bool {
        true
    }

    #[getter]
    fn reason(&self) -> Option<PyRejectReason> {
        None
    }

    fn is_approved(&self) -> bool {
        true
    }

    #[getter]
    fn is_settled(&self) -> bool {
        self.settled_flag.load(Ordering::Acquire)
    }

    fn commit(&mut self, py: Python<'_>, order_id: u64) -> PyResult<PyCommitOutcome> {
        if self.settled_flag.load(Ordering::Acquire) {
            return Err(HoldError::new_err("hold already settled or invalidated"));
        }
        let mut gate_guard = self
            .gate
            .try_borrow_mut(py)
            .map_err(|_| HoldError::new_err("AdmissionGate is currently mutably borrowed"))?;
        if gate_guard.core.closed {
            return Err(HoldError::new_err("AdmissionGate is closed"));
        }
        gate_guard.core.drain_pending_rollbacks();
        let entry_opt = gate_guard
            .core
            .hold_slots
            .get_mut(self.pslot)
            .and_then(|s| {
                if s.as_ref()
                    .is_some_and(|e| e.raw_token == self.hold_token.raw_token())
                {
                    s.take()
                } else {
                    None
                }
            });
        let Some(entry) = entry_opt else {
            self.settled_flag.store(true, Ordering::Release);
            return Err(HoldError::new_err("hold already settled or invalidated"));
        };
        entry.settled_flag.store(true, Ordering::Release);
        gate_guard.core.active_holds = gate_guard.core.active_holds.saturating_sub(1);
        match gate_guard
            .core
            .inner
            .commit_with_outcome(entry.hold, OrderId(order_id))
        {
            Ok(outcome) => Ok(outcome.into()),
            Err(foreign_hold) => {
                core::mem::forget(foreign_hold);
                Err(HoldError::new_err("hold does not belong to this gate"))
            }
        }
    }

    fn rollback(&mut self, py: Python<'_>) -> PyResult<()> {
        if self.settled_flag.load(Ordering::Acquire) {
            return Err(HoldError::new_err("hold already settled or invalidated"));
        }
        let mut gate_guard = self
            .gate
            .try_borrow_mut(py)
            .map_err(|_| HoldError::new_err("AdmissionGate is currently mutably borrowed"))?;
        if gate_guard.core.closed {
            return Err(HoldError::new_err("AdmissionGate is closed"));
        }
        gate_guard.core.drain_pending_rollbacks();
        let ok = gate_guard
            .core
            .rollback_slot_inner(self.pslot, self.hold_token.raw_token());
        self.settled_flag.store(true, Ordering::Release);
        if !ok {
            return Err(HoldError::new_err("hold already settled or invalidated"));
        }
        Ok(())
    }

    fn __enter__<'py>(slf: PyRef<'py, Self>) -> PyResult<PyRef<'py, Self>> {
        if slf.settled_flag.load(Ordering::Acquire) {
            return Err(HoldError::new_err("hold already settled or invalidated"));
        }
        if let Ok(gate_guard) = slf.gate.try_borrow(slf.py())
            && gate_guard.core.closed
        {
            return Err(HoldError::new_err("AdmissionGate is closed"));
        }
        Ok(slf)
    }

    #[pyo3(signature = (exc_type = None, exc_val = None, exc_tb = None))]
    fn __exit__(
        &mut self,
        py: Python<'_>,
        exc_type: Option<&Bound<'_, PyAny>>,
        exc_val: Option<&Bound<'_, PyAny>>,
        exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> bool {
        // Named without an underscore because Python sees these names.
        let _ = (exc_type, exc_val, exc_tb);
        if self.settled_flag.swap(true, Ordering::AcqRel) {
            return false;
        }
        match self.gate.try_borrow_mut(py) {
            Ok(mut gate_guard) => {
                if !gate_guard.core.closed {
                    gate_guard.core.drain_pending_rollbacks();
                    let _ = gate_guard
                        .core
                        .rollback_slot_inner(self.pslot, self.hold_token.raw_token());
                }
            }
            Err(_) => {
                if let Ok(mut q) = self.pending_rollbacks.lock() {
                    q.push(PendingRollbackEntry {
                        pslot: self.pslot,
                        raw_token: self.hold_token.raw_token(),
                    });
                }
            }
        }
        false
    }

    fn __del__(&mut self, py: Python<'_>) {
        self.finalize_unsettled(py);
    }

    fn __copy__(&self) -> PyResult<()> {
        Err(PyTypeError::new_err("Hold cannot be copied"))
    }

    fn __deepcopy__(&self, memo: &Bound<'_, PyAny>) -> PyResult<()> {
        let _ = memo;
        Err(PyTypeError::new_err("Hold cannot be deep-copied"))
    }
}

/// Transactional admission gate with RAII-style [`Hold`] reservations.
///
/// Note: `AdmissionGate.create(..., pending_holds=...)` enforces a Python binding cap of
/// `1,048,576` (`2**20`, `MAX_PENDING_HOLDS`) pending holds, which is stricter than
/// `risk-core`'s `2**24 - 1` slot limit, to bound per-gate preallocation; values above
/// `1,048,576` raise `ValueError`.
#[pyclass(name = "AdmissionGate", module = "risk_rs._risk_rs")]
pub(crate) struct PyAdmissionGate {
    core: GateCore,
    pending_rollbacks: Arc<Mutex<PendingRollbackQueue>>,
}

impl PyAdmissionGate {
    fn ensure_open(&mut self) -> PyResult<()> {
        self.core.drain_pending_rollbacks();
        if self.core.closed {
            return Err(HoldError::new_err("AdmissionGate is closed"));
        }
        Ok(())
    }

    /// Runs `f` with the host objects and raises the first exception of any of them.
    fn with_host<T>(
        &mut self,
        (account, pool): (u64, PoolId),
        account_exposure: &Bound<'_, PyAny>,
        fee_model: &Bound<'_, PyAny>,
        oracle: Option<&Bound<'_, PyAny>>,
        f: impl FnOnce(
            &mut AdmissionGate,
            &dyn AccountExposureView,
            &dyn FeeModel,
            Option<&dyn MarginOracle>,
        ) -> T,
    ) -> PyResult<T> {
        let acct_view = AccountViewHandle::from_py(account_exposure, AccountId(account), pool)?;
        let fee_h = FeeModelHandle::from_py(fee_model);
        let oracle_h = oracle.map(OracleHandle::from_py);
        let res = f(
            &mut self.core.inner,
            acct_view.as_dyn(),
            fee_h.as_dyn(),
            oracle_h.as_ref().map(OracleHandle::as_dyn),
        );
        if let Some(err) = acct_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        if let Some(err) = oracle_h.as_ref().and_then(OracleHandle::take_err) {
            return Err(MarginOracleError::new_err(err.to_string()));
        }
        Ok(res)
    }

    fn pool_of(&self, instrument_id: u64) -> PoolId {
        self.core
            .inner
            .instrument_pool(InstrumentId(instrument_id))
            .unwrap_or_default()
    }

    fn store_hold(
        &mut self,
        py: Python<'_>,
        slf_py: Py<PyAdmissionGate>,
        pslot: usize,
        hold: AdmissionHold,
    ) -> PyHold {
        let hold_token = hold.token();
        let replay_token = hold.replay_token();
        let raw_token = hold_token.raw_token();
        let instrument_id = hold.instrument().0;
        let reserved_cash = hold.reserved_cash();
        let reserved_base = hold.reserved_base();
        let is_resize = hold.is_resize();
        let pool_id = hold.pool().0;
        let settled_flag = Arc::new(AtomicBool::new(false));
        self.core.hold_slots[pslot] = Some(HoldSlotEntry {
            hold,
            raw_token,
            settled_flag: Arc::clone(&settled_flag),
        });
        self.core.active_holds += 1;
        let _ = py;
        PyHold {
            gate: slf_py,
            pending_rollbacks: Arc::clone(&self.pending_rollbacks),
            settled_flag,
            pslot,
            hold_token,
            replay_token,
            instrument_id,
            reserved_cash,
            reserved_base,
            is_resize,
            pool_id,
        }
    }
}

#[pymethods]
impl PyAdmissionGate {
    /// Create a new `AdmissionGate` and optional `PrivilegedCap`.
    ///
    /// `pending_holds` must be in `1..=1_048_576` (`2**20`, `MAX_PENDING_HOLDS`).
    /// This Python binding cap is stricter than `risk-core`'s `2**24 - 1` slot limit
    /// to bound per-gate preallocation; larger values raise `ValueError`.
    #[staticmethod]
    #[pyo3(signature = (
        config,
        tier_table,
        pending_holds = 256,
        accounts = 16,
        lines = 16,
        orders = None,
    ))]
    fn create(
        config: PyAdmissionGateConfig,
        tier_table: &PyLinearTierTable,
        pending_holds: usize,
        accounts: usize,
        lines: usize,
        orders: Option<usize>,
    ) -> PyResult<(Self, Option<PyPrivilegedCap>)> {
        if pending_holds == 0 {
            return Err(risk_error_to_py(RiskError::InvalidConfig(
                "pending_holds capacity must be positive",
            )));
        }
        validate_slice_capacity(
            "pending_holds",
            pending_holds,
            std::mem::size_of::<Option<HoldSlotEntry>>(),
            MAX_PENDING_HOLDS,
        )?;
        validate_table_capacity("accounts", accounts, 0, 4, MAX_HASH_BUCKETS)?;
        let lines_doubled = lines
            .checked_mul(2)
            .ok_or_else(|| PyValueError::new_err("lines capacity overflow"))?;
        validate_table_capacity("lines", lines_doubled, 0, 4, MAX_HASH_BUCKETS)?;
        let orders_cap = orders.unwrap_or(config.inner.initial_order_capacity);
        validate_table_capacity(
            "initial_order_capacity",
            config.inner.initial_order_capacity,
            0,
            4,
            MAX_HASH_BUCKETS,
        )?;
        validate_table_capacity("orders", orders_cap, 0, 4, MAX_HASH_BUCKETS)?;

        let mut hold_slots = Vec::new();
        hold_slots
            .try_reserve_exact(pending_holds)
            .map_err(|e| PyValueError::new_err(format!("pending_holds allocation failed: {e}")))?;
        let pending_rollbacks = Arc::new(Mutex::new(PendingRollbackQueue::try_new(pending_holds)?));
        hold_slots.resize_with(pending_holds, || None);

        let (inner, cap_opt) = AdmissionGate::with_capacities(
            config.inner,
            tier_table.inner.clone(),
            accounts,
            lines,
            orders_cap,
            pending_holds,
        )
        .map_err(risk_error_to_py)?;

        let gate_id = inner.gate_id();

        let gate = Self {
            core: GateCore {
                inner,
                logical_gate_id: config.inner.logical_gate_id,
                hold_slots,
                max_pending_holds: pending_holds,
                active_holds: 0,
                pending_rollbacks: Arc::clone(&pending_rollbacks),
                closed: false,
            },
            pending_rollbacks,
        };
        let py_cap = cap_opt.map(|c| PyPrivilegedCap {
            inner: c,
            issued_gate_id: gate_id,
        });
        Ok((gate, py_cap))
    }

    #[getter]
    fn gate_id(&self) -> u64 {
        self.core.inner.gate_id()
    }

    #[getter]
    fn pending_hold_capacity(&self) -> usize {
        self.core.max_pending_holds
    }

    #[getter]
    fn pending_hold_count(&mut self) -> usize {
        self.core.drain_pending_rollbacks();
        self.core.active_holds
    }

    #[getter]
    fn is_closed(&self) -> bool {
        self.core.closed
    }

    fn close(&mut self) {
        if !self.core.closed {
            self.core.close_all();
        }
    }

    fn __del__(&mut self) {
        if !self.core.closed {
            self.core.close_all();
        }
    }

    fn hierarchy_set_scope_limits(
        &mut self,
        scope: PyScopeKey,
        limits: PyScopeLimits,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .hierarchy_mut()
            .set_scope_limits(scope.inner, limits.inner)
            .map_err(risk_error_to_py)
    }

    /// Activate one reduce-only cause of a market; returns `True` if it was not active.
    fn hierarchy_set_reduce_only_cause(
        &mut self,
        instrument_id: u64,
        cause: PyReduceOnlyCause,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        market::set_cause(self.core.inner.hierarchy_mut(), instrument_id, cause, true)
    }

    /// Clear one reduce-only cause of a market; returns `True` if it was active.
    fn hierarchy_clear_reduce_only_cause(
        &mut self,
        instrument_id: u64,
        cause: PyReduceOnlyCause,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        market::set_cause(self.core.inner.hierarchy_mut(), instrument_id, cause, false)
    }

    /// Set when the rules of a market expire, or remove the expiry with `None`.
    fn hierarchy_set_market_rules_expiry(
        &mut self,
        instrument_id: u64,
        expires_at: Option<u64>,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        Ok(market::set_expiry(
            self.core.inner.hierarchy_mut(),
            instrument_id,
            expires_at,
        ))
    }

    /// Every cause active on a market at `now`, in reporting order.
    fn hierarchy_reduce_only_causes(
        &mut self,
        instrument_id: u64,
        now: u64,
    ) -> PyResult<Vec<PyReduceOnlyCause>> {
        self.ensure_open()?;
        Ok(market::causes(
            self.core.inner.hierarchy(),
            instrument_id,
            now,
        ))
    }

    /// Resting orders of a market that add exposure. `positions` maps each account with resting
    /// orders in the market to its signed position in lots.
    fn exposure_adding_orders(
        &mut self,
        instrument_id: u64,
        positions: BTreeMap<u64, i64>,
    ) -> PyResult<Vec<PyExposureAddingOrder>> {
        self.ensure_open()?;
        market::exposure_adding_orders(&self.core.inner, instrument_id, &positions)
    }

    fn pre_register(&mut self, account: u64, scope_chain: Vec<PyScopeKey>) -> PyResult<()> {
        self.ensure_open()?;
        let arr = scope_chain_array(&scope_chain)?;
        self.core.inner.pre_register(AccountId(account), &arr);
        Ok(())
    }

    fn pre_register_account_line(&mut self, account: u64, instrument_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .pre_register_account_line(AccountId(account), InstrumentId(instrument_id));
        Ok(())
    }

    fn pre_register_instruments(&mut self, account: u64, instrument_ids: Vec<u64>) -> PyResult<()> {
        self.ensure_open()?;
        let ids: Vec<InstrumentId> = instrument_ids.into_iter().map(InstrumentId).collect();
        self.core
            .inner
            .pre_register_instruments(AccountId(account), &ids);
        Ok(())
    }

    fn update_mark(
        &mut self,
        instrument_id: u64,
        mark_price_ticks: u128,
        index_price_ticks: u128,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core.inner.update_mark(
            InstrumentId(instrument_id),
            mark_price_ticks,
            index_price_ticks,
        );
        Ok(())
    }

    fn refresh_mark(
        &mut self,
        instrument_id: u64,
        price_source: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        if let Ok(snap) = price_source.extract::<PyStaticPriceSource>() {
            return Ok(self
                .core
                .inner
                .refresh_mark(InstrumentId(instrument_id), &snap));
        }
        let cb = PyPriceSourceCallback {
            obj: price_source.clone(),
            last_err: RefCell::new(None),
        };
        let res = self
            .core
            .inner
            .refresh_mark(InstrumentId(instrument_id), &cb);
        if let Ok(mut err_slot) = cb.last_err.try_borrow_mut()
            && let Some(err) = err_slot.take()
        {
            return Err(HostViewError::new_err(err.to_string()));
        }
        Ok(res)
    }

    fn refresh_marks(
        &mut self,
        instrument_ids: Vec<u64>,
        price_source: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.ensure_open()?;
        let ids: Vec<InstrumentId> = instrument_ids.into_iter().map(InstrumentId).collect();
        if let Ok(snap) = price_source.extract::<PyStaticPriceSource>() {
            self.core.inner.refresh_marks(&ids, &snap);
            return Ok(());
        }
        let cb = PyPriceSourceCallback {
            obj: price_source.clone(),
            last_err: RefCell::new(None),
        };
        self.core.inner.refresh_marks(&ids, &cb);
        if let Ok(mut err_slot) = cb.last_err.try_borrow_mut()
            && let Some(err) = err_slot.take()
        {
            return Err(HostViewError::new_err(err.to_string()));
        }
        Ok(())
    }

    #[pyo3(signature = (
        ctx,
        order,
        account_exposure,
        scope_exposure,
        fee_model,
        oracle = None,
        quote = None,
        now = 0,
        positions_version = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn reserve<'py>(
        slf: &Bound<'py, Self>,
        ctx: &PyRiskContext,
        order: &PyNewOrderInput,
        account_exposure: &Bound<'py, PyAny>,
        scope_exposure: &Bound<'py, PyAny>,
        fee_model: &Bound<'py, PyAny>,
        oracle: Option<&Bound<'py, PyAny>>,
        quote: Option<PyReferenceQuote>,
        now: u64,
        positions_version: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let slf_py: Py<PyAdmissionGate> = slf.clone().unbind();
        let mut guard = slf.borrow_mut();
        guard.ensure_open()?;
        let Some(pslot) = guard.core.find_free_slot() else {
            return Err(HoldTableFullError::new_err(
                "AdmissionGate pending_holds table is full",
            ));
        };
        let pool = guard.core.inner.instrument_pool(ctx.inner.instrument);
        let acct_view = AccountViewHandle::from_py(
            account_exposure,
            ctx.inner.account,
            pool.unwrap_or_default(),
        )?;
        let scope_view = ScopeViewHandle::from_py(scope_exposure);
        let fee_h = FeeModelHandle::from_py(fee_model);
        let oracle_h = oracle.map(OracleHandle::from_py);
        let oracle_dyn = oracle_h.as_ref().map(OracleHandle::as_dyn);

        let res = match positions_version {
            Some(ver) => guard.core.inner.reserve_with_positions_version(
                &ctx.inner,
                &order.inner,
                acct_view.as_dyn(),
                scope_view.as_dyn(),
                fee_h.as_dyn(),
                oracle_dyn,
                quote.as_ref().map(|q| &q.inner),
                TimestampNs(now),
                ver,
            ),
            None => guard.core.inner.reserve(
                &ctx.inner,
                &order.inner,
                acct_view.as_dyn(),
                scope_view.as_dyn(),
                fee_h.as_dyn(),
                oracle_dyn,
                quote.as_ref().map(|q| &q.inner),
                TimestampNs(now),
            ),
        };
        if let Some(err) = acct_view.take_err().or_else(|| scope_view.take_err()) {
            return Err(HostViewError::new_err(err.to_string()));
        }
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        if let Some(err) = oracle_h.as_ref().and_then(OracleHandle::take_err) {
            return Err(MarginOracleError::new_err(err.to_string()));
        }
        match res {
            Ok(hold) => {
                let py_hold = guard.store_hold(py, slf_py, pslot, hold);
                Ok(Bound::new(py, py_hold)?.into_any())
            }
            Err(reason) => {
                let verdict = PyRiskVerdict {
                    inner: RiskVerdict::Rejected(reason),
                };
                Ok(Bound::new(py, verdict)?.into_any())
            }
        }
    }

    #[pyo3(signature = (
        ctx,
        order_id,
        old_shape,
        new_shape,
        account_exposure,
        scope_exposure,
        fee_model,
        oracle = None,
        quote = None,
        now = 0,
        positions_version = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn resize<'py>(
        slf: &Bound<'py, Self>,
        ctx: &PyRiskContext,
        order_id: u64,
        old_shape: &PyOrderShape,
        new_shape: &PyOrderShape,
        account_exposure: &Bound<'py, PyAny>,
        scope_exposure: &Bound<'py, PyAny>,
        fee_model: &Bound<'py, PyAny>,
        oracle: Option<&Bound<'py, PyAny>>,
        quote: Option<PyReferenceQuote>,
        now: u64,
        positions_version: Option<u64>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let slf_py: Py<PyAdmissionGate> = slf.clone().unbind();
        let mut guard = slf.borrow_mut();
        guard.ensure_open()?;
        let Some(pslot) = guard.core.find_free_slot() else {
            return Err(HoldTableFullError::new_err(
                "AdmissionGate pending_holds table is full",
            ));
        };
        let pool = guard.core.inner.instrument_pool(ctx.inner.instrument);
        let acct_view = AccountViewHandle::from_py(
            account_exposure,
            ctx.inner.account,
            pool.unwrap_or_default(),
        )?;
        let scope_view = ScopeViewHandle::from_py(scope_exposure);
        let fee_h = FeeModelHandle::from_py(fee_model);
        let oracle_h = oracle.map(OracleHandle::from_py);
        let oracle_dyn = oracle_h.as_ref().map(OracleHandle::as_dyn);

        let res = match positions_version {
            Some(ver) => guard.core.inner.resize_with_positions_version(
                &ctx.inner,
                OrderId(order_id),
                &old_shape.inner,
                &new_shape.inner,
                acct_view.as_dyn(),
                scope_view.as_dyn(),
                fee_h.as_dyn(),
                oracle_dyn,
                quote.as_ref().map(|q| &q.inner),
                TimestampNs(now),
                ver,
            ),
            None => guard.core.inner.resize(
                &ctx.inner,
                OrderId(order_id),
                &old_shape.inner,
                &new_shape.inner,
                acct_view.as_dyn(),
                scope_view.as_dyn(),
                fee_h.as_dyn(),
                oracle_dyn,
                quote.as_ref().map(|q| &q.inner),
                TimestampNs(now),
            ),
        };
        if let Some(err) = acct_view.take_err().or_else(|| scope_view.take_err()) {
            return Err(HostViewError::new_err(err.to_string()));
        }
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        if let Some(err) = oracle_h.as_ref().and_then(OracleHandle::take_err) {
            return Err(MarginOracleError::new_err(err.to_string()));
        }
        match res {
            Ok(hold) => {
                let py_hold = guard.store_hold(py, slf_py, pslot, hold);
                Ok(Bound::new(py, py_hold)?.into_any())
            }
            Err(reason) => {
                let verdict = PyRiskVerdict {
                    inner: RiskVerdict::Rejected(reason),
                };
                Ok(Bound::new(py, verdict)?.into_any())
            }
        }
    }

    fn evaluate_privileged<'py>(
        slf: &Bound<'py, Self>,
        cap: &PyPrivilegedCap,
        origin: PyPrivilegedOrigin,
        ctx: &PyRiskContext,
        order: &PyNewOrderInput,
        account_exposure: &Bound<'py, PyAny>,
        fee_model: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let slf_py: Py<PyAdmissionGate> = slf.clone().unbind();
        let mut guard = slf.borrow_mut();
        guard.ensure_open()?;
        if cap.issued_gate_id != guard.core.inner.gate_id() {
            return Err(PrivilegedCapError::new_err(
                "PrivilegedCap does not belong to this AdmissionGate",
            ));
        }
        let Some(pslot) = guard.core.find_free_slot() else {
            return Err(HoldTableFullError::new_err(
                "AdmissionGate pending_holds table is full",
            ));
        };
        let pool = guard.core.inner.instrument_pool(ctx.inner.instrument);
        let acct_view = AccountViewHandle::from_py(
            account_exposure,
            ctx.inner.account,
            pool.unwrap_or_default(),
        )?;
        let fee_h = FeeModelHandle::from_py(fee_model);

        let res = guard.core.inner.evaluate_privileged(
            &cap.inner,
            origin.into(),
            &ctx.inner,
            &order.inner,
            acct_view.as_dyn(),
            fee_h.as_dyn(),
        );
        if let Some(err) = acct_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        match res {
            Ok(hold) => {
                let py_hold = guard.store_hold(py, slf_py, pslot, hold);
                Ok(Bound::new(py, py_hold)?.into_any())
            }
            Err(reason) => {
                let verdict = PyRiskVerdict {
                    inner: RiskVerdict::Rejected(reason),
                };
                Ok(Bound::new(py, verdict)?.into_any())
            }
        }
    }

    fn rollback_token(&mut self, token: PyHoldToken) -> PyResult<bool> {
        self.ensure_open()?;
        if token.inner.gate_id() != self.core.inner.gate_id() {
            return Ok(false);
        }
        if self.core.rollback_by_raw_token(token.inner.raw_token()) {
            return Ok(true);
        }
        Ok(self.core.inner.rollback_token(token.inner))
    }

    fn rollback_replay_token(&mut self, token: PyReplayToken) -> PyResult<bool> {
        self.ensure_open()?;
        if token.inner.logical_gate_id() != self.core.logical_gate_id {
            return Ok(false);
        }
        if self.core.rollback_by_raw_token(token.inner.raw_token()) {
            return Ok(true);
        }
        Ok(self.core.inner.rollback_replay_token(token.inner))
    }

    fn rollback_replayed_token(&mut self, raw_token: u64) -> PyResult<bool> {
        self.ensure_open()?;
        if self.core.logical_gate_id.is_some() {
            return Ok(false);
        }
        if self.core.rollback_by_raw_token(raw_token) {
            return Ok(true);
        }
        Ok(self.core.inner.rollback_replayed_token(raw_token))
    }

    fn rebind_token(&mut self, raw_token: u64) -> PyResult<Option<PyHoldToken>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .rebind_token(raw_token)
            .map(|inner| PyHoldToken { inner }))
    }

    fn rebind_replay_token(&mut self, token: PyReplayToken) -> PyResult<Option<PyHoldToken>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .rebind_replay_token(token.inner)
            .map(|inner| PyHoldToken { inner }))
    }

    fn mark_pending_cancel(&mut self, order_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .mark_pending_cancel(OrderId(order_id))
            .map_err(risk_error_to_py)
    }

    fn on_fill(
        &mut self,
        order_id: u64,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .on_fill(OrderId(order_id), filled_lots, fill_cash_quanta, fee_quanta);
        Ok(())
    }

    fn on_fill_at(
        &mut self,
        order_id: u64,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
        fill_time: u64,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core.inner.on_fill_at(
            OrderId(order_id),
            filled_lots,
            fill_cash_quanta,
            fee_quanta,
            TimestampNs(fill_time),
        );
        Ok(())
    }

    fn set_open_interest_limit(
        &mut self,
        instrument_id: u64,
        config: Option<PyOpenInterestConfig>,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .set_open_interest_limit(InstrumentId(instrument_id), config.map(|c| c.inner));
        Ok(())
    }

    fn update_open_interest(
        &mut self,
        instrument_id: u64,
        open_interest: u128,
        cap: u128,
        timestamp: u64,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        self.core
            .inner
            .update_open_interest(
                InstrumentId(instrument_id),
                OpenInterestData {
                    open_interest,
                    cap,
                    timestamp: TimestampNs(timestamp),
                },
            )
            .map_err(risk_error_to_py)
    }

    fn update_account_open_interest_capacity(
        &mut self,
        account: u64,
        instrument_id: u64,
        available: u128,
        timestamp: u64,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        self.core
            .inner
            .update_account_open_interest_capacity(
                AccountId(account),
                InstrumentId(instrument_id),
                AccountOpenInterestCapacity {
                    available,
                    timestamp: TimestampNs(timestamp),
                },
            )
            .map_err(risk_error_to_py)
    }

    fn clear_open_interest_data(&mut self, instrument_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .clear_open_interest_data(InstrumentId(instrument_id))
            .map_err(risk_error_to_py)
    }

    fn acknowledge_untimed_open_interest_fills(&mut self, instrument_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .acknowledge_untimed_open_interest_fills(InstrumentId(instrument_id))
            .map_err(risk_error_to_py)
    }

    #[pyo3(signature = (instrument_id, account = None))]
    fn open_interest_usage(
        &mut self,
        instrument_id: u64,
        account: Option<u64>,
    ) -> PyResult<Option<PyOpenInterestUsage>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .open_interest_usage(InstrumentId(instrument_id), account.map(AccountId))
            .map(|inner| PyOpenInterestUsage { inner }))
    }

    fn set_funding(
        &mut self,
        instrument_id: u64,
        config: PyFundingConfig,
        data: PyFundingData,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .set_funding(InstrumentId(instrument_id), config.inner, data.inner)
            .map_err(risk_error_to_py)
    }

    fn clear_funding(&mut self, instrument_id: u64) -> PyResult<bool> {
        self.ensure_open()?;
        Ok(self.core.inner.clear_funding(InstrumentId(instrument_id)))
    }

    fn update_funding(&mut self, instrument_id: u64, data: PyFundingData) -> PyResult<bool> {
        self.ensure_open()?;
        self.core
            .inner
            .update_funding(InstrumentId(instrument_id), data.inner)
            .map_err(risk_error_to_py)
    }

    fn record_funding_payment(
        &mut self,
        account: u64,
        instrument_id: u64,
        payment: PyFundingPayment,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        self.core
            .inner
            .record_funding_payment(
                AccountId(account),
                InstrumentId(instrument_id),
                payment.inner,
            )
            .map_err(risk_error_to_py)
    }

    fn restart_funding_counters(&mut self, account: u64, instrument_id: u64) -> PyResult<bool> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .restart_funding_counters(AccountId(account), InstrumentId(instrument_id)))
    }

    fn funding_paid(&mut self, account: u64, instrument_id: u64) -> PyResult<PyFundingPaid> {
        self.ensure_open()?;
        Ok(PyFundingPaid {
            inner: self
                .core
                .inner
                .funding()
                .paid(AccountId(account), InstrumentId(instrument_id)),
        })
    }

    fn funding_terms(
        &mut self,
        account: u64,
        instrument_id: u64,
    ) -> PyResult<Option<PyFundingTerms>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .funding()
            .terms(AccountId(account), InstrumentId(instrument_id))
            .map(|inner| PyFundingTerms { inner }))
    }

    fn release(&mut self, order_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core.inner.release(OrderId(order_id));
        Ok(())
    }

    fn reconcile_scope_orders(&mut self, host_counts: Vec<(PyScopeKey, u32)>) -> PyResult<()> {
        self.ensure_open()?;
        let converted = convert_reconcile_counts(host_counts)?;
        self.core
            .inner
            .reconcile_scope_orders(&converted)
            .map_err(risk_error_to_py)
    }

    /// Chooses the leverage of `account` on `instrument_id`; `None` returns to the tier table.
    #[pyo3(signature = (
        account,
        instrument_id,
        leverage,
        account_exposure,
        fee_model,
        oracle = None,
    ))]
    fn set_leverage(
        &mut self,
        account: u64,
        instrument_id: u64,
        leverage: Option<PyLeverage>,
        account_exposure: &Bound<'_, PyAny>,
        fee_model: &Bound<'_, PyAny>,
        oracle: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        let pool = self
            .core
            .inner
            .instrument_pool(InstrumentId(instrument_id))
            .unwrap_or_default();
        let acct_view = AccountViewHandle::from_py(account_exposure, AccountId(account), pool)?;
        let fee_h = FeeModelHandle::from_py(fee_model);
        let oracle_h = oracle.map(OracleHandle::from_py);
        let res = self.core.inner.set_leverage(
            AccountId(account),
            InstrumentId(instrument_id),
            leverage.map(|l| l.inner),
            acct_view.as_dyn(),
            fee_h.as_dyn(),
            oracle_h.as_ref().map(OracleHandle::as_dyn),
        );
        if let Some(err) = acct_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        if let Some(err) = oracle_h.as_ref().and_then(OracleHandle::take_err) {
            return Err(MarginOracleError::new_err(err.to_string()));
        }
        Ok(PyRiskVerdict {
            inner: res.map_or_else(RiskVerdict::Rejected, |()| RiskVerdict::Approved),
        })
    }

    /// Sets a leverage without checks, only to restore saved state or replay an accepted change.
    fn restore_leverage(
        &mut self,
        account: u64,
        instrument_id: u64,
        leverage: Option<PyLeverage>,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core.inner.restore_leverage(
            AccountId(account),
            InstrumentId(instrument_id),
            leverage.map(|l| l.inner),
        );
        Ok(())
    }

    fn leverage(&mut self, account: u64, instrument_id: u64) -> PyResult<Option<PyLeverage>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .leverage(AccountId(account), InstrumentId(instrument_id))
            .map(|inner| PyLeverage { inner }))
    }

    /// Every chosen leverage as `(account, instrument_id, leverage)`.
    fn leverages(&mut self) -> PyResult<Vec<(u64, u64, PyLeverage)>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .leverages()
            .map(|(account, e)| {
                (
                    account.0,
                    e.instrument_id.0,
                    PyLeverage { inner: e.leverage },
                )
            })
            .collect())
    }

    fn account_reserved(&mut self, account: u64) -> PyResult<(i128, u128)> {
        self.ensure_open()?;
        Ok(self.core.inner.account_reserved(AccountId(account)))
    }

    fn register_collateral_pool(
        &mut self,
        pool: PyCollateralPool,
        tier_table: &PyLinearTierTable,
    ) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .register_collateral_pool(pool.inner, tier_table.inner.clone())
            .map_err(risk_error_to_py)
    }

    fn set_default_pool_asset(&mut self, asset_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .set_default_pool_asset(AssetId(asset_id))
            .map_err(risk_error_to_py)
    }

    fn assign_instrument_pool(&mut self, instrument_id: u64, pool_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .assign_instrument_pool(InstrumentId(instrument_id), PoolId(pool_id))
            .map_err(risk_error_to_py)
    }

    fn change_instrument_pool(
        &mut self,
        instrument_id: u64,
        pool_id: u64,
        positions: BTreeMap<u64, i64>,
    ) -> PyResult<()> {
        self.ensure_open()?;
        let accounts: Vec<AccountId> = positions.keys().copied().map(AccountId).collect();
        self.core
            .inner
            .change_instrument_pool(
                InstrumentId(instrument_id),
                PoolId(pool_id),
                &accounts,
                &PyPositionsByAccount(&positions),
            )
            .map_err(risk_error_to_py)
    }

    fn set_pool_valuation(
        &mut self,
        pool_id: u64,
        numerator: u128,
        denominator: u128,
    ) -> PyResult<()> {
        self.ensure_open()?;
        let valuation = PoolValuation {
            numerator,
            denominator,
        };
        self.core
            .inner
            .set_pool_valuation(PoolId(pool_id), Some(valuation))
            .map_err(risk_error_to_py)
    }

    fn clear_pool_valuation(&mut self, pool_id: u64) -> PyResult<()> {
        self.ensure_open()?;
        self.core
            .inner
            .set_pool_valuation(PoolId(pool_id), None)
            .map_err(risk_error_to_py)
    }

    fn collateral_pools(&mut self) -> PyResult<Vec<PoolRow>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .collateral_pools()
            .map(|(inner, v)| {
                (
                    PyCollateralPool { inner },
                    v.map(|v| (v.numerator, v.denominator)),
                )
            })
            .collect())
    }

    fn instrument_pools(&mut self) -> PyResult<BTreeMap<u64, u64>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .instrument_pools()
            .map(|(inst, pool)| (inst.0, pool.0))
            .collect())
    }

    fn instrument_pool(&mut self, instrument_id: u64) -> PyResult<Option<u64>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .instrument_pool(InstrumentId(instrument_id))
            .map(|p| p.0))
    }

    fn order_pool(&mut self, order_id: u64) -> PyResult<Option<u64>> {
        self.ensure_open()?;
        Ok(self.core.inner.order_pool(OrderId(order_id)).map(|p| p.0))
    }

    fn pool_reserved(&mut self, account: u64, pool_id: u64) -> PyResult<(i128, u128)> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .pool_reserved(AccountId(account), PoolId(pool_id)))
    }

    fn set_margin_mode(
        &mut self,
        account: u64,
        instrument_id: u64,
        mode: PyMarginMode,
        account_exposure: &Bound<'_, PyAny>,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        let pool = self.pool_of(instrument_id);
        let acct_view = AccountViewHandle::from_py(account_exposure, AccountId(account), pool)?;
        let res = self.core.inner.set_margin_mode(
            AccountId(account),
            InstrumentId(instrument_id),
            mode.into(),
            acct_view.as_dyn(),
        );
        if let Some(err) = acct_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        Ok(verdict(res))
    }

    /// Sets a margin mode without the host figures, only to restore saved state or to replay.
    fn restore_margin_mode(
        &mut self,
        account: u64,
        instrument_id: u64,
        mode: PyMarginMode,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        Ok(verdict(self.core.inner.restore_margin_mode(
            AccountId(account),
            InstrumentId(instrument_id),
            mode.into(),
        )))
    }

    fn margin_mode(&mut self, account: u64, instrument_id: u64) -> PyResult<PyMarginMode> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .margin_mode(AccountId(account), InstrumentId(instrument_id))
            .into())
    }

    /// Every instrument in an isolated mode as `(account, instrument_id, mode)`.
    fn margin_modes(&mut self) -> PyResult<Vec<(u64, u64, PyMarginMode)>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .margin_modes()
            .map(|(account, instrument, mode)| (account.0, instrument.0, mode.into()))
            .collect())
    }

    fn margin_bucket(
        &mut self,
        account: u64,
        instrument_id: u64,
    ) -> PyResult<Option<PyMarginBucket>> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .margin_bucket(AccountId(account), InstrumentId(instrument_id))
            .map(|inner| PyMarginBucket { inner }))
    }

    fn isolated_reserved(&mut self, account: u64, instrument_id: u64) -> PyResult<(i128, u128)> {
        self.ensure_open()?;
        Ok(self
            .core
            .inner
            .isolated_reserved(AccountId(account), InstrumentId(instrument_id)))
    }

    #[pyo3(signature = (account, bucket, account_exposure, fee_model, oracle = None))]
    fn bucket_margin<'py>(
        &mut self,
        py: Python<'py>,
        account: u64,
        bucket: PyMarginBucket,
        account_exposure: &Bound<'py, PyAny>,
        fee_model: &Bound<'py, PyAny>,
        oracle: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.ensure_open()?;
        let pool = match bucket.inner {
            MarginBucket::Pool(pool) => pool,
            MarginBucket::Isolated(instrument) => self.pool_of(instrument.0),
        };
        let res = self.with_host(
            (account, pool),
            account_exposure,
            fee_model,
            oracle,
            |gate, view, fee, oracle| {
                gate.bucket_margin(AccountId(account), bucket.inner, view, fee, oracle)
            },
        )?;
        or_verdict(py, res.map(|inner| PyBucketMargin { inner }))
    }

    /// Margins of the isolated instruments of the pool and, at the end, of its cross bucket.
    #[pyo3(signature = (account, pool_id, account_exposure, fee_model, oracle = None))]
    fn account_margins<'py>(
        &mut self,
        py: Python<'py>,
        account: u64,
        pool_id: u64,
        account_exposure: &Bound<'py, PyAny>,
        fee_model: &Bound<'py, PyAny>,
        oracle: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.ensure_open()?;
        let pool = PoolId(pool_id);
        let mut out = Vec::new();
        let res = self.with_host(
            (account, pool),
            account_exposure,
            fee_model,
            oracle,
            |gate, view, fee, oracle| {
                gate.account_margins(AccountId(account), pool, view, fee, oracle, &mut |m| {
                    out.push(PyBucketMargin { inner: *m });
                })
            },
        )?;
        or_verdict(
            py,
            res.map(|inner| {
                out.push(PyBucketMargin { inner });
                out
            }),
        )
    }

    #[pyo3(signature = (account, instrument_id, amount_quanta, account_exposure, fee_model, oracle = None))]
    #[allow(clippy::too_many_arguments)]
    fn check_isolated_deposit(
        &mut self,
        account: u64,
        instrument_id: u64,
        amount_quanta: i128,
        account_exposure: &Bound<'_, PyAny>,
        fee_model: &Bound<'_, PyAny>,
        oracle: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        let pool = self.pool_of(instrument_id);
        self.with_host(
            (account, pool),
            account_exposure,
            fee_model,
            oracle,
            |gate, view, fee, oracle| {
                verdict(gate.check_isolated_deposit(
                    AccountId(account),
                    InstrumentId(instrument_id),
                    amount_quanta,
                    view,
                    fee,
                    oracle,
                ))
            },
        )
    }

    #[pyo3(signature = (
        account,
        instrument_id,
        amount_quanta,
        transfer_requirement_quanta,
        account_exposure,
        fee_model,
        oracle = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn check_isolated_withdrawal(
        &mut self,
        account: u64,
        instrument_id: u64,
        amount_quanta: i128,
        transfer_requirement_quanta: i128,
        account_exposure: &Bound<'_, PyAny>,
        fee_model: &Bound<'_, PyAny>,
        oracle: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        let pool = self.pool_of(instrument_id);
        self.with_host(
            (account, pool),
            account_exposure,
            fee_model,
            oracle,
            |gate, view, fee, oracle| {
                verdict(gate.check_isolated_withdrawal(
                    AccountId(account),
                    InstrumentId(instrument_id),
                    amount_quanta,
                    transfer_requirement_quanta,
                    view,
                    fee,
                    oracle,
                ))
            },
        )
    }

    fn settle_isolated_fill<'py>(
        &mut self,
        py: Python<'py>,
        account: u64,
        fill: &PyIsolatedFill,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.ensure_open()?;
        let res = self
            .core
            .inner
            .settle_isolated_fill(AccountId(account), &fill.inner);
        or_verdict(py, res.map(|inner| PyIsolatedSettlement { inner }))
    }

    fn order_booking_stats(&mut self, order_id: u64) -> PyResult<Option<(u64, i128, i128, i128)>> {
        self.ensure_open()?;
        Ok(self.core.inner.order_booking_stats(OrderId(order_id)))
    }

    fn open_orders(&mut self, scope: PyScopeKey) -> PyResult<u32> {
        self.ensure_open()?;
        Ok(self.core.inner.scope_orders().open_orders(scope.inner))
    }

    fn closes_position(
        &mut self,
        account: u64,
        order: &PyNewOrderInput,
        account_exposure: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.ensure_open()?;
        let acct_view =
            AccountViewHandle::from_py(account_exposure, AccountId(account), PoolId::DEFAULT)?;
        let res =
            self.core
                .inner
                .closes_position(AccountId(account), &order.inner, acct_view.as_dyn());
        if let Some(err) = acct_view.take_err() {
            return Err(HostViewError::new_err(err.to_string()));
        }
        res.map_err(risk_error_to_py)
    }

    fn clone_with_cap(&mut self, cap: &PyPrivilegedCap) -> PyResult<(Self, PyPrivilegedCap)> {
        self.ensure_open()?;
        if cap.issued_gate_id != self.core.inner.gate_id() {
            return Err(PrivilegedCapError::new_err(
                "PrivilegedCap does not belong to this AdmissionGate",
            ));
        }
        let (cloned_inner, new_cap) = self
            .core
            .inner
            .clone_with_cap(&cap.inner)
            .map_err(|_| PrivilegedCapError::new_err("PrivilegedCap is invalid or disabled"))?;
        let new_gate_id = cloned_inner.gate_id();
        let cap_slots = self.core.max_pending_holds;
        let pending_rollbacks = Arc::new(Mutex::new(PendingRollbackQueue::try_new(cap_slots)?));
        let mut hold_slots = Vec::new();
        hold_slots
            .try_reserve_exact(cap_slots)
            .map_err(|e| PyValueError::new_err(format!("pending_holds allocation failed: {e}")))?;
        hold_slots.resize_with(cap_slots, || None);
        let gate = Self {
            core: GateCore {
                inner: cloned_inner,
                logical_gate_id: self.core.logical_gate_id,
                hold_slots,
                max_pending_holds: cap_slots,
                active_holds: 0,
                pending_rollbacks: Arc::clone(&pending_rollbacks),
                closed: false,
            },
            pending_rollbacks,
        };
        Ok((
            gate,
            PyPrivilegedCap {
                inner: new_cap,
                issued_gate_id: new_gate_id,
            },
        ))
    }

    fn check_portfolio_xm3_13b(
        &mut self,
        order: &PyNewOrderInput,
        b_before: i128,
        b_after: i128,
        fee_model: &Bound<'_, PyAny>,
    ) -> PyResult<PyRiskVerdict> {
        self.ensure_open()?;
        let fee_h = FeeModelHandle::from_py(fee_model);
        let res = self.core.inner.check_portfolio_xm3_13b(
            &order.inner,
            b_before,
            b_after,
            fee_h.as_dyn(),
        );
        if let Some(err) = fee_h.take_err() {
            return Err(FeeModelError::new_err(err.to_string()));
        }
        match res {
            Ok(true) => Ok(PyRiskVerdict {
                inner: RiskVerdict::Approved,
            }),
            Ok(false) => Ok(PyRiskVerdict {
                inner: RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired),
            }),
            Err(r) => Ok(PyRiskVerdict {
                inner: RiskVerdict::Rejected(r),
            }),
        }
    }
}

const MAX_HASH_BUCKETS: usize = 1 << 21;
const MAX_SLICE_ITEMS: usize = 1 << 24;
const MAX_PENDING_HOLDS: usize = 1 << 20;
const MAX_PREALLOC_BYTES: usize = 256 * 1024 * 1024;

fn validate_table_capacity(
    name: &str,
    requested: usize,
    current_len: usize,
    load_factor_mul: usize,
    max_buckets: usize,
) -> PyResult<()> {
    let total = current_len
        .checked_add(requested)
        .ok_or_else(|| PyValueError::new_err(format!("{name} capacity overflow")))?;
    if total == 0 {
        return Ok(());
    }
    let scaled = total
        .max(16)
        .checked_mul(load_factor_mul)
        .ok_or_else(|| PyValueError::new_err(format!("{name} table capacity overflow")))?;
    let buckets = scaled.checked_next_power_of_two().ok_or_else(|| {
        PyValueError::new_err(format!("{name} table power-of-two capacity overflow"))
    })?;
    if buckets > max_buckets {
        return Err(PyValueError::new_err(format!(
            "{name} capacity {requested} exceeds maximum preallocation limit"
        )));
    }
    Ok(())
}

fn validate_slice_capacity(
    name: &str,
    count: usize,
    elem_bytes: usize,
    max_items: usize,
) -> PyResult<()> {
    if count > max_items {
        return Err(PyValueError::new_err(format!(
            "{name} capacity {count} exceeds maximum preallocation limit"
        )));
    }
    let total_bytes = count
        .checked_mul(elem_bytes)
        .ok_or_else(|| PyValueError::new_err(format!("{name} byte capacity overflow")))?;
    if total_bytes > MAX_PREALLOC_BYTES {
        return Err(PyValueError::new_err(format!(
            "{name} capacity {count} exceeds maximum byte budget"
        )));
    }
    Ok(())
}

fn extract_unique_map<P, K, V, F>(
    obj: &Bound<'_, PyAny>,
    field: &str,
    to_key: F,
) -> PyResult<BTreeMap<K, V>>
where
    P: for<'a, 'py> FromPyObject<'a, 'py>,
    for<'a, 'py> <P as FromPyObject<'a, 'py>>::Error: Into<PyErr>,
    K: Ord + std::fmt::Debug,
    V: for<'a, 'py> FromPyObject<'a, 'py>,
    for<'a, 'py> <V as FromPyObject<'a, 'py>>::Error: Into<PyErr>,
    F: Fn(P) -> K,
{
    if obj.is_instance_of::<PyString>()
        || obj.is_instance_of::<PyBytes>()
        || obj.is_instance_of::<PyByteArray>()
    {
        return Err(PyTypeError::new_err(format!(
            "{field} must be a mapping or sequence of (key, value) pairs"
        )));
    }

    let mut out = BTreeMap::new();
    if let Ok(dict) = obj.cast::<PyDict>() {
        for (k, v) in dict.iter() {
            let key = to_key(k.extract::<P>().map_err(Into::into)?);
            let val = v.extract::<V>().map_err(Into::into)?;
            if out.insert(key, val).is_some() {
                return Err(InvalidInputError::new_err(format!(
                    "duplicate scope key in {field}"
                )));
            }
        }
        return Ok(out);
    }

    if obj.hasattr("items")? {
        let items = obj.call_method0("items")?;
        for item_res in items.try_iter()? {
            let item = item_res?;
            let (raw_key, val): (P, V) = item.extract()?;
            let key = to_key(raw_key);
            if out.insert(key, val).is_some() {
                return Err(InvalidInputError::new_err(format!(
                    "duplicate scope key in {field}"
                )));
            }
        }
        return Ok(out);
    }

    for item_res in obj.try_iter()? {
        let item = item_res?;
        let (raw_key, val): (P, V) = item.extract()?;
        let key = to_key(raw_key);
        if out.insert(key, val).is_some() {
            return Err(InvalidInputError::new_err(format!(
                "duplicate scope key in {field}"
            )));
        }
    }
    Ok(out)
}

fn convert_reconcile_counts(host_counts: Vec<(PyScopeKey, u32)>) -> PyResult<Vec<(ScopeKey, u32)>> {
    let mut seen = BTreeSet::new();
    let mut converted = Vec::with_capacity(host_counts.len());
    for (k, c) in host_counts {
        if !seen.insert(k.inner) {
            return Err(InvalidInputError::new_err(format!(
                "duplicate scope key in host_counts: {:?}",
                k.inner
            )));
        }
        converted.push((k.inner, c));
    }
    Ok(converted)
}

fn scope_chain_array(chain: &[PyScopeKey]) -> PyResult<[ScopeKey; 6]> {
    if chain.len() != 6 {
        return Err(PyValueError::new_err(format!(
            "scope_chain must have length 6, got {}",
            chain.len()
        )));
    }
    Ok([
        chain[0].inner,
        chain[1].inner,
        chain[2].inner,
        chain[3].inner,
        chain[4].inner,
        chain[5].inner,
    ])
}

/// Registers all `risk-core` types and functions on the `_risk_rs` module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("RISK_MONITOR_MAX_ACTIONS", RISK_MONITOR_MAX_ACTIONS)?;

    m.add_class::<PySide>()?;
    m.add_class::<PyInstrumentKind>()?;
    m.add_class::<PyKillSwitchMode>()?;
    m.add_class::<PyPrivilegedOrigin>()?;
    m.add_class::<PyFillSubsetSemantics>()?;
    m.add_class::<PyFeeTreatment>()?;
    m.add_class::<PySellFeeBound>()?;
    m.add_class::<PyKillSwitchActionFilter>()?;
    m.add_class::<PyStrictCashDefaultPolicy>()?;
    m.add_class::<PyOptionBuybackPolicy>()?;
    m.add_class::<PyRejectReason>()?;
    m.add_class::<PyCommitOutcome>()?;
    m.add_class::<PyRiskVerdict>()?;

    m.add_class::<PyScopeKey>()?;
    m.add_class::<PyRiskContext>()?;
    m.add_class::<PyOrderLimits>()?;
    m.add_class::<PyOrderCheckInput>()?;
    m.add_class::<PyOrderShape>()?;
    m.add_class::<PyNewOrderInput>()?;
    m.add_class::<PyPositionEntry>()?;
    m.add_class::<PyTimedPrice>()?;
    m.add_class::<PyPriceBand>()?;
    m.add_class::<PyReferencePriceLimits>()?;
    m.add_class::<PyReferenceQuote>()?;
    m.add_class::<PyOtrConfig>()?;
    m.add_class::<PyOpenOrderSchedule>()?;
    m.add_class::<PyOpenOrderLimit>()?;
    m.add_class::<PyScopeAggregateThresholds>()?;
    m.add_class::<PyScopeLimits>()?;
    m.add_class::<PyCompiledScopeRule>()?;

    m.add_class::<PyAccountSnapshot>()?;
    m.add_class::<PyCollateralPool>()?;
    m.add_class::<PyScopeExposureSnapshot>()?;
    m.add_class::<PyStaticPriceSource>()?;
    m.add_class::<PyZeroFeeModel>()?;
    m.add_class::<PyProportionalFeeModel>()?;
    m.add_class::<PyUnderlyingCappedFeeModel>()?;
    m.add_class::<PyRestingOrderExposure>()?;
    m.add_class::<PyMarginResult>()?;

    m.add_class::<PyPreTradeGate>()?;
    m.add_class::<PyScopeOrderLedger>()?;
    m.add_class::<PyHierarchicalGate>()?;
    m.add_class::<PyRiskMonitorConfig>()?;
    m.add_class::<PyRiskAction>()?;
    m.add_class::<PyRiskMonitor>()?;

    m.add_class::<PyScaledTokenBucket>()?;
    m.add_class::<PyRingSlidingWindow>()?;
    m.add_class::<PyBucketedSlidingWindow>()?;
    m.add_class::<PyBorrowTracker>()?;
    m.add_class::<PyLuldBreaker>()?;

    m.add_class::<PyLinearMarginTier>()?;
    m.add_class::<PyMarginRate>()?;
    m.add_class::<PyLeverage>()?;
    m.add_class::<PyRationalMarginTier>()?;
    m.add_class::<PyLinearTierTable>()?;
    m.add_class::<PyAdmissionGateConfig>()?;
    m.add_class::<PyHoldToken>()?;
    m.add_class::<PyReplayToken>()?;
    m.add_class::<PyPrivilegedCap>()?;
    m.add_class::<PyHold>()?;
    m.add_class::<PyAdmissionGate>()?;

    m.add_function(wrap_pyfunction!(py_check_otr, m)?)?;
    m.add_function(wrap_pyfunction!(py_is_risk_reducing_input, m)?)?;
    m.add_function(wrap_pyfunction!(py_is_per_instrument_reducing, m)?)?;
    m.add_function(wrap_pyfunction!(py_compute_order_notional, m)?)?;
    m.add_function(wrap_pyfunction!(py_check_price_band_and_freshness, m)?)?;
    m.add_function(wrap_pyfunction!(py_check_reference_prices, m)?)?;
    m.add_function(wrap_pyfunction!(py_check_account_position_limit, m)?)?;
    Ok(())
}
