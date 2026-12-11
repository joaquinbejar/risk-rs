//! Core primitive identifiers, order/account snapshots, policy enums, and error types
//! for `risk-rs`.

use core::fmt;

use thiserror::Error;

/// Logical monotonic timestamp in nanoseconds supplied by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimestampNs(pub u64);

macro_rules! id_newtype {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        pub struct $name(pub u64);

        impl From<u64> for $name {
            #[inline]
            fn from(value: u64) -> Self {
                Self(value)
            }
        }

        impl From<u32> for $name {
            #[inline]
            fn from(value: u32) -> Self {
                Self(u64::from(value))
            }
        }
    };
}

id_newtype!(
    /// Unique account identifier.
    AccountId
);
id_newtype!(
    /// Unique tradable instrument identifier.
    InstrumentId
);
id_newtype!(
    /// Unique order identifier.
    OrderId
);
id_newtype!(
    /// Unique strategy or sub-book identifier.
    StrategyId
);
id_newtype!(
    /// Unique underlying asset/index identifier.
    UnderlyingId
);
id_newtype!(
    /// Unique venue or matching-engine identifier.
    VenueId
);
id_newtype!(
    /// Unique collateral or settlement asset identifier.
    AssetId
);

/// Hierarchical scope key ordered from broadest (`Global`) to narrowest (`Instrument`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScopeKey {
    /// Venue-wide global scope.
    Global,
    /// Specific trading venue.
    Venue(VenueId),
    /// Specific trading account.
    Account(AccountId),
    /// Specific strategy/desk sub-account.
    Strategy(StrategyId),
    /// Specific underlying asset family.
    Underlying(UnderlyingId),
    /// Specific tradable instrument.
    Instrument(InstrumentId),
}

/// Trade direction of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Side {
    /// Buy order (increases signed position).
    Buy,
    /// Sell order (decreases signed position).
    Sell,
}

/// Instrument asset class for margin and risk-reducing semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InstrumentKind {
    /// Spot cash-settled asset (full cash/inventory reservation; buys are never reduce-only).
    Spot,
    /// Linear future or perpetual derivative.
    #[default]
    LinearFutureOrPerp,
    /// Option contract (long/short premium semantics; short buyback subject to `OptionBuybackPolicy`).
    Option,
}

/// Operational risk state for a venue, account, strategy, underlying, or instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum KillSwitchMode {
    /// Normal trading: both risk-increasing and risk-reducing orders are allowed.
    #[default]
    Active,
    /// Only strictly risk-reducing orders are allowed.
    ReduceOnly,
    /// All new orders are rejected.
    Halted,
}

impl KillSwitchMode {
    /// Returns the stricter of two kill-switch modes (`Halted > ReduceOnly > Active`).
    #[inline]
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::Halted, _) | (_, Self::Halted) => Self::Halted,
            (Self::ReduceOnly, _) | (_, Self::ReduceOnly) => Self::ReduceOnly,
            (Self::Active, Self::Active) => Self::Active,
        }
    }
}

/// Pre-trade quantity, position, and open-order limits for an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OrderLimits {
    /// Maximum quantity allowed for a single order.
    pub max_order_qty: Option<u64>,
    /// Maximum absolute signed position allowed after the order fills.
    pub max_position_abs: Option<i128>,
    /// Maximum number of concurrent open orders allowed before submitting a new one.
    pub max_open_orders: Option<u32>,
}

/// Snapshot of an incoming order and current account exposure evaluated by
/// [`PreTradeGate`](crate::PreTradeGate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OrderCheckInput {
    /// Target instrument identifier.
    pub instrument_id: u64,
    /// Order side.
    pub side: Side,
    /// Order quantity in integer lots/units.
    pub qty: u64,
    /// Current signed position on the instrument prior to this order.
    pub current_position: i128,
    /// Current number of open orders on the instrument prior to this order.
    pub open_orders: u32,
    /// Opposite-side resting reducing lots already committed (including `PendingCancel`).
    pub resting_reducing: u64,
}

/// Immutable order shape stored by the host and passed to `AdmissionGate::resize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OrderShape {
    /// Order side.
    pub side: Side,
    /// Remaining open quantity in lots.
    pub qty_lots: u64,
    /// Limit price in price ticks (`>= 0`).
    pub limit_price_ticks: u128,
}

/// Incoming new order evaluated for hierarchical checks and transactional admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NewOrderInput {
    /// Target instrument identifier.
    pub instrument_id: InstrumentId,
    /// Instrument classification.
    pub kind: InstrumentKind,
    /// Order side.
    pub side: Side,
    /// Order quantity in integer lots.
    pub qty_lots: u64,
    /// Limit price in price ticks.
    pub limit_price_ticks: u128,
    /// Lot size multiplier (underlying base units per lot, `>= 1`).
    pub lot_size: u128,
    /// Contract numerator in settlement quote units per unit of underlying (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Current mark price (futures) or premium mark (options) in ticks.
    pub mark_price_ticks: u128,
    /// Current underlying index price in ticks (used for epoch-scoped option caps/fees).
    pub index_price_ticks: u128,
    /// Tick size (`>= 1`, price-to-ticks unit factor).
    pub tick_size: u128,
    /// True if cancelling an existing resting order (cancels bypass rate limits by default).
    pub is_cancel: bool,
}

/// Single open position entry returned by [`AccountExposureView`](crate::AccountExposureView).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PositionEntry {
    /// Instrument identifier.
    pub instrument_id: InstrumentId,
    /// Instrument kind.
    pub kind: InstrumentKind,
    /// Signed open position in lots (`> 0` long, `< 0` short).
    pub position_lots: i64,
    /// Cost basis in cash quanta.
    pub basis_quanta: i128,
    /// Current mark price in ticks.
    pub mark_price_ticks: u128,
    /// Underlying index price in ticks.
    pub index_price_ticks: u128,
    /// Lot size (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Tick size (`>= 1`).
    pub tick_size: u128,
}

/// Freshness-tagged market data quote for price-band and staleness checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReferenceQuote {
    /// Index / fair reference price in ticks.
    pub index_ticks: u128,
    /// Optional mark price in ticks.
    pub mark_ticks: Option<u128>,
    /// Optional best bid in ticks.
    pub best_bid_ticks: Option<u128>,
    /// Optional best ask in ticks.
    pub best_ask_ticks: Option<u128>,
    /// Quote timestamp in nanoseconds.
    pub timestamp: TimestampNs,
}

/// Full six-level scope context supplied with every hierarchical check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RiskContext {
    /// Venue scope identifier.
    pub venue: VenueId,
    /// Account scope identifier.
    pub account: AccountId,
    /// Strategy scope identifier.
    pub strategy: StrategyId,
    /// Underlying scope identifier.
    pub underlying: UnderlyingId,
    /// Instrument scope identifier.
    pub instrument: InstrumentId,
}

impl RiskContext {
    /// Returns the ordered 6-level scope chain from broadest to narrowest.
    #[inline]
    #[must_use]
    pub const fn scope_chain(&self) -> [ScopeKey; 6] {
        [
            ScopeKey::Global,
            ScopeKey::Venue(self.venue),
            ScopeKey::Account(self.account),
            ScopeKey::Strategy(self.strategy),
            ScopeKey::Underlying(self.underlying),
            ScopeKey::Instrument(self.instrument),
        ]
    }
}

/// Declared caller authority for `evaluate_privileged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PrivilegedOrigin {
    /// Liquidation engine closeout order.
    LiquidationCloseout,
    /// Auto-deleveraging (ADL) forced match.
    AdlForcedMatch,
    /// Administrative risk-desk flatten / intervention.
    AdminIntervention,
}

/// Fill-subset exposure semantics enforced identically by `MarginOracle` and
/// `IncrementalAccountCache` (ADR 0003 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FillSubsetSemantics {
    /// Production default: guarantees solvency across EVERY integer partial/full fill
    /// sequence of resting + candidate orders (never nets `Buy 10 + Sell 10` to zero).
    #[default]
    WorstCaseFillSubset,
    /// Optional compatibility mode assuming all resting margined orders fill together
    /// (`new = q + buys - sells`, matching Xynthex ECON 11.2 / M2).
    AllOrdersFilled,
}

/// Fee treatment across resting orders, scenario shocks, and risk-reducing checks (ADR 0003 §2).
///
/// Note: `(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::RestingFeesIncluded)` is rejected
/// at config validation (`RiskError::InvalidConfig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FeeTreatment {
    /// Generic default: index-independent fragmentation-safe per-lot fees plus `SellFeeBound`
    /// in `RES`, `StrictCash`, additive `req_line_i`, `ScenarioPm`, and XM3-13b checks.
    #[default]
    RestingFeesIncluded,
    /// Exact Xynthex ADR 0014 parity mode: `D_adm` and scenario shocks exclude resting fees,
    /// ONLY candidate `FeeModel::max_fee_order` is deducted on LHS, `RES` tracks `(marks_epoch,
    /// index)`, XM3-13b omits the fee term, and `AllOrdersFilled` uses signed net `dv_i`.
    Adr0014,
}

/// Regime governing how a sell fill's fee can vary when executing at `p' >= limit_ticks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SellFeeBound {
    /// `fee(Sell, p', n, I') <= n * max_fee_per_lot(Sell, limit)` for all `p' >= limit` (`0` slack).
    NonIncreasing,
    /// Proportional / capped schedules (`0 <= r_max <= 1`, including `Notional`, `Premium`, and
    /// `UnderlyingCapped`): adds `+ c_q` per lot combined sell slack (ADR 0003 §2).
    BoundedByNotionalDelta,
    /// Stepped / non-Lipschitz tariffs that can jump faster than 1:1 with notional;
    /// `+ c_q` is NEVER used and host `certified_max_loss_plus_fee_per_lot` is queried instead.
    RequiresCertifiedIntervalBound,
}

/// Policy for short-option buyback orders when account cash is low or negative (ADR 0003 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OptionBuybackPolicy {
    /// Default: allows short-option buyback with negative cash if free collateral covers the
    /// above-mark loss + fees (`additive`) or XM3-13b holds (`ScenarioPm`).
    #[default]
    CollateralDelta,
    /// Common cash precondition across BOTH additive and `ScenarioPm` rules:
    /// requires `available_cash >= premium + frag_fee_o`.
    StrictCash(StrictCashDefaultPolicy),
    /// Pure per-instrument exemption on additive rules (Xynthex ECON 11.2 parity).
    PerInstrumentExemption,
}

/// Behavior of [`OptionBuybackPolicy::StrictCash`] for accounts in liquidation or `ReduceOnly`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StrictCashDefaultPolicy {
    /// Normal `evaluate` rejects insufficient cash; host `evaluate_privileged` bypasses it.
    #[default]
    AllowPrivilegedOnly,
    /// Exempt inside `ReduceOnly` (relying on collateral/margin checks).
    AllowInReduceOnly,
    /// Require cash coverage unconditionally even on liquidation/default.
    DenyAlways,
}

/// Filter attached to `CancelAllResting` automated risk actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum KillSwitchActionFilter {
    /// Cancel only orders that could increase risk exposure.
    RiskIncreasingOnly,
    /// Cancel every resting order in scope.
    All,
}

/// Reason a pre-trade or admission risk check rejected an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RejectReason {
    /// Order quantity must be positive.
    ZeroQuantity,
    /// Global, parent, or instrument kill switch is in `Halted` mode.
    KillSwitchHalted,
    /// Effective kill switch is in `ReduceOnly` mode and order increases/flips or fails XM3-13b.
    ReduceOnlyRequired,
    /// Order quantity exceeds `max_order_qty`.
    OrderQtyExceeded,
    /// Resulting position magnitude exceeds `max_position_abs`.
    PositionLimitExceeded,
    /// Open order count has reached or exceeded `max_open_orders`.
    MaxOpenOrdersExceeded,
    /// Checked position or notional arithmetic overflowed `i128` / `u128`.
    ArithmeticOverflow,
    /// Single order notional exceeds `max_order_notional`.
    OrderNotionalExceeded,
    /// Scope gross notional limit exceeded.
    GrossNotionalExceeded,
    /// Scope signed net notional limit exceeded.
    NetNotionalExceeded,
    /// Scope leverage cap exceeded.
    LeverageExceeded,
    /// Sliding-window or token-bucket command rate limit exceeded.
    RateLimitExceeded,
    /// Order-to-Trade Ratio (OTR) threshold exceeded.
    OtrLimitExceeded,
    /// Limit price violates configured price band relative to reference price.
    PriceBandExceeded,
    /// Reference price tripped LULD / volatility circuit breaker.
    CircuitBreakerTripped,
    /// Reference market-data timestamp exceeds `max_md_age_ns`.
    StaleMarketData,
    /// Market-data timestamp is ahead of logical `now` (look-ahead violation).
    LookAheadMarketData,
    /// Short sale exceeds allocated borrow/locate quantity.
    ShortLocateInsufficient,
    /// Account collateral minus reservations cannot cover margin requirements.
    InsufficientCollateral,
    /// Cash-funded buy or `StrictCash` buyback lacks available cash.
    InsufficientCash,
    /// Portfolio Greeks sensitivity cap exceeded.
    GreeksLimitExceeded,
    /// Open-interest or days-to-liquidate concentration cap exceeded.
    ConcentrationLimitExceeded,
    /// Portfolio stress loss exceeds allowed stress budget.
    StressBudgetExceeded,
    /// Stepped tariff (`RequiresCertifiedIntervalBound`) returned no certified upper bound.
    FeeUncertified,
    /// Account missing or invalid state prevents admission.
    InvalidState,
    /// Restricted instrument or allowlist violation.
    InstrumentRestricted,
}

/// Outcome of evaluating an order against a risk gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RiskVerdict {
    /// Order satisfies all configured risk checks.
    Approved,
    /// Order failed a risk check for the given reason.
    Rejected(RejectReason),
}

impl RiskVerdict {
    /// Returns `true` if the verdict is [`RiskVerdict::Approved`].
    #[inline]
    #[must_use]
    pub const fn is_approved(self) -> bool {
        matches!(self, Self::Approved)
    }
}

/// Typed operational/configuration errors returned by `risk-rs`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RiskError {
    /// Invalid configuration parameters (e.g. non-convex tiers, `band_bps >= 10_000`,
    /// or `(AllOrdersFilled, RestingFeesIncluded)`).
    #[error("invalid risk configuration: {0}")]
    InvalidConfig(&'static str),

    /// Invalid runtime input passed to a helper or view.
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),

    /// Checked integer or decimal arithmetic overflowed.
    #[error("checked arithmetic overflow")]
    ArithmeticOverflow,

    /// Host exposure or market-data query failed.
    #[error("host view error: {0}")]
    HostView(String),

    /// Fee model evaluation failed.
    #[error("fee model error: {0}")]
    FeeModel(String),

    /// Margin oracle evaluation failed.
    #[error("margin oracle error: {0}")]
    MarginOracle(String),

    /// `ScopeOrderLedger` reconciliation differed from host resting order count.
    #[error("scope order reconciliation mismatch on {scope:?}: ledger={ledger}, host={host}")]
    ReconciliationMismatch {
        /// Mismatched scope key.
        scope: ScopeKey,
        /// Count recorded by `ScopeOrderLedger`.
        ledger: u32,
        /// Authoritative count reported by host.
        host: u32,
    },

    /// Referenced order or hold could not be found.
    #[error("order {0} not found in admission state")]
    OrderNotFound(u64),
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
