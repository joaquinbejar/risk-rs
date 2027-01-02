//! Policy, classification, kill-switch, and risk-verdict enums.

use core::fmt;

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
    /// Chosen leverage exceeds the maximum of the tier that the resulting notional falls in.
    LeverageAboveMaximum,
    /// Collateral pools are in use and the instrument has none assigned.
    InstrumentPoolUnassigned,
    /// A monetary limit would add pools with different units and the host gave no valuation.
    PoolValuationMissing,
    /// The host view returned, for a pool, a position of an instrument of another pool.
    CollateralPoolMismatch,
    /// Cumulative action quota left for this class of action is not enough.
    ActionQuotaExceeded,
    /// Open order count has reached the volume dependent `OpenOrderLimit`, less any slots
    /// reserved for protective orders.
    OpenOrderLimitExceeded,
    /// Open order count has reached the lower threshold for reduce-only and trigger orders.
    ProtectiveOrderLimitExceeded,
    /// A limit needs the oracle price and the quote has none, or it is zero.
    OraclePriceMissing,
    /// A limit needs the mark price and the quote has none, or it is zero.
    MarkPriceMissing,
    /// Oracle price timestamp is ahead of logical `now`.
    LookAheadOraclePrice,
    /// Mark price timestamp is ahead of logical `now`.
    LookAheadMarkPrice,
    /// Oracle price is older than its maximum age.
    StaleOraclePrice,
    /// Mark price is older than its maximum age.
    StaleMarkPrice,
    /// Mark price is too far from the oracle price.
    MarkOracleBandExceeded,
    /// Order price is too far from the oracle price.
    OracleBandExceeded,
    /// Order price is too far from the mark price.
    MarkBandExceeded,
    /// The market is in reduce-only because its session is closed.
    ReduceOnlySessionClosed,
    /// The market is in reduce-only because of a venue notice.
    ReduceOnlyVenueNotice,
    /// The market is in reduce-only because its rules have expired.
    ReduceOnlyRulesExpired,
    /// The market is in reduce-only for a cause defined by the host.
    ReduceOnlyHostDefined,
    /// Estimated open interest after the order exceeds the cap or the capacity of the account.
    OpenInterestCapExceeded,
    /// Open interest data is missing or older than its maximum age.
    OpenInterestDataUnavailable,
    /// Open interest data has a timestamp ahead of logical `now`.
    OpenInterestDataFromFuture,
    /// Margin mode cannot change: the instrument has a position, a balance, an order or a hold.
    MarginModeInUse,
    /// Operation does not exist in the margin mode of the instrument.
    MarginModeUnsupported,
    /// Margin of this isolated position cannot be withdrawn.
    IsolatedWithdrawalNotAllowed,
    /// Balance of the isolated position does not cover the requirement of the position.
    IsolatedMarginInsufficient,
    /// A position could end closer to its liquidation price than the minimum distance.
    LiquidationTooClose,
    /// A limit needs a liquidation price that the host does not know or failed to compute.
    LiquidationPriceUnknown,
    /// A position is, or could end, beyond its liquidation price.
    BeyondLiquidationPrice,
    /// Funding rate has reached its limit and the order adds exposure on the side that pays.
    FundingRateExceeded,
    /// Funding paid by the position has reached its limit: only reductions pass.
    FundingPaidExceeded,
    /// Funding rate is older than its maximum age.
    StaleFundingRate,
    /// Funding rate timestamp is ahead of logical `now`.
    LookAheadFundingRate,
}

impl fmt::Display for RejectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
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
