//! Order, position, market-data quote, and hierarchical context snapshots.

use super::enums::{InstrumentKind, Side};
use super::ids::{
    AccountId, InstrumentId, ScopeKey, StrategyId, TimestampNs, UnderlyingId, VenueId,
};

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
    /// Reduce-only flag of the order (see [`NewOrderInput::reduce_only`]).
    #[cfg_attr(feature = "serde", serde(default))]
    pub reduce_only: bool,
    /// Trigger flag of the order (see [`NewOrderInput::trigger`]).
    #[cfg_attr(feature = "serde", serde(default))]
    pub trigger: bool,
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
    /// True if the order is sent to the venue with its reduce-only flag.
    ///
    /// Only `OpenOrderLimit` reads this flag. Kill switches and exposure limits keep inferring
    /// the reduction from the position.
    #[cfg_attr(feature = "serde", serde(default))]
    pub reduce_only: bool,
    /// True if the order is a trigger (stop or take profit) order.
    #[cfg_attr(feature = "serde", serde(default))]
    pub trigger: bool,
}

impl NewOrderInput {
    /// Returns `true` for reduce-only and trigger orders, by the flags of the order.
    #[inline]
    #[must_use]
    pub const fn is_protective(&self) -> bool {
        self.reduce_only || self.trigger
    }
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

/// Price that always travels with the time it was observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimedPrice {
    /// Price in ticks.
    pub price_ticks: u128,
    /// Time of the price in nanoseconds.
    pub timestamp: TimestampNs,
}

/// Freshness-tagged market data quote for price-band and staleness checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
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
    /// Timestamp in nanoseconds of the index, mark, bid, and ask fields above.
    pub timestamp: TimestampNs,
    /// Oracle price with its own timestamp, read by
    /// [`check_reference_prices`](crate::check_reference_prices) and by the funding reserve of
    /// [`AdmissionGate`](crate::AdmissionGate).
    #[cfg_attr(feature = "serde", serde(default))]
    pub oracle_price: Option<TimedPrice>,
    /// Mark price with its own timestamp, read only by
    /// [`check_reference_prices`](crate::check_reference_prices). It does not replace
    /// `mark_ticks`, which still sets margin and sell notional.
    #[cfg_attr(feature = "serde", serde(default))]
    pub mark_price: Option<TimedPrice>,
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
