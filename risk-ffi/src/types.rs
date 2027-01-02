//! C11 ABI (`0.2`) `#[repr(C)]` POD types, discriminant constants, and explicit converters.
//!
//! No `risk-core` structs are reinterpreted zero-copy; every struct here has an explicit
//! C11-compatible layout with zero implicit padding and validated discriminants.

#![allow(non_camel_case_types)]

use core::ffi::c_void;

use risk_core::prelude::*;

use crate::error::{
    RISK_STATUS_INVALID_ENUM, RISK_STATUS_INVALID_INPUT, RISK_STATUS_INVALID_STRUCT_SIZE,
    RISK_STATUS_NULL_POINTER, risk_status_t, set_last_error_msg,
};
use crate::guard::{check_struct_size, decode_slice};
use crate::liquidation::risk_liquidation_price_fn;

/// C ABI major version (`0` for pre-1.0 ABI `0.2`).
pub const RISK_ABI_MAJOR: u32 = 0;

/// C ABI minor version (`2` for pre-1.0 ABI `0.2`).
pub const RISK_ABI_MINOR: u32 = 2;

/// C ABI patch version (`0` for `0.2.0`).
pub const RISK_ABI_PATCH: u32 = 0;

/// Maximum number of actions emitted by a single `risk_monitor_*` call.
pub const RISK_MONITOR_MAX_ACTIONS: usize = 3;

const _: () = assert!(RISK_MONITOR_MAX_ACTIONS == risk_core::RISK_MONITOR_MAX_ACTIONS);

/// C ABI version descriptor returned by [`crate::risk_abi_version`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_abi_version_t {
    /// ABI major version.
    pub major: u32,
    /// ABI minor version.
    pub minor: u32,
    /// ABI patch version.
    pub patch: u32,
    /// Reserved capability bitmask (`0` in ABI `0.2`).
    pub feature_flags: u32,
}

/// Unsigned 128-bit integer (`lo + hi * 2^64`).
///
/// Always 8-byte aligned (`sizeof == 16`, `alignof == 8`) for portable C11/C++/Go FFI.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_u128_t {
    /// Low 64 bits.
    pub lo: u64,
    /// High 64 bits.
    pub hi: u64,
}

impl risk_u128_t {
    /// Converts a Rust `u128` into a [`risk_u128_t`].
    #[inline]
    #[must_use]
    pub const fn from_u128(v: u128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as u64,
        }
    }

    /// Converts this [`risk_u128_t`] into a Rust `u128`.
    #[inline]
    #[must_use]
    pub const fn to_u128(self) -> u128 {
        ((self.hi as u128) << 64) | (self.lo as u128)
    }
}

/// Signed 128-bit integer in two's-complement representation (`lo + hi * 2^64`, `hi < 0` iff negative).
///
/// Always 8-byte aligned (`sizeof == 16`, `alignof == 8`) for portable C11/C++/Go FFI.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_i128_t {
    /// Low 64 unsigned bits.
    pub lo: u64,
    /// High 64 signed bits.
    pub hi: i64,
}

impl risk_i128_t {
    /// Converts a Rust `i128` into a [`risk_i128_t`].
    #[inline]
    #[must_use]
    pub const fn from_i128(v: i128) -> Self {
        let bits = v as u128;
        Self {
            lo: bits as u64,
            hi: (bits >> 64) as i64,
        }
    }

    /// Converts this [`risk_i128_t`] into a Rust `i128`.
    #[inline]
    #[must_use]
    pub const fn to_i128(self) -> i128 {
        (((self.hi as u64 as u128) << 64) | (self.lo as u128)) as i128
    }
}

/// Trade direction discriminant (`0 = BUY`, `1 = SELL`).
pub type risk_side_t = u32;
/// Buy order (`Side::Buy`).
pub const RISK_SIDE_BUY: risk_side_t = 0;
/// Sell order (`Side::Sell`).
pub const RISK_SIDE_SELL: risk_side_t = 1;

/// Instrument asset class discriminant.
pub type risk_instrument_kind_t = u32;
/// Spot cash-settled asset (`InstrumentKind::Spot`).
pub const RISK_INSTRUMENT_SPOT: risk_instrument_kind_t = 0;
/// Linear future or perpetual derivative (`InstrumentKind::LinearFutureOrPerp`).
pub const RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP: risk_instrument_kind_t = 1;
/// Option contract (`InstrumentKind::Option`).
pub const RISK_INSTRUMENT_OPTION: risk_instrument_kind_t = 2;

/// Operational kill-switch mode discriminant.
pub type risk_kill_switch_mode_t = u32;
/// Normal trading (`KillSwitchMode::Active`).
pub const RISK_KILL_SWITCH_ACTIVE: risk_kill_switch_mode_t = 0;
/// Strictly risk-reducing only (`KillSwitchMode::ReduceOnly`).
pub const RISK_KILL_SWITCH_REDUCE_ONLY: risk_kill_switch_mode_t = 1;
/// All new orders rejected (`KillSwitchMode::Halted`).
pub const RISK_KILL_SWITCH_HALTED: risk_kill_switch_mode_t = 2;

/// Hierarchical scope kind discriminant.
pub type risk_scope_kind_t = u32;
/// Venue-wide global scope (`ScopeKey::Global`).
pub const RISK_SCOPE_GLOBAL: risk_scope_kind_t = 0;
/// Specific venue (`ScopeKey::Venue`).
pub const RISK_SCOPE_VENUE: risk_scope_kind_t = 1;
/// Specific account (`ScopeKey::Account`).
pub const RISK_SCOPE_ACCOUNT: risk_scope_kind_t = 2;
/// Specific strategy (`ScopeKey::Strategy`).
pub const RISK_SCOPE_STRATEGY: risk_scope_kind_t = 3;
/// Specific underlying (`ScopeKey::Underlying`).
pub const RISK_SCOPE_UNDERLYING: risk_scope_kind_t = 4;
/// Specific instrument (`ScopeKey::Instrument`).
pub const RISK_SCOPE_INSTRUMENT: risk_scope_kind_t = 5;

/// Privileged closeout/intervention origin discriminant.
pub type risk_privileged_origin_t = u32;
/// Liquidation engine closeout (`PrivilegedOrigin::LiquidationCloseout`).
pub const RISK_PRIVILEGED_LIQUIDATION_CLOSEOUT: risk_privileged_origin_t = 0;
/// Auto-deleveraging forced match (`PrivilegedOrigin::AdlForcedMatch`).
pub const RISK_PRIVILEGED_ADL_FORCED_MATCH: risk_privileged_origin_t = 1;
/// Administrative risk-desk intervention (`PrivilegedOrigin::AdminIntervention`).
pub const RISK_PRIVILEGED_ADMIN_INTERVENTION: risk_privileged_origin_t = 2;

/// Fill-subset exposure semantics discriminant.
pub type risk_fill_subset_semantics_t = u32;
/// Worst-case integer fill subset (`FillSubsetSemantics::WorstCaseFillSubset`).
pub const RISK_FILL_SUBSET_WORST_CASE: risk_fill_subset_semantics_t = 0;
/// All resting margined orders fill together (`FillSubsetSemantics::AllOrdersFilled`).
pub const RISK_FILL_SUBSET_ALL_ORDERS_FILLED: risk_fill_subset_semantics_t = 1;

/// Fee treatment discriminant.
pub type risk_fee_treatment_t = u32;
/// Fragmentation-safe resting fees included (`FeeTreatment::RestingFeesIncluded`).
pub const RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED: risk_fee_treatment_t = 0;
/// Xynthex ADR 0014 parity mode (`FeeTreatment::Adr0014`).
pub const RISK_FEE_TREATMENT_ADR0014: risk_fee_treatment_t = 1;

/// Short-option buyback policy discriminant.
pub type risk_option_buyback_policy_t = u32;
/// Free collateral covers above-mark loss + fees (`OptionBuybackPolicy::CollateralDelta`).
pub const RISK_OPTION_BUYBACK_COLLATERAL_DELTA: risk_option_buyback_policy_t = 0;
/// Requires `available_cash >= premium + frag_fee` (`OptionBuybackPolicy::StrictCash`).
pub const RISK_OPTION_BUYBACK_STRICT_CASH: risk_option_buyback_policy_t = 1;
/// Pure per-instrument exemption (`OptionBuybackPolicy::PerInstrumentExemption`).
pub const RISK_OPTION_BUYBACK_PER_INSTRUMENT_EXEMPTION: risk_option_buyback_policy_t = 2;

/// Default policy when `option_buyback_policy == RISK_OPTION_BUYBACK_STRICT_CASH`.
pub type risk_strict_cash_default_policy_t = u32;
/// Normal `evaluate` rejects insufficient cash; `evaluate_privileged` bypasses (`AllowPrivilegedOnly`).
pub const RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY: risk_strict_cash_default_policy_t = 0;
/// Exempt inside `ReduceOnly` (`AllowInReduceOnly`).
pub const RISK_STRICT_CASH_ALLOW_IN_REDUCE_ONLY: risk_strict_cash_default_policy_t = 1;
/// Require cash coverage unconditionally (`DenyAlways`).
pub const RISK_STRICT_CASH_DENY_ALWAYS: risk_strict_cash_default_policy_t = 2;

/// `CancelAllResting` action filter discriminant.
pub type risk_kill_switch_action_filter_t = u32;
/// Cancel only risk-increasing orders (`KillSwitchActionFilter::RiskIncreasingOnly`).
pub const RISK_ACTION_FILTER_RISK_INCREASING_ONLY: risk_kill_switch_action_filter_t = 0;
/// Cancel all resting orders in scope (`KillSwitchActionFilter::All`).
pub const RISK_ACTION_FILTER_ALL: risk_kill_switch_action_filter_t = 1;

/// Commit outcome discriminant returned by `risk_admission_gate_commit`.
pub type risk_commit_outcome_t = u32;
/// Hold committed into resting state (`CommitOutcome::Committed`).
pub const RISK_COMMIT_COMMITTED: risk_commit_outcome_t = 0;
/// Hold was stale/superseded and rolled back (`CommitOutcome::RolledBackStale`).
pub const RISK_COMMIT_ROLLED_BACK_STALE: risk_commit_outcome_t = 1;
/// Resize target order no longer active (`CommitOutcome::RolledBackResizeTargetMissing`).
pub const RISK_COMMIT_ROLLED_BACK_RESIZE_TARGET_MISSING: risk_commit_outcome_t = 2;
/// Another live order already occupies `order_id` (`CommitOutcome::RolledBackDuplicateOrderId`).
pub const RISK_COMMIT_ROLLED_BACK_DUPLICATE_ORDER_ID: risk_commit_outcome_t = 3;

/// Built-in fee schedule kind discriminant.
pub type risk_fee_model_kind_t = u32;
/// Zero fee schedule (`ZeroFeeModel`).
pub const RISK_FEE_ZERO: risk_fee_model_kind_t = 0;
/// Linear proportional notional/premium schedule (`ProportionalFeeModel`).
pub const RISK_FEE_PROPORTIONAL: risk_fee_model_kind_t = 1;
/// Option underlying-capped schedule (`UnderlyingCappedFeeModel`).
pub const RISK_FEE_UNDERLYING_CAPPED: risk_fee_model_kind_t = 2;

/// Action kind emitted by `RiskMonitor`.
pub type risk_action_kind_t = u32;
/// Transition kill-switch mode (`RiskAction::SetKillSwitch`).
pub const RISK_ACTION_SET_KILL_SWITCH: risk_action_kind_t = 0;
/// Cancel resting orders in scope (`RiskAction::CancelAllResting`).
pub const RISK_ACTION_CANCEL_ALL_RESTING: risk_action_kind_t = 1;
/// Emit operator telemetry alert (`RiskAction::EmitAlert`).
pub const RISK_ACTION_EMIT_ALERT: risk_action_kind_t = 2;

/// Closed machine-readable alert code enum for `RiskAction::EmitAlert`.
pub type risk_alert_code_t = u32;
/// No alert (default / non-alert action).
pub const RISK_ALERT_NONE: risk_alert_code_t = 0;
/// Intraday drawdown limit breached (`"INTRADAY_DRAWDOWN_BREACH"`).
pub const RISK_ALERT_INTRADAY_DRAWDOWN_BREACH: risk_alert_code_t = 1;
/// Daily loss limit breached (`"DAILY_LOSS_BREACH"`).
pub const RISK_ALERT_DAILY_LOSS_BREACH: risk_alert_code_t = 2;
/// Consecutive loss limit breached (`"CONSECUTIVE_LOSSES"`).
pub const RISK_ALERT_CONSECUTIVE_LOSSES: risk_alert_code_t = 3;
/// Reject burst threshold breached (`"REJECT_BURST"`).
pub const RISK_ALERT_REJECT_BURST: risk_alert_code_t = 4;
/// Heartbeat deadman timeout breached (`"DEADMAN_TIMEOUT"`).
pub const RISK_ALERT_DEADMAN_TIMEOUT: risk_alert_code_t = 5;

/// Domain rejection reason (`0 = NONE`, any other value maps 1:1 to `RejectReason`).
pub type risk_reject_reason_t = u32;
/// Order approved (no rejection).
pub const RISK_REJECT_NONE: risk_reject_reason_t = 0;
/// `RejectReason::ZeroQuantity`.
pub const RISK_REJECT_ZERO_QUANTITY: risk_reject_reason_t = 1;
/// `RejectReason::KillSwitchHalted`.
pub const RISK_REJECT_KILL_SWITCH_HALTED: risk_reject_reason_t = 2;
/// `RejectReason::ReduceOnlyRequired`.
pub const RISK_REJECT_REDUCE_ONLY_REQUIRED: risk_reject_reason_t = 3;
/// `RejectReason::OrderQtyExceeded`.
pub const RISK_REJECT_ORDER_QTY_EXCEEDED: risk_reject_reason_t = 4;
/// `RejectReason::PositionLimitExceeded`.
pub const RISK_REJECT_POSITION_LIMIT_EXCEEDED: risk_reject_reason_t = 5;
/// `RejectReason::MaxOpenOrdersExceeded`.
pub const RISK_REJECT_MAX_OPEN_ORDERS_EXCEEDED: risk_reject_reason_t = 6;
/// `RejectReason::ArithmeticOverflow`.
pub const RISK_REJECT_ARITHMETIC_OVERFLOW: risk_reject_reason_t = 7;
/// `RejectReason::OrderNotionalExceeded`.
pub const RISK_REJECT_ORDER_NOTIONAL_EXCEEDED: risk_reject_reason_t = 8;
/// `RejectReason::GrossNotionalExceeded`.
pub const RISK_REJECT_GROSS_NOTIONAL_EXCEEDED: risk_reject_reason_t = 9;
/// `RejectReason::NetNotionalExceeded`.
pub const RISK_REJECT_NET_NOTIONAL_EXCEEDED: risk_reject_reason_t = 10;
/// `RejectReason::LeverageExceeded`.
pub const RISK_REJECT_LEVERAGE_EXCEEDED: risk_reject_reason_t = 11;
/// `RejectReason::RateLimitExceeded`.
pub const RISK_REJECT_RATE_LIMIT_EXCEEDED: risk_reject_reason_t = 12;
/// `RejectReason::OtrLimitExceeded`.
pub const RISK_REJECT_OTR_LIMIT_EXCEEDED: risk_reject_reason_t = 13;
/// `RejectReason::PriceBandExceeded`.
pub const RISK_REJECT_PRICE_BAND_EXCEEDED: risk_reject_reason_t = 14;
/// `RejectReason::CircuitBreakerTripped`.
pub const RISK_REJECT_CIRCUIT_BREAKER_TRIPPED: risk_reject_reason_t = 15;
/// `RejectReason::StaleMarketData`.
pub const RISK_REJECT_STALE_MARKET_DATA: risk_reject_reason_t = 16;
/// `RejectReason::LookAheadMarketData`.
pub const RISK_REJECT_LOOK_AHEAD_MARKET_DATA: risk_reject_reason_t = 17;
/// `RejectReason::ShortLocateInsufficient`.
pub const RISK_REJECT_SHORT_LOCATE_INSUFFICIENT: risk_reject_reason_t = 18;
/// `RejectReason::InsufficientCollateral`.
pub const RISK_REJECT_INSUFFICIENT_COLLATERAL: risk_reject_reason_t = 19;
/// `RejectReason::InsufficientCash`.
pub const RISK_REJECT_INSUFFICIENT_CASH: risk_reject_reason_t = 20;
/// `RejectReason::GreeksLimitExceeded`.
pub const RISK_REJECT_GREEKS_LIMIT_EXCEEDED: risk_reject_reason_t = 21;
/// `RejectReason::ConcentrationLimitExceeded`.
pub const RISK_REJECT_CONCENTRATION_LIMIT_EXCEEDED: risk_reject_reason_t = 22;
/// `RejectReason::StressBudgetExceeded`.
pub const RISK_REJECT_STRESS_BUDGET_EXCEEDED: risk_reject_reason_t = 23;
/// `RejectReason::FeeUncertified`.
pub const RISK_REJECT_FEE_UNCERTIFIED: risk_reject_reason_t = 24;
/// `RejectReason::InvalidState`.
pub const RISK_REJECT_INVALID_STATE: risk_reject_reason_t = 25;
/// `RejectReason::InstrumentRestricted`.
pub const RISK_REJECT_INSTRUMENT_RESTRICTED: risk_reject_reason_t = 26;
/// `RejectReason::LeverageAboveMaximum`.
pub const RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM: risk_reject_reason_t = 27;
/// `RejectReason::InstrumentPoolUnassigned`.
pub const RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED: risk_reject_reason_t = 29;
/// `RejectReason::PoolValuationMissing`.
pub const RISK_REJECT_POOL_VALUATION_MISSING: risk_reject_reason_t = 30;
/// `RejectReason::CollateralPoolMismatch`.
pub const RISK_REJECT_COLLATERAL_POOL_MISMATCH: risk_reject_reason_t = 31;
/// `RejectReason::ActionQuotaExceeded`.
pub const RISK_REJECT_ACTION_QUOTA_EXCEEDED: risk_reject_reason_t = 35;
/// `RejectReason::OpenOrderLimitExceeded`.
pub const RISK_REJECT_OPEN_ORDER_LIMIT_EXCEEDED: risk_reject_reason_t = 36;
/// `RejectReason::ProtectiveOrderLimitExceeded`.
pub const RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED: risk_reject_reason_t = 37;
/// `RejectReason::OraclePriceMissing`.
pub const RISK_REJECT_ORACLE_PRICE_MISSING: risk_reject_reason_t = 38;
/// `RejectReason::MarkPriceMissing`.
pub const RISK_REJECT_MARK_PRICE_MISSING: risk_reject_reason_t = 39;
/// `RejectReason::LookAheadOraclePrice`.
pub const RISK_REJECT_LOOK_AHEAD_ORACLE_PRICE: risk_reject_reason_t = 40;
/// `RejectReason::LookAheadMarkPrice`.
pub const RISK_REJECT_LOOK_AHEAD_MARK_PRICE: risk_reject_reason_t = 41;
/// `RejectReason::StaleOraclePrice`.
pub const RISK_REJECT_STALE_ORACLE_PRICE: risk_reject_reason_t = 42;
/// `RejectReason::StaleMarkPrice`.
pub const RISK_REJECT_STALE_MARK_PRICE: risk_reject_reason_t = 43;
/// `RejectReason::MarkOracleBandExceeded`.
pub const RISK_REJECT_MARK_ORACLE_BAND_EXCEEDED: risk_reject_reason_t = 44;
/// `RejectReason::OracleBandExceeded`.
pub const RISK_REJECT_ORACLE_BAND_EXCEEDED: risk_reject_reason_t = 45;
/// `RejectReason::MarkBandExceeded`.
pub const RISK_REJECT_MARK_BAND_EXCEEDED: risk_reject_reason_t = 46;
/// `RejectReason::ReduceOnlySessionClosed`.
pub const RISK_REJECT_REDUCE_ONLY_SESSION_CLOSED: risk_reject_reason_t = 48;
/// `RejectReason::ReduceOnlyVenueNotice`.
pub const RISK_REJECT_REDUCE_ONLY_VENUE_NOTICE: risk_reject_reason_t = 49;
/// `RejectReason::ReduceOnlyRulesExpired`.
pub const RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED: risk_reject_reason_t = 50;
/// `RejectReason::ReduceOnlyHostDefined`.
pub const RISK_REJECT_REDUCE_ONLY_HOST_DEFINED: risk_reject_reason_t = 51;
/// `RejectReason::OpenInterestCapExceeded`.
pub const RISK_REJECT_OPEN_INTEREST_CAP_EXCEEDED: risk_reject_reason_t = 54;
/// `RejectReason::OpenInterestDataUnavailable`.
pub const RISK_REJECT_OPEN_INTEREST_DATA_UNAVAILABLE: risk_reject_reason_t = 55;
/// `RejectReason::OpenInterestDataFromFuture`.
pub const RISK_REJECT_OPEN_INTEREST_DATA_FROM_FUTURE: risk_reject_reason_t = 56;
/// `RejectReason::MarginModeInUse`.
pub const RISK_REJECT_MARGIN_MODE_IN_USE: risk_reject_reason_t = 57;
/// `RejectReason::MarginModeUnsupported`.
pub const RISK_REJECT_MARGIN_MODE_UNSUPPORTED: risk_reject_reason_t = 58;
/// `RejectReason::IsolatedWithdrawalNotAllowed`.
pub const RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED: risk_reject_reason_t = 59;
/// `RejectReason::IsolatedMarginInsufficient`.
pub const RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT: risk_reject_reason_t = 60;
/// `RejectReason::LiquidationTooClose`.
pub const RISK_REJECT_LIQUIDATION_TOO_CLOSE: risk_reject_reason_t = 61;
/// `RejectReason::LiquidationPriceUnknown`.
pub const RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN: risk_reject_reason_t = 62;
/// `RejectReason::BeyondLiquidationPrice`.
pub const RISK_REJECT_BEYOND_LIQUIDATION_PRICE: risk_reject_reason_t = 63;
/// `RejectReason::FundingRateExceeded`.
pub const RISK_REJECT_FUNDING_RATE_EXCEEDED: risk_reject_reason_t = 64;
/// `RejectReason::FundingPaidExceeded`.
pub const RISK_REJECT_FUNDING_PAID_EXCEEDED: risk_reject_reason_t = 65;
/// `RejectReason::StaleFundingRate`.
pub const RISK_REJECT_STALE_FUNDING_RATE: risk_reject_reason_t = 66;
/// `RejectReason::LookAheadFundingRate`.
pub const RISK_REJECT_LOOK_AHEAD_FUNDING_RATE: risk_reject_reason_t = 67;

/// Domain evaluation verdict (`approved == 1` => approved, `0` => rejected with `reject_reason`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_verdict_t {
    /// Caller-populated `sizeof(risk_verdict_t)`.
    pub struct_size: u32,
    /// `1` if approved, `0` if rejected.
    pub approved: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
    /// Rejection reason (`RISK_REJECT_NONE` when `approved == 1`).
    pub reject_reason: risk_reject_reason_t,
}

/// Hierarchical scope key (`Global`, `Venue`, `Account`, `Strategy`, `Underlying`, or `Instrument`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_scope_key_t {
    /// Scope kind (`RISK_SCOPE_*`).
    pub kind: risk_scope_kind_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Scope identifier (ignored when `kind == RISK_SCOPE_GLOBAL`).
    pub id: u64,
}

/// Six-level scope context passed to hierarchical and admission checks.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_context_t {
    /// Caller-populated `sizeof(risk_context_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Venue identifier.
    pub venue_id: u64,
    /// Account identifier.
    pub account_id: u64,
    /// Strategy identifier.
    pub strategy_id: u64,
    /// Underlying identifier.
    pub underlying_id: u64,
    /// Instrument identifier.
    pub instrument_id: u64,
}

/// Per-instrument limits for `risk_pre_trade_gate_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_order_limits_t {
    /// Caller-populated `sizeof(risk_order_limits_t)`.
    pub struct_size: u32,
    /// `1` if `max_order_qty` is set, `0` for none.
    pub has_max_order_qty: u8,
    /// `1` if `max_position_abs` is set, `0` for none.
    pub has_max_position_abs: u8,
    /// `1` if `max_open_orders` is set, `0` for none.
    pub has_max_open_orders: u8,
    /// Explicit zero padding.
    pub _pad: u8,
    /// Maximum single-order quantity in lots.
    pub max_order_qty: u64,
    /// Maximum absolute signed position after fill.
    pub max_position_abs: risk_i128_t,
    /// Maximum concurrent open orders before submitting a new order.
    pub max_open_orders: u32,
    /// Explicit zero padding.
    pub _pad2: u32,
}

/// Order snapshot evaluated by `risk_pre_trade_gate_evaluate`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_order_check_input_t {
    /// Caller-populated `sizeof(risk_order_check_input_t)`.
    pub struct_size: u32,
    /// Order side (`RISK_SIDE_BUY` or `RISK_SIDE_SELL`).
    pub side: risk_side_t,
    /// Target instrument identifier.
    pub instrument_id: u64,
    /// Order quantity in integer lots.
    pub qty: u64,
    /// Current signed position on the instrument prior to this order.
    pub current_position: risk_i128_t,
    /// Current number of open orders on the instrument prior to this order.
    pub open_orders: u32,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Opposite-side resting reducing lots already committed.
    pub resting_reducing: u64,
}

/// Order-to-Trade Ratio (OTR) configuration for `risk_check_otr`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_otr_config_t {
    /// Caller-populated `sizeof(risk_otr_config_t)`.
    pub struct_size: u32,
    /// `1` to exempt strictly risk-reducing orders in addition to cancels.
    pub exempt_reduce_only: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
    /// Free order-message allowance before ratio binds.
    pub free_allowance: u64,
    /// Maximum allowed order messages per fill (`>= 1`).
    pub max_ratio: u64,
}

/// Scope-aggregated exposure thresholds inside `risk_scope_limits_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_scope_aggregate_thresholds_t {
    /// `1` if `max_open_orders` is set.
    pub has_max_open_orders: u8,
    /// `1` if `max_position_abs` is set.
    pub has_max_position_abs: u8,
    /// `1` if `max_gross_notional` is set.
    pub has_max_gross_notional: u8,
    /// `1` if `max_net_notional` is set.
    pub has_max_net_notional: u8,
    /// `1` if `max_leverage_bps` is set.
    pub has_max_leverage_bps: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
    /// Maximum concurrent resting orders across this scope.
    pub max_open_orders: u32,
    /// Maximum leverage ratio in basis points (`10_000 == 1.0x`).
    pub max_leverage_bps: u32,
    /// Maximum absolute signed position on the target instrument within this scope.
    pub max_position_abs: risk_i128_t,
    /// Maximum gross notional across all positions in this scope.
    pub max_gross_notional: risk_u128_t,
    /// Maximum absolute net notional across all positions in this scope.
    pub max_net_notional: risk_u128_t,
    /// `1` if the `open_order_limit` group is set.
    pub has_open_order_limit: u8,
    /// `1` if `protective_order_threshold` is set (requires `has_open_order_limit`).
    pub has_protective_order_threshold: u8,
    /// Explicit zero padding.
    pub _pad2: [u8; 2],
    /// Open order limit, usually from `risk_open_order_limit_at`.
    pub open_order_limit: u32,
    /// Number of open orders from which reduce-only and trigger orders are rejected.
    pub protective_order_threshold: u32,
    /// Slots kept free for reduce-only and trigger orders (`0` turns this off).
    pub reserved_protective_slots: u32,
}

/// Limits on the oracle and mark prices inside `risk_scope_limits_t`.
///
/// Bands are in basis points (`< 10_000`). The adverse side is a buy above the reference or a
/// sell below it; the passive side is the opposite. A zeroed struct sets no limit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_reference_price_limits_t {
    /// `1` if `oracle_adverse_bps` is set.
    pub has_oracle_adverse_bps: u8,
    /// `1` if `oracle_passive_bps` is set.
    pub has_oracle_passive_bps: u8,
    /// `1` if `mark_adverse_bps` is set.
    pub has_mark_adverse_bps: u8,
    /// `1` if `mark_passive_bps` is set.
    pub has_mark_passive_bps: u8,
    /// `1` if `mark_oracle_band_bps` is set.
    pub has_mark_oracle_band_bps: u8,
    /// `1` if `max_oracle_age_ns` is set.
    pub has_max_oracle_age_ns: u8,
    /// `1` if `max_mark_age_ns` is set.
    pub has_max_mark_age_ns: u8,
    /// Explicit zero padding.
    pub _pad: u8,
    /// Order against oracle, adverse side.
    pub oracle_adverse_bps: u32,
    /// Order against oracle, passive side.
    pub oracle_passive_bps: u32,
    /// Order against mark, adverse side.
    pub mark_adverse_bps: u32,
    /// Order against mark, passive side.
    pub mark_passive_bps: u32,
    /// Mark against oracle, measured on the oracle price.
    pub mark_oracle_band_bps: u32,
    /// Explicit zero padding.
    pub _pad2: u32,
    /// Maximum age of the oracle price in nanoseconds.
    pub max_oracle_age_ns: u64,
    /// Maximum age of the mark price in nanoseconds.
    pub max_mark_age_ns: u64,
}

/// Per-scope limits assignable to any level of `HierarchicalGate` or `AdmissionGate`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_scope_limits_t {
    /// Caller-populated `sizeof(risk_scope_limits_t)`.
    pub struct_size: u32,
    /// Kill-switch mode (`RISK_KILL_SWITCH_*`).
    pub kill_switch: risk_kill_switch_mode_t,
    /// `1` if `max_order_qty` is set.
    pub has_max_order_qty: u8,
    /// `1` if `max_order_notional` is set.
    pub has_max_order_notional: u8,
    /// `1` if `price_band_bps` is set.
    pub has_price_band_bps: u8,
    /// `1` if `max_md_age_ns` is set.
    pub has_max_md_age_ns: u8,
    /// `1` if OTR cap (`otr_*` fields) is set.
    pub has_otr: u8,
    /// `1` if non-cancel orders at this scope are blocked.
    pub restricted: u8,
    /// `1` to exempt strictly risk-reducing orders under OTR.
    pub otr_exempt_reduce_only: u8,
    /// Explicit zero padding.
    pub _pad: u8,
    /// Price band deviation limit in basis points (`< 10_000`).
    pub price_band_bps: u32,
    /// Explicit zero padding.
    pub _pad2: u32,
    /// Maximum single-order quantity in lots.
    pub max_order_qty: u64,
    /// Maximum allowed market-data age in nanoseconds.
    pub max_md_age_ns: u64,
    /// OTR free message allowance (used when `has_otr == 1`).
    pub otr_free_allowance: u64,
    /// OTR max messages per fill (used when `has_otr == 1`).
    pub otr_max_ratio: u64,
    /// Maximum single-order notional in quote quanta.
    pub max_order_notional: risk_u128_t,
    /// Scope-aggregated thresholds.
    pub aggregates: risk_scope_aggregate_thresholds_t,
    /// Separate limits against the oracle and mark prices.
    pub reference_prices: risk_reference_price_limits_t,
    /// Minimum distance from the mark to the liquidation price, in basis points of the mark. Only
    /// `risk_admission_gate_*` can check it, with `liquidation_price` of the account snapshot.
    pub min_liquidation_distance_bps: u32,
    /// `1` if `min_liquidation_distance_bps` is set.
    pub has_min_liquidation_distance_bps: u8,
    /// Explicit zero padding.
    pub _pad3: [u8; 3],
}

/// Incoming new order evaluated by `HierarchicalGate` and `AdmissionGate`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_new_order_input_t {
    /// Caller-populated `sizeof(risk_new_order_input_t)`.
    pub struct_size: u32,
    /// Instrument kind (`RISK_INSTRUMENT_*`).
    pub kind: risk_instrument_kind_t,
    /// Order side (`RISK_SIDE_*`).
    pub side: risk_side_t,
    /// `1` if cancelling an existing resting order, `0` otherwise.
    pub is_cancel: u8,
    /// `1` if the order carries the reduce-only flag of the venue.
    pub reduce_only: u8,
    /// `1` if the order is a trigger (stop or take profit) order.
    pub trigger: u8,
    /// Explicit zero padding.
    pub _pad: u8,
    /// Target instrument identifier.
    pub instrument_id: u64,
    /// Order quantity in integer lots.
    pub qty_lots: u64,
    /// Limit price in ticks.
    pub limit_price_ticks: risk_u128_t,
    /// Lot size multiplier (`>= 1`).
    pub lot_size: risk_u128_t,
    /// Contract numerator (`>= 1`).
    pub contract_num: risk_u128_t,
    /// Contract denominator (`>= 1`).
    pub contract_den: risk_u128_t,
    /// Current mark price in ticks.
    pub mark_price_ticks: risk_u128_t,
    /// Current underlying index price in ticks.
    pub index_price_ticks: risk_u128_t,
    /// Tick size (`>= 1`).
    pub tick_size: risk_u128_t,
}

/// Immutable order shape passed to `risk_admission_gate_resize`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_order_shape_t {
    /// Caller-populated `sizeof(risk_order_shape_t)`.
    pub struct_size: u32,
    /// Order side (`RISK_SIDE_*`).
    pub side: risk_side_t,
    /// Remaining open quantity in lots.
    pub qty_lots: u64,
    /// Limit price in ticks.
    pub limit_price_ticks: risk_u128_t,
    /// `1` if the order carries the reduce-only flag of the venue.
    pub reduce_only: u8,
    /// `1` if the order is a trigger (stop or take profit) order.
    pub trigger: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 6],
}

/// Price with its own timestamp, optional inside `risk_reference_quote_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_timed_price_t {
    /// `1` if the price is present. `0` means no price, and the other fields are ignored.
    pub is_present: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
    /// Time of the price in nanoseconds.
    pub timestamp_ns: u64,
    /// Price in ticks.
    pub price_ticks: risk_u128_t,
}

/// Freshness-tagged market reference quote.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_reference_quote_t {
    /// Caller-populated `sizeof(risk_reference_quote_t)`.
    pub struct_size: u32,
    /// `1` if `mark_ticks` is present.
    pub has_mark_ticks: u8,
    /// `1` if `best_bid_ticks` is present.
    pub has_best_bid_ticks: u8,
    /// `1` if `best_ask_ticks` is present.
    pub has_best_ask_ticks: u8,
    /// Explicit zero padding.
    pub _pad: u8,
    /// Index / fair reference price in ticks.
    pub index_ticks: risk_u128_t,
    /// Optional mark price in ticks.
    pub mark_ticks: risk_u128_t,
    /// Optional best bid in ticks.
    pub best_bid_ticks: risk_u128_t,
    /// Optional best ask in ticks.
    pub best_ask_ticks: risk_u128_t,
    /// Timestamp in nanoseconds of the index, mark, bid, and ask fields above.
    pub timestamp_ns: u64,
    /// Oracle price with its own timestamp, used only by `reference_prices` limits.
    pub oracle_price: risk_timed_price_t,
    /// Mark price with its own timestamp, used only by `reference_prices` limits.
    pub mark_price: risk_timed_price_t,
}

/// Fixed-layout array element representing one scope's host exposure snapshot.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_scope_exposure_t {
    /// Scope key.
    pub scope: risk_scope_key_t,
    /// Signed position in lots for the target instrument in this scope.
    pub position_lots: i64,
    /// Gross notional across all positions in this scope (quote quanta).
    pub gross_notional: risk_i128_t,
    /// Signed net notional across all positions in this scope (quote quanta).
    pub net_notional: risk_i128_t,
    /// `1` if `equity_quanta` is present, `0` for `None`.
    pub has_equity_quanta: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
    /// Optional total equity in this scope for leverage checks.
    pub equity_quanta: risk_i128_t,
}

/// Fixed-layout array element representing one open position in `risk_account_snapshot_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_position_entry_t {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Instrument kind (`RISK_INSTRUMENT_*`).
    pub kind: risk_instrument_kind_t,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Signed open position in lots (`> 0` long, `< 0` short).
    pub position_lots: i64,
    /// Cost basis in cash quanta.
    pub basis_quanta: risk_i128_t,
    /// Current mark price in ticks.
    pub mark_price_ticks: risk_u128_t,
    /// Underlying index price in ticks.
    pub index_price_ticks: risk_u128_t,
    /// Lot size (`>= 1`).
    pub lot_size: risk_u128_t,
    /// Contract numerator (`>= 1`).
    pub contract_num: risk_u128_t,
    /// Contract denominator (`>= 1`).
    pub contract_den: risk_u128_t,
    /// Tick size (`>= 1`).
    pub tick_size: risk_u128_t,
}

/// Host account exposure snapshot passed to `risk_admission_gate_*`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct risk_account_snapshot_t {
    /// Caller-populated `sizeof(risk_account_snapshot_t)`.
    pub struct_size: u32,
    /// `1` if `positions_version` is supplied to enable position-sweep skipping.
    pub has_positions_version: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 3],
    /// Monotonic host positions version (used when `has_positions_version == 1`).
    pub positions_version: u64,
    /// Available quote cash in cash quanta.
    pub cash_quanta: risk_i128_t,
    /// Total equity/collateral valuation in cash quanta.
    pub collateral_quanta: risk_i128_t,
    /// Base asset balance in base quanta for the target instrument (used by Spot sells).
    pub base_quanta: risk_i128_t,
    /// Pointer to `positions_len` elements (may be `NULL` iff `positions_len == 0`).
    pub positions: *const risk_position_entry_t,
    /// Number of elements in `positions`.
    pub positions_len: usize,
    /// Collateral pool of these figures and positions (`0` is the default pool). An order on an
    /// instrument of another pool is rejected.
    pub pool_id: u64,
    /// Instruments in an isolated margin mode (may be `NULL` iff `isolated_len == 0`). The
    /// figures and `positions` above must not include them. Without the row of an isolated
    /// instrument, its orders are rejected.
    pub isolated: *const risk_isolated_margin_t,
    /// Number of elements in `isolated`.
    pub isolated_len: usize,
    /// Source of liquidation prices, called only with `min_liquidation_distance_bps`. With that
    /// limit and `NULL` here, every price is unknown.
    pub liquidation_price: risk_liquidation_price_fn,
    /// First argument of `liquidation_price` (may be `NULL`).
    pub liquidation_user_data: *mut c_void,
}

/// Fixed-layout array element: balance and position of an instrument in an isolated margin mode.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_isolated_margin_t {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// `1` if `position` is present, `0` without an open position.
    pub has_position: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
    /// Assigned margin plus unrealized profit and loss, in cash quanta of the pool.
    pub collateral_quanta: risk_i128_t,
    /// Open position on `instrument_id`.
    pub position: risk_position_entry_t,
}

/// Collateral pool registered with `risk_admission_gate_register_pool`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_collateral_pool_t {
    /// Caller-populated `sizeof(risk_collateral_pool_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad: u32,
    /// Pool identifier (not `0`, the default pool).
    pub pool_id: u64,
    /// Collateral asset of the pool.
    pub asset_id: u64,
    /// Cash quantum of the pool (`>= 1`).
    pub cash_quantum: risk_u128_t,
}

/// Fixed-layout array element: position of one account on the instrument of
/// `risk_admission_gate_change_instrument_pool` or `risk_admission_gate_exposure_adding_orders`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_account_position_t {
    /// Account identifier.
    pub account_id: u64,
    /// Signed position in lots.
    pub position_lots: i64,
}

/// Fixed-layout array element representing one progressive linear margin tier.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_linear_tier_t {
    /// Lower notional bound in cash quanta (`tiers[0].floor_notional` must be `0`).
    pub floor_notional: risk_u128_t,
    /// Initial margin rate in basis points (`<= 10_000`).
    pub im_bps: u32,
    /// Maintenance margin rate in basis points (`<= im_bps`).
    pub mm_bps: u32,
}

/// Fixed-layout array element representing one progressive margin tier with exact rates.
///
/// Each rate is a fraction with `0 < num <= den`; it does not need to be in lowest terms.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_rational_tier_t {
    /// Lower notional bound in cash quanta (`tiers[0].floor_notional` must be `0`).
    pub floor_notional: risk_u128_t,
    /// Numerator of the initial margin rate.
    pub im_num: u64,
    /// Denominator of the initial margin rate.
    pub im_den: u64,
    /// Numerator of the maintenance margin rate.
    pub mm_num: u64,
    /// Denominator of the maintenance margin rate.
    pub mm_den: u64,
}

/// Leverage as an exact fraction `num / den` of at least `1`, so `2.5` is `5 / 2`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_leverage_t {
    /// Numerator.
    pub num: u64,
    /// Denominator.
    pub den: u64,
}

/// Leverage that one account chose for one instrument.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_account_leverage_t {
    /// Account that chose the leverage.
    pub account_id: u64,
    /// Instrument it applies to.
    pub instrument_id: u64,
    /// Chosen leverage.
    pub leverage: risk_leverage_t,
}

/// Concrete fee schedule configuration for `risk_admission_gate_*`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_fee_model_config_t {
    /// Caller-populated `sizeof(risk_fee_model_config_t)`.
    pub struct_size: u32,
    /// Fee schedule kind (`RISK_FEE_*`).
    pub kind: risk_fee_model_kind_t,
    /// Rate in basis points (`<= 10_000`).
    pub rate_bps: u32,
    /// Cap fraction of option premium in basis points (`<= 10_000`, `RISK_FEE_UNDERLYING_CAPPED`).
    pub cap_bps: u32,
    /// `1` if `max_fee_order` truncates toward zero instead of ceiling.
    pub truncate_whole_order: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
    /// Flat per-fill surcharge in cash quanta.
    pub flat_per_fill_quanta: risk_u128_t,
    /// Lot size multiplier (`>= 1`).
    pub lot_size: risk_u128_t,
    /// Contract numerator (`>= 1`).
    pub contract_num: risk_u128_t,
    /// Contract denominator (`>= 1`).
    pub contract_den: risk_u128_t,
    /// Cash quantum grid unit (`>= 1`).
    pub cash_quantum: risk_u128_t,
}

/// Configuration for `risk_admission_gate_create`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_admission_gate_config_t {
    /// Caller-populated `sizeof(risk_admission_gate_config_t)`.
    pub struct_size: u32,
    /// Fill-subset semantics (`RISK_FILL_SUBSET_*`).
    pub fill_subset_semantics: risk_fill_subset_semantics_t,
    /// Fee treatment (`RISK_FEE_TREATMENT_*`).
    pub fee_treatment: risk_fee_treatment_t,
    /// Short-option buyback policy (`RISK_OPTION_BUYBACK_*`).
    pub option_buyback_policy: risk_option_buyback_policy_t,
    /// Strict-cash default policy (`RISK_STRICT_CASH_*`, used when `StrictCash`).
    pub strict_cash_default_policy: risk_strict_cash_default_policy_t,
    /// `1` to mint a `risk_privileged_cap_t` handle, `0` otherwise.
    pub enable_privileged_cap: u8,
    /// `1` if `logical_gate_id` is configured for cross-process replay binding.
    pub has_logical_gate_id: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 2],
    /// Logical gate identifier (used when `has_logical_gate_id == 1`).
    pub logical_gate_id: u64,
    /// Minimum cash quantum unit (`>= 1`).
    pub cash_quantum: risk_u128_t,
    /// Initial pre-allocated account capacity.
    pub accounts_capacity: usize,
    /// Initial pre-allocated account-instrument line capacity.
    pub lines_capacity: usize,
    /// Initial pre-allocated live order capacity.
    pub orders_capacity: usize,
    /// Exact fixed capacity of the FFI pending hold table.
    pub pending_holds_capacity: usize,
}

/// Process-local, gate-bound admission hold token (`gate_id + raw_token`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_hold_token_t {
    /// Issuing `AdmissionGate` instance ID.
    pub gate_id: u64,
    /// Pure history-only `(slot_gen << 24) | pslot` raw token.
    pub raw_token: u64,
}

/// Durable, deterministically replayable recovery token.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_replay_token_t {
    /// `1` if `logical_gate_id` is present, `0` for `None`.
    pub has_logical_gate_id: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 7],
    /// Optional deterministic logical gate identifier.
    pub logical_gate_id: u64,
    /// Pure history-only `(slot_gen << 24) | pslot` raw token.
    pub raw_token: u64,
}

/// Result of `reserve`, `resize`, or `evaluate_privileged`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_hold_result_t {
    /// Caller-populated `sizeof(risk_hold_result_t)`.
    pub struct_size: u32,
    /// `1` if approved and a hold was acquired, `0` if rejected.
    pub approved: u8,
    /// `1` if produced by `resize`, `0` otherwise.
    pub is_resize: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 2],
    /// Rejection reason (`RISK_REJECT_NONE` when `approved == 1`).
    pub reject_reason: risk_reject_reason_t,
    /// Explicit zero padding.
    pub _pad2: u32,
    /// Process-local hold token (valid when `approved == 1`).
    pub hold_token: risk_hold_token_t,
    /// Durable replay token (valid when `approved == 1`).
    pub replay_token: risk_replay_token_t,
    /// Reserved quote cash quanta (valid when `approved == 1`).
    pub reserved_cash: risk_i128_t,
    /// Reserved base inventory quanta (valid when `approved == 1`).
    pub reserved_base: risk_u128_t,
}

/// Fixed-layout array element for `risk_admission_gate_reconcile_scope_orders`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_scope_order_count_t {
    /// Scope key to reconcile.
    pub scope: risk_scope_key_t,
    /// Host-authoritative open order count for `scope`.
    pub count: u32,
    /// Explicit zero padding.
    pub _pad: u32,
}

/// Configuration for `risk_monitor_create`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_monitor_config_t {
    /// Caller-populated `sizeof(risk_monitor_config_t)`.
    pub struct_size: u32,
    /// Mode entered on drawdown/loss trip (`REDUCE_ONLY` or `HALTED`).
    pub loss_trip_mode: risk_kill_switch_mode_t,
    /// Target scope governed by this monitor.
    pub scope: risk_scope_key_t,
    /// `1` if `max_intraday_drawdown_quanta` is set.
    pub has_max_intraday_drawdown_quanta: u8,
    /// `1` if `max_daily_loss_quanta` is set.
    pub has_max_daily_loss_quanta: u8,
    /// `1` if `max_consecutive_losses` is set.
    pub has_max_consecutive_losses: u8,
    /// `1` if `reject_burst_limit` is set.
    pub has_reject_burst_limit: u8,
    /// `1` if `deadman_timeout_ns` is set.
    pub has_deadman_timeout_ns: u8,
    /// `1` to emit `CancelAllResting` automatically on loss/burst/deadman trips.
    pub cancel_increasing_on_loss_trip: u8,
    /// Explicit zero padding.
    pub _pad: [u8; 2],
    /// Consecutive losing trades before triggering `ReduceOnly`.
    pub max_consecutive_losses: u32,
    /// Reject count threshold within anomaly window before tripping `Halted`.
    pub reject_burst_limit: u32,
    /// Maximum intraday peak-to-trough drawdown in cash quanta.
    pub max_intraday_drawdown_quanta: risk_i128_t,
    /// Maximum daily realized+unrealized loss in cash quanta.
    pub max_daily_loss_quanta: risk_i128_t,
    /// Reject burst window duration in nanoseconds.
    pub reject_burst_window_ns: u64,
    /// Heartbeat deadman timeout in nanoseconds.
    pub deadman_timeout_ns: u64,
    /// Optional preallocated run slots for the sliding reject window (`0` = lazy).
    pub prealloc_reject_window_runs: usize,
}

/// Deterministic alert or control action emitted by `risk_monitor_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_action_t {
    /// Action discriminant (`RISK_ACTION_*`).
    pub kind: risk_action_kind_t,
    /// New mode (valid when `kind == RISK_ACTION_SET_KILL_SWITCH`).
    pub mode: risk_kill_switch_mode_t,
    /// Cancel filter (valid when `kind == RISK_ACTION_CANCEL_ALL_RESTING`).
    pub filter: risk_kill_switch_action_filter_t,
    /// Alert code (valid when `kind == RISK_ACTION_EMIT_ALERT`).
    pub alert_code: risk_alert_code_t,
    /// Target scope for this action.
    pub scope: risk_scope_key_t,
}

/// Inline fixed-capacity output buffer for `risk_monitor_*` triggers (`len <= 3`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct risk_monitor_actions_t {
    /// Caller-populated `sizeof(risk_monitor_actions_t)`.
    pub struct_size: u32,
    /// Number of populated entries in `actions` (`0..=RISK_MONITOR_MAX_ACTIONS`).
    pub len: u32,
    /// Emitted actions (`0..len`).
    pub actions: [risk_action_t; RISK_MONITOR_MAX_ACTIONS],
}

/// Configuration for `risk_dense_scenario_cache_create` (`DenseScenarioConfig`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct risk_dense_scenario_config_t {
    /// Caller-populated `sizeof(risk_dense_scenario_config_t)`.
    pub struct_size: u32,
    /// Decimal places of cash (`<= 18`).
    pub cash_dp: u32,
    /// Product scale `K` of intermediate scenario terms (`<= 28`).
    pub product_scale_k: u32,
    /// Short option floor rate in basis points (`0..=10_000`).
    pub short_option_floor_bps: u32,
    /// Linear leg floor rate in basis points (`0..=10_000`).
    pub linear_floor_bps: u32,
    /// Fee treatment governing scenario order terms and `D_adm` (`RISK_FEE_TREATMENT_*`).
    pub fee_treatment: risk_fee_treatment_t,
    /// Number of scenarios `S >= 1`.
    pub num_scenarios: usize,
    /// Pointer to `grid_moves_len` strictly ascending `int32_t` grid moves in bps.
    pub grid_moves_bps: *const i32,
    /// Number of elements in `grid_moves_bps` (`>= 1`).
    pub grid_moves_len: usize,
}

/// Decodes a C `u8` boolean (`0` or `1`; any other value yields `RISK_STATUS_INVALID_ENUM`).
#[inline]
pub(crate) fn decode_bool(v: u8) -> Result<bool, risk_status_t> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Decodes `risk_side_t` into [`Side`].
#[inline]
pub(crate) fn decode_side(v: risk_side_t) -> Result<Side, risk_status_t> {
    match v {
        RISK_SIDE_BUY => Ok(Side::Buy),
        RISK_SIDE_SELL => Ok(Side::Sell),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Decodes `risk_instrument_kind_t` into [`InstrumentKind`].
#[inline]
pub(crate) fn decode_instrument_kind(
    v: risk_instrument_kind_t,
) -> Result<InstrumentKind, risk_status_t> {
    match v {
        RISK_INSTRUMENT_SPOT => Ok(InstrumentKind::Spot),
        RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP => Ok(InstrumentKind::LinearFutureOrPerp),
        RISK_INSTRUMENT_OPTION => Ok(InstrumentKind::Option),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Decodes `risk_kill_switch_mode_t` into [`KillSwitchMode`].
#[inline]
pub(crate) fn decode_kill_switch_mode(
    v: risk_kill_switch_mode_t,
) -> Result<KillSwitchMode, risk_status_t> {
    match v {
        RISK_KILL_SWITCH_ACTIVE => Ok(KillSwitchMode::Active),
        RISK_KILL_SWITCH_REDUCE_ONLY => Ok(KillSwitchMode::ReduceOnly),
        RISK_KILL_SWITCH_HALTED => Ok(KillSwitchMode::Halted),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Encodes [`KillSwitchMode`] into `risk_kill_switch_mode_t`.
#[inline]
#[must_use]
pub(crate) const fn encode_kill_switch_mode(m: KillSwitchMode) -> risk_kill_switch_mode_t {
    match m {
        KillSwitchMode::Active => RISK_KILL_SWITCH_ACTIVE,
        KillSwitchMode::ReduceOnly => RISK_KILL_SWITCH_REDUCE_ONLY,
        KillSwitchMode::Halted => RISK_KILL_SWITCH_HALTED,
    }
}

/// Decodes `risk_scope_key_t` into [`ScopeKey`].
#[inline]
pub(crate) fn decode_scope_key(s: risk_scope_key_t) -> Result<ScopeKey, risk_status_t> {
    match s.kind {
        RISK_SCOPE_GLOBAL => Ok(ScopeKey::Global),
        RISK_SCOPE_VENUE => Ok(ScopeKey::Venue(VenueId(s.id))),
        RISK_SCOPE_ACCOUNT => Ok(ScopeKey::Account(AccountId(s.id))),
        RISK_SCOPE_STRATEGY => Ok(ScopeKey::Strategy(StrategyId(s.id))),
        RISK_SCOPE_UNDERLYING => Ok(ScopeKey::Underlying(UnderlyingId(s.id))),
        RISK_SCOPE_INSTRUMENT => Ok(ScopeKey::Instrument(InstrumentId(s.id))),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Encodes [`ScopeKey`] into `(risk_scope_kind_t, u64)`.
#[inline]
#[must_use]
pub(crate) const fn encode_scope_key(scope: ScopeKey) -> risk_scope_key_t {
    match scope {
        ScopeKey::Global => risk_scope_key_t {
            kind: RISK_SCOPE_GLOBAL,
            _pad: 0,
            id: 0,
        },
        ScopeKey::Venue(v) => risk_scope_key_t {
            kind: RISK_SCOPE_VENUE,
            _pad: 0,
            id: v.0,
        },
        ScopeKey::Account(a) => risk_scope_key_t {
            kind: RISK_SCOPE_ACCOUNT,
            _pad: 0,
            id: a.0,
        },
        ScopeKey::Strategy(s) => risk_scope_key_t {
            kind: RISK_SCOPE_STRATEGY,
            _pad: 0,
            id: s.0,
        },
        ScopeKey::Underlying(u) => risk_scope_key_t {
            kind: RISK_SCOPE_UNDERLYING,
            _pad: 0,
            id: u.0,
        },
        ScopeKey::Instrument(i) => risk_scope_key_t {
            kind: RISK_SCOPE_INSTRUMENT,
            _pad: 0,
            id: i.0,
        },
    }
}

/// Decodes `risk_fee_treatment_t` into [`FeeTreatment`].
#[inline]
pub(crate) fn decode_fee_treatment(v: risk_fee_treatment_t) -> Result<FeeTreatment, risk_status_t> {
    match v {
        RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED => Ok(FeeTreatment::RestingFeesIncluded),
        RISK_FEE_TREATMENT_ADR0014 => Ok(FeeTreatment::Adr0014),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Decodes `risk_privileged_origin_t` into [`PrivilegedOrigin`].
#[inline]
pub(crate) fn decode_privileged_origin(
    v: risk_privileged_origin_t,
) -> Result<PrivilegedOrigin, risk_status_t> {
    match v {
        RISK_PRIVILEGED_LIQUIDATION_CLOSEOUT => Ok(PrivilegedOrigin::LiquidationCloseout),
        RISK_PRIVILEGED_ADL_FORCED_MATCH => Ok(PrivilegedOrigin::AdlForcedMatch),
        RISK_PRIVILEGED_ADMIN_INTERVENTION => Ok(PrivilegedOrigin::AdminIntervention),
        _ => Err(RISK_STATUS_INVALID_ENUM),
    }
}

/// Decodes `risk_context_t` into [`RiskContext`].
#[inline]
pub(crate) fn decode_context(c: &risk_context_t) -> Result<RiskContext, risk_status_t> {
    check_struct_size::<risk_context_t>(c.struct_size)?;
    Ok(RiskContext {
        venue: VenueId(c.venue_id),
        account: AccountId(c.account_id),
        strategy: StrategyId(c.strategy_id),
        underlying: UnderlyingId(c.underlying_id),
        instrument: InstrumentId(c.instrument_id),
    })
}

/// Decodes `risk_new_order_input_t` into [`NewOrderInput`].
#[inline]
pub(crate) fn decode_new_order(o: &risk_new_order_input_t) -> Result<NewOrderInput, risk_status_t> {
    check_struct_size::<risk_new_order_input_t>(o.struct_size)?;
    Ok(NewOrderInput {
        instrument_id: InstrumentId(o.instrument_id),
        kind: decode_instrument_kind(o.kind)?,
        side: decode_side(o.side)?,
        qty_lots: o.qty_lots,
        limit_price_ticks: o.limit_price_ticks.to_u128(),
        lot_size: o.lot_size.to_u128(),
        contract_num: o.contract_num.to_u128(),
        contract_den: o.contract_den.to_u128(),
        mark_price_ticks: o.mark_price_ticks.to_u128(),
        index_price_ticks: o.index_price_ticks.to_u128(),
        tick_size: o.tick_size.to_u128(),
        is_cancel: decode_bool(o.is_cancel)?,
        reduce_only: decode_bool(o.reduce_only)?,
        trigger: decode_bool(o.trigger)?,
    })
}

/// Decodes `risk_order_shape_t` into [`OrderShape`].
#[inline]
pub(crate) fn decode_order_shape(s: &risk_order_shape_t) -> Result<OrderShape, risk_status_t> {
    check_struct_size::<risk_order_shape_t>(s.struct_size)?;
    Ok(OrderShape {
        side: decode_side(s.side)?,
        qty_lots: s.qty_lots,
        limit_price_ticks: s.limit_price_ticks.to_u128(),
        reduce_only: decode_bool(s.reduce_only)?,
        trigger: decode_bool(s.trigger)?,
    })
}

/// Decodes the open order limit group, refusing a threshold or reserve without its limit.
fn decode_open_order_limit(
    agg: &risk_scope_aggregate_thresholds_t,
) -> Result<Option<OpenOrderLimit>, risk_status_t> {
    let has_threshold = decode_bool(agg.has_protective_order_threshold)?;
    if !decode_bool(agg.has_open_order_limit)? {
        if has_threshold || agg.reserved_protective_slots != 0 {
            return Err(set_last_error_msg(
                RISK_STATUS_INVALID_INPUT,
                "protective order threshold and reserved slots need has_open_order_limit",
            ));
        }
        return Ok(None);
    }
    Ok(Some(OpenOrderLimit {
        limit: agg.open_order_limit,
        protective_threshold: has_threshold.then_some(agg.protective_order_threshold),
        reserved_slots: agg.reserved_protective_slots,
    }))
}

/// Decodes `risk_timed_price_t` into an optional [`TimedPrice`].
#[inline]
fn decode_timed_price(p: &risk_timed_price_t) -> Result<Option<TimedPrice>, risk_status_t> {
    Ok(decode_bool(p.is_present)?.then(|| TimedPrice {
        price_ticks: p.price_ticks.to_u128(),
        timestamp: TimestampNs(p.timestamp_ns),
    }))
}

/// Decodes `risk_reference_price_limits_t` into [`ReferencePriceLimits`].
fn decode_reference_price_limits(
    l: &risk_reference_price_limits_t,
) -> Result<ReferencePriceLimits, risk_status_t> {
    Ok(ReferencePriceLimits {
        oracle_band: PriceBand {
            adverse_bps: decode_bool(l.has_oracle_adverse_bps)?.then_some(l.oracle_adverse_bps),
            passive_bps: decode_bool(l.has_oracle_passive_bps)?.then_some(l.oracle_passive_bps),
        },
        mark_band: PriceBand {
            adverse_bps: decode_bool(l.has_mark_adverse_bps)?.then_some(l.mark_adverse_bps),
            passive_bps: decode_bool(l.has_mark_passive_bps)?.then_some(l.mark_passive_bps),
        },
        mark_oracle_band_bps: decode_bool(l.has_mark_oracle_band_bps)?
            .then_some(l.mark_oracle_band_bps),
        max_oracle_age_ns: decode_bool(l.has_max_oracle_age_ns)?.then_some(l.max_oracle_age_ns),
        max_mark_age_ns: decode_bool(l.has_max_mark_age_ns)?.then_some(l.max_mark_age_ns),
    })
}

/// Decodes `risk_reference_quote_t` into [`ReferenceQuote`].
#[inline]
pub(crate) fn decode_reference_quote(
    q: &risk_reference_quote_t,
) -> Result<ReferenceQuote, risk_status_t> {
    check_struct_size::<risk_reference_quote_t>(q.struct_size)?;
    let mark_ticks = if decode_bool(q.has_mark_ticks)? {
        Some(q.mark_ticks.to_u128())
    } else {
        None
    };
    let best_bid_ticks = if decode_bool(q.has_best_bid_ticks)? {
        Some(q.best_bid_ticks.to_u128())
    } else {
        None
    };
    let best_ask_ticks = if decode_bool(q.has_best_ask_ticks)? {
        Some(q.best_ask_ticks.to_u128())
    } else {
        None
    };
    Ok(ReferenceQuote {
        index_ticks: q.index_ticks.to_u128(),
        mark_ticks,
        best_bid_ticks,
        best_ask_ticks,
        timestamp: TimestampNs(q.timestamp_ns),
        oracle_price: decode_timed_price(&q.oracle_price)?,
        mark_price: decode_timed_price(&q.mark_price)?,
    })
}

/// Decodes `risk_scope_limits_t` into [`ScopeLimits`].
pub(crate) fn decode_scope_limits(l: &risk_scope_limits_t) -> Result<ScopeLimits, risk_status_t> {
    check_struct_size::<risk_scope_limits_t>(l.struct_size)?;
    let kill_switch = decode_kill_switch_mode(l.kill_switch)?;
    let max_order_qty = if decode_bool(l.has_max_order_qty)? {
        Some(l.max_order_qty)
    } else {
        None
    };
    let max_order_notional = if decode_bool(l.has_max_order_notional)? {
        Some(l.max_order_notional.to_u128())
    } else {
        None
    };
    let price_band_bps = if decode_bool(l.has_price_band_bps)? {
        Some(l.price_band_bps)
    } else {
        None
    };
    let max_md_age_ns = if decode_bool(l.has_max_md_age_ns)? {
        Some(l.max_md_age_ns)
    } else {
        None
    };
    let restricted = decode_bool(l.restricted)?;
    let otr = if decode_bool(l.has_otr)? {
        Some(OtrConfig {
            free_allowance: l.otr_free_allowance,
            max_ratio: l.otr_max_ratio,
            exempt_reduce_only: decode_bool(l.otr_exempt_reduce_only)?,
        })
    } else {
        let _ = decode_bool(l.otr_exempt_reduce_only)?;
        None
    };
    let agg = &l.aggregates;
    let aggregates = ScopeAggregateThresholds {
        max_open_orders: if decode_bool(agg.has_max_open_orders)? {
            Some(agg.max_open_orders)
        } else {
            None
        },
        max_position_abs: if decode_bool(agg.has_max_position_abs)? {
            Some(agg.max_position_abs.to_i128())
        } else {
            None
        },
        max_gross_notional: if decode_bool(agg.has_max_gross_notional)? {
            Some(agg.max_gross_notional.to_u128())
        } else {
            None
        },
        max_net_notional: if decode_bool(agg.has_max_net_notional)? {
            Some(agg.max_net_notional.to_u128())
        } else {
            None
        },
        max_leverage_bps: if decode_bool(agg.has_max_leverage_bps)? {
            Some(agg.max_leverage_bps)
        } else {
            None
        },
        open_order_limit: decode_open_order_limit(agg)?,
    };
    Ok(ScopeLimits {
        kill_switch,
        max_order_qty,
        max_order_notional,
        price_band_bps,
        max_md_age_ns,
        aggregates,
        otr,
        restricted,
        reference_prices: decode_reference_price_limits(&l.reference_prices)?,
        min_liquidation_distance_bps: if decode_bool(l.has_min_liquidation_distance_bps)? {
            Some(l.min_liquidation_distance_bps)
        } else {
            None
        },
    })
}

/// Decodes a C `risk_scope_exposure_t` slice element-by-element into `out` (reusing allocation).
///
/// Rejects duplicate `ScopeKey` entries with `RISK_STATUS_INVALID_INPUT`.
///
/// # Safety
/// Same safety preconditions as [`decode_slice`].
pub(crate) unsafe fn decode_scope_exposures_into(
    ptr: *const risk_scope_exposure_t,
    len: usize,
    out: &mut Vec<SnapshotScopeExposure>,
) -> Result<(), risk_status_t> {
    out.clear();
    // SAFETY: Caller guarantees `ptr` is valid for `len` elements when `len > 0`.
    let raw = unsafe { decode_slice(ptr, len)? };
    out.reserve(raw.len());
    for item in raw {
        let scope = decode_scope_key(item.scope)?;
        if out.iter().any(|existing| existing.scope == scope) {
            return Err(set_last_error_msg(
                RISK_STATUS_INVALID_INPUT,
                "duplicate scope key in scope_exposures",
            ));
        }
        let equity_quanta = if decode_bool(item.has_equity_quanta)? {
            Some(item.equity_quanta.to_i128())
        } else {
            None
        };
        out.push(SnapshotScopeExposure {
            scope,
            position_lots: item.position_lots,
            gross_notional: item.gross_notional.to_i128(),
            net_notional: item.net_notional.to_i128(),
            equity_quanta,
        });
    }
    Ok(())
}

/// Validated converted scope exposure entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SnapshotScopeExposure {
    pub scope: ScopeKey,
    pub position_lots: i64,
    pub gross_notional: i128,
    pub net_notional: i128,
    pub equity_quanta: Option<i128>,
}

/// [`ScopeExposureView`] adapter backed by a handle-owned converted scratch slice.
///
/// Fails closed with [`RiskError::HostView`] whenever a queried scope is absent from `entries`.
pub(crate) struct SnapshotScopeView<'a> {
    pub entries: &'a [SnapshotScopeExposure],
}

impl SnapshotScopeView<'_> {
    #[inline]
    fn find_entry(&self, scope: ScopeKey) -> Result<&SnapshotScopeExposure, RiskError> {
        self.entries
            .iter()
            .find(|e| e.scope == scope)
            .ok_or_else(|| RiskError::HostView(format!("missing scope exposure for {scope:?}")))
    }
}

impl ScopeExposureView for SnapshotScopeView<'_> {
    fn scope_position_lots(
        &self,
        scope: ScopeKey,
        _instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self.find_entry(scope)?.position_lots)
    }

    fn scope_gross_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(self.find_entry(scope)?.gross_notional)
    }

    fn scope_net_notional(&self, scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(self.find_entry(scope)?.net_notional)
    }

    fn scope_equity_quanta(&self, scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(self.find_entry(scope)?.equity_quanta)
    }
}

/// Maps all [`RejectReason`] variants exhaustively (no wildcard) to `risk_reject_reason_t`.
#[inline]
#[must_use]
pub(crate) const fn encode_reject_reason(reason: RejectReason) -> risk_reject_reason_t {
    match reason {
        RejectReason::ZeroQuantity => RISK_REJECT_ZERO_QUANTITY,
        RejectReason::KillSwitchHalted => RISK_REJECT_KILL_SWITCH_HALTED,
        RejectReason::ReduceOnlyRequired => RISK_REJECT_REDUCE_ONLY_REQUIRED,
        RejectReason::OrderQtyExceeded => RISK_REJECT_ORDER_QTY_EXCEEDED,
        RejectReason::PositionLimitExceeded => RISK_REJECT_POSITION_LIMIT_EXCEEDED,
        RejectReason::MaxOpenOrdersExceeded => RISK_REJECT_MAX_OPEN_ORDERS_EXCEEDED,
        RejectReason::ArithmeticOverflow => RISK_REJECT_ARITHMETIC_OVERFLOW,
        RejectReason::OrderNotionalExceeded => RISK_REJECT_ORDER_NOTIONAL_EXCEEDED,
        RejectReason::GrossNotionalExceeded => RISK_REJECT_GROSS_NOTIONAL_EXCEEDED,
        RejectReason::NetNotionalExceeded => RISK_REJECT_NET_NOTIONAL_EXCEEDED,
        RejectReason::LeverageExceeded => RISK_REJECT_LEVERAGE_EXCEEDED,
        RejectReason::RateLimitExceeded => RISK_REJECT_RATE_LIMIT_EXCEEDED,
        RejectReason::OtrLimitExceeded => RISK_REJECT_OTR_LIMIT_EXCEEDED,
        RejectReason::PriceBandExceeded => RISK_REJECT_PRICE_BAND_EXCEEDED,
        RejectReason::CircuitBreakerTripped => RISK_REJECT_CIRCUIT_BREAKER_TRIPPED,
        RejectReason::StaleMarketData => RISK_REJECT_STALE_MARKET_DATA,
        RejectReason::LookAheadMarketData => RISK_REJECT_LOOK_AHEAD_MARKET_DATA,
        RejectReason::ShortLocateInsufficient => RISK_REJECT_SHORT_LOCATE_INSUFFICIENT,
        RejectReason::InsufficientCollateral => RISK_REJECT_INSUFFICIENT_COLLATERAL,
        RejectReason::InsufficientCash => RISK_REJECT_INSUFFICIENT_CASH,
        RejectReason::GreeksLimitExceeded => RISK_REJECT_GREEKS_LIMIT_EXCEEDED,
        RejectReason::ConcentrationLimitExceeded => RISK_REJECT_CONCENTRATION_LIMIT_EXCEEDED,
        RejectReason::StressBudgetExceeded => RISK_REJECT_STRESS_BUDGET_EXCEEDED,
        RejectReason::FeeUncertified => RISK_REJECT_FEE_UNCERTIFIED,
        RejectReason::InvalidState => RISK_REJECT_INVALID_STATE,
        RejectReason::InstrumentRestricted => RISK_REJECT_INSTRUMENT_RESTRICTED,
        RejectReason::LeverageAboveMaximum => RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM,
        RejectReason::InstrumentPoolUnassigned => RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED,
        RejectReason::PoolValuationMissing => RISK_REJECT_POOL_VALUATION_MISSING,
        RejectReason::CollateralPoolMismatch => RISK_REJECT_COLLATERAL_POOL_MISMATCH,
        RejectReason::ActionQuotaExceeded => RISK_REJECT_ACTION_QUOTA_EXCEEDED,
        RejectReason::OpenOrderLimitExceeded => RISK_REJECT_OPEN_ORDER_LIMIT_EXCEEDED,
        RejectReason::ProtectiveOrderLimitExceeded => RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED,
        RejectReason::OraclePriceMissing => RISK_REJECT_ORACLE_PRICE_MISSING,
        RejectReason::MarkPriceMissing => RISK_REJECT_MARK_PRICE_MISSING,
        RejectReason::LookAheadOraclePrice => RISK_REJECT_LOOK_AHEAD_ORACLE_PRICE,
        RejectReason::LookAheadMarkPrice => RISK_REJECT_LOOK_AHEAD_MARK_PRICE,
        RejectReason::StaleOraclePrice => RISK_REJECT_STALE_ORACLE_PRICE,
        RejectReason::StaleMarkPrice => RISK_REJECT_STALE_MARK_PRICE,
        RejectReason::MarkOracleBandExceeded => RISK_REJECT_MARK_ORACLE_BAND_EXCEEDED,
        RejectReason::OracleBandExceeded => RISK_REJECT_ORACLE_BAND_EXCEEDED,
        RejectReason::MarkBandExceeded => RISK_REJECT_MARK_BAND_EXCEEDED,
        RejectReason::ReduceOnlySessionClosed => RISK_REJECT_REDUCE_ONLY_SESSION_CLOSED,
        RejectReason::ReduceOnlyVenueNotice => RISK_REJECT_REDUCE_ONLY_VENUE_NOTICE,
        RejectReason::ReduceOnlyRulesExpired => RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED,
        RejectReason::ReduceOnlyHostDefined => RISK_REJECT_REDUCE_ONLY_HOST_DEFINED,
        RejectReason::OpenInterestCapExceeded => RISK_REJECT_OPEN_INTEREST_CAP_EXCEEDED,
        RejectReason::OpenInterestDataUnavailable => RISK_REJECT_OPEN_INTEREST_DATA_UNAVAILABLE,
        RejectReason::OpenInterestDataFromFuture => RISK_REJECT_OPEN_INTEREST_DATA_FROM_FUTURE,
        RejectReason::MarginModeInUse => RISK_REJECT_MARGIN_MODE_IN_USE,
        RejectReason::MarginModeUnsupported => RISK_REJECT_MARGIN_MODE_UNSUPPORTED,
        RejectReason::IsolatedWithdrawalNotAllowed => RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED,
        RejectReason::IsolatedMarginInsufficient => RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT,
        RejectReason::LiquidationTooClose => RISK_REJECT_LIQUIDATION_TOO_CLOSE,
        RejectReason::LiquidationPriceUnknown => RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN,
        RejectReason::BeyondLiquidationPrice => RISK_REJECT_BEYOND_LIQUIDATION_PRICE,
        RejectReason::FundingRateExceeded => RISK_REJECT_FUNDING_RATE_EXCEEDED,
        RejectReason::FundingPaidExceeded => RISK_REJECT_FUNDING_PAID_EXCEEDED,
        RejectReason::StaleFundingRate => RISK_REJECT_STALE_FUNDING_RATE,
        RejectReason::LookAheadFundingRate => RISK_REJECT_LOOK_AHEAD_FUNDING_RATE,
    }
}

/// Writes a [`RiskVerdict`] into caller-owned `out_verdict`.
///
/// # Safety
/// `out_verdict` must be valid for writes when non-null.
pub(crate) unsafe fn write_verdict(
    out_verdict: *mut risk_verdict_t,
    verdict: RiskVerdict,
) -> Result<(), risk_status_t> {
    if out_verdict.is_null() {
        return Err(RISK_STATUS_NULL_POINTER);
    }
    if !(out_verdict as usize).is_multiple_of(core::mem::align_of::<risk_verdict_t>()) {
        return Err(crate::error::RISK_STATUS_INVALID_ALIGNMENT);
    }
    // SAFETY: Non-null and aligned; caller guarantees writable `risk_verdict_t`.
    let out = unsafe { &mut *out_verdict };
    if out.struct_size != core::mem::size_of::<risk_verdict_t>() as u32 {
        return Err(RISK_STATUS_INVALID_STRUCT_SIZE);
    }
    match verdict {
        RiskVerdict::Approved => {
            out.approved = 1;
            out._pad = [0; 3];
            out.reject_reason = RISK_REJECT_NONE;
        }
        RiskVerdict::Rejected(reason) => {
            out.approved = 0;
            out._pad = [0; 3];
            out.reject_reason = encode_reject_reason(reason);
        }
    }
    Ok(())
}

/// Returns a static NUL-terminated string name for `reason`.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn risk_reject_reason_str(reason: risk_reject_reason_t) -> *const core::ffi::c_char {
    let s: &'static [u8] = match reason {
        RISK_REJECT_NONE => b"NONE\0",
        RISK_REJECT_ZERO_QUANTITY => b"ZERO_QUANTITY\0",
        RISK_REJECT_KILL_SWITCH_HALTED => b"KILL_SWITCH_HALTED\0",
        RISK_REJECT_REDUCE_ONLY_REQUIRED => b"REDUCE_ONLY_REQUIRED\0",
        RISK_REJECT_ORDER_QTY_EXCEEDED => b"ORDER_QTY_EXCEEDED\0",
        RISK_REJECT_POSITION_LIMIT_EXCEEDED => b"POSITION_LIMIT_EXCEEDED\0",
        RISK_REJECT_MAX_OPEN_ORDERS_EXCEEDED => b"MAX_OPEN_ORDERS_EXCEEDED\0",
        RISK_REJECT_ARITHMETIC_OVERFLOW => b"ARITHMETIC_OVERFLOW\0",
        RISK_REJECT_ORDER_NOTIONAL_EXCEEDED => b"ORDER_NOTIONAL_EXCEEDED\0",
        RISK_REJECT_GROSS_NOTIONAL_EXCEEDED => b"GROSS_NOTIONAL_EXCEEDED\0",
        RISK_REJECT_NET_NOTIONAL_EXCEEDED => b"NET_NOTIONAL_EXCEEDED\0",
        RISK_REJECT_LEVERAGE_EXCEEDED => b"LEVERAGE_EXCEEDED\0",
        RISK_REJECT_RATE_LIMIT_EXCEEDED => b"RATE_LIMIT_EXCEEDED\0",
        RISK_REJECT_OTR_LIMIT_EXCEEDED => b"OTR_LIMIT_EXCEEDED\0",
        RISK_REJECT_PRICE_BAND_EXCEEDED => b"PRICE_BAND_EXCEEDED\0",
        RISK_REJECT_CIRCUIT_BREAKER_TRIPPED => b"CIRCUIT_BREAKER_TRIPPED\0",
        RISK_REJECT_STALE_MARKET_DATA => b"STALE_MARKET_DATA\0",
        RISK_REJECT_LOOK_AHEAD_MARKET_DATA => b"LOOK_AHEAD_MARKET_DATA\0",
        RISK_REJECT_SHORT_LOCATE_INSUFFICIENT => b"SHORT_LOCATE_INSUFFICIENT\0",
        RISK_REJECT_INSUFFICIENT_COLLATERAL => b"INSUFFICIENT_COLLATERAL\0",
        RISK_REJECT_INSUFFICIENT_CASH => b"INSUFFICIENT_CASH\0",
        RISK_REJECT_GREEKS_LIMIT_EXCEEDED => b"GREEKS_LIMIT_EXCEEDED\0",
        RISK_REJECT_CONCENTRATION_LIMIT_EXCEEDED => b"CONCENTRATION_LIMIT_EXCEEDED\0",
        RISK_REJECT_STRESS_BUDGET_EXCEEDED => b"STRESS_BUDGET_EXCEEDED\0",
        RISK_REJECT_FEE_UNCERTIFIED => b"FEE_UNCERTIFIED\0",
        RISK_REJECT_INVALID_STATE => b"INVALID_STATE\0",
        RISK_REJECT_INSTRUMENT_RESTRICTED => b"INSTRUMENT_RESTRICTED\0",
        RISK_REJECT_LEVERAGE_ABOVE_MAXIMUM => b"LEVERAGE_ABOVE_MAXIMUM\0",
        RISK_REJECT_INSTRUMENT_POOL_UNASSIGNED => b"INSTRUMENT_POOL_UNASSIGNED\0",
        RISK_REJECT_POOL_VALUATION_MISSING => b"POOL_VALUATION_MISSING\0",
        RISK_REJECT_COLLATERAL_POOL_MISMATCH => b"COLLATERAL_POOL_MISMATCH\0",
        RISK_REJECT_ACTION_QUOTA_EXCEEDED => b"ACTION_QUOTA_EXCEEDED\0",
        RISK_REJECT_OPEN_ORDER_LIMIT_EXCEEDED => b"OPEN_ORDER_LIMIT_EXCEEDED\0",
        RISK_REJECT_PROTECTIVE_ORDER_LIMIT_EXCEEDED => b"PROTECTIVE_ORDER_LIMIT_EXCEEDED\0",
        RISK_REJECT_ORACLE_PRICE_MISSING => b"ORACLE_PRICE_MISSING\0",
        RISK_REJECT_MARK_PRICE_MISSING => b"MARK_PRICE_MISSING\0",
        RISK_REJECT_LOOK_AHEAD_ORACLE_PRICE => b"LOOK_AHEAD_ORACLE_PRICE\0",
        RISK_REJECT_LOOK_AHEAD_MARK_PRICE => b"LOOK_AHEAD_MARK_PRICE\0",
        RISK_REJECT_STALE_ORACLE_PRICE => b"STALE_ORACLE_PRICE\0",
        RISK_REJECT_STALE_MARK_PRICE => b"STALE_MARK_PRICE\0",
        RISK_REJECT_MARK_ORACLE_BAND_EXCEEDED => b"MARK_ORACLE_BAND_EXCEEDED\0",
        RISK_REJECT_ORACLE_BAND_EXCEEDED => b"ORACLE_BAND_EXCEEDED\0",
        RISK_REJECT_MARK_BAND_EXCEEDED => b"MARK_BAND_EXCEEDED\0",
        RISK_REJECT_REDUCE_ONLY_SESSION_CLOSED => b"REDUCE_ONLY_SESSION_CLOSED\0",
        RISK_REJECT_REDUCE_ONLY_VENUE_NOTICE => b"REDUCE_ONLY_VENUE_NOTICE\0",
        RISK_REJECT_REDUCE_ONLY_RULES_EXPIRED => b"REDUCE_ONLY_RULES_EXPIRED\0",
        RISK_REJECT_REDUCE_ONLY_HOST_DEFINED => b"REDUCE_ONLY_HOST_DEFINED\0",
        RISK_REJECT_OPEN_INTEREST_CAP_EXCEEDED => b"OPEN_INTEREST_CAP_EXCEEDED\0",
        RISK_REJECT_OPEN_INTEREST_DATA_UNAVAILABLE => b"OPEN_INTEREST_DATA_UNAVAILABLE\0",
        RISK_REJECT_OPEN_INTEREST_DATA_FROM_FUTURE => b"OPEN_INTEREST_DATA_FROM_FUTURE\0",
        RISK_REJECT_MARGIN_MODE_IN_USE => b"MARGIN_MODE_IN_USE\0",
        RISK_REJECT_MARGIN_MODE_UNSUPPORTED => b"MARGIN_MODE_UNSUPPORTED\0",
        RISK_REJECT_ISOLATED_WITHDRAWAL_NOT_ALLOWED => b"ISOLATED_WITHDRAWAL_NOT_ALLOWED\0",
        RISK_REJECT_ISOLATED_MARGIN_INSUFFICIENT => b"ISOLATED_MARGIN_INSUFFICIENT\0",
        RISK_REJECT_LIQUIDATION_TOO_CLOSE => b"LIQUIDATION_TOO_CLOSE\0",
        RISK_REJECT_LIQUIDATION_PRICE_UNKNOWN => b"LIQUIDATION_PRICE_UNKNOWN\0",
        RISK_REJECT_BEYOND_LIQUIDATION_PRICE => b"BEYOND_LIQUIDATION_PRICE\0",
        RISK_REJECT_FUNDING_RATE_EXCEEDED => b"FUNDING_RATE_EXCEEDED\0",
        RISK_REJECT_FUNDING_PAID_EXCEEDED => b"FUNDING_PAID_EXCEEDED\0",
        RISK_REJECT_STALE_FUNDING_RATE => b"STALE_FUNDING_RATE\0",
        RISK_REJECT_LOOK_AHEAD_FUNDING_RATE => b"LOOK_AHEAD_FUNDING_RATE\0",
        _ => b"UNKNOWN\0",
    };
    s.as_ptr().cast()
}
