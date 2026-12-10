//! Deterministic, sans-I/O pre-trade and portfolio risk engine for exchanges
//! and trading systems.
//!
//! `risk-rs` forbids `unsafe` code, performs no I/O, reads no wall clocks, and
//! avoids floating-point arithmetic in its core evaluation path so identical
//! inputs produce identical risk verdicts across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::BTreeMap;

/// Maximum instrument ID stored in the O(1) dense lookup table.
const DENSE_LIMIT: usize = 4_096;

/// Trade direction of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    /// Buy order (increases signed position).
    Buy,
    /// Sell order (decreases signed position).
    Sell,
}

/// Operational risk state for a venue, account, or instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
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
pub struct OrderLimits {
    /// Maximum quantity allowed for a single order.
    pub max_order_qty: Option<u64>,
    /// Maximum absolute signed position allowed after the order fills.
    pub max_position_abs: Option<i128>,
    /// Maximum number of concurrent open orders allowed before submitting a new one.
    pub max_open_orders: Option<u32>,
}

/// Snapshot of an incoming order and current account exposure evaluated by [`PreTradeGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
}

/// Reason a pre-trade risk check rejected an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RejectReason {
    /// Order quantity must be positive.
    ZeroQuantity,
    /// Global or instrument kill switch is in `Halted` mode.
    KillSwitchHalted,
    /// Global or instrument kill switch is in `ReduceOnly` mode and the order increases or flips exposure.
    ReduceOnlyRequired,
    /// Order quantity exceeds `max_order_qty`.
    OrderQtyExceeded,
    /// Resulting position magnitude exceeds `max_position_abs`.
    PositionLimitExceeded,
    /// Open order count has reached or exceeded `max_open_orders`.
    MaxOpenOrdersExceeded,
    /// Checked position arithmetic overflowed `i128`.
    ArithmeticOverflow,
}

/// Outcome of evaluating an order against [`PreTradeGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// Combined per-instrument kill switch and limits for single-lookup hot-path evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct InstrumentState {
    mode: KillSwitchMode,
    limits: OrderLimits,
}

/// Deterministic, sans-I/O pre-trade risk gate.
///
/// Instrument configurations for IDs `< 4_096` are stored in a dense contiguous
/// table for `O(1)` single-lookup evaluation without heap allocation on
/// [`Self::evaluate`], while larger sparse IDs fall back to an ordered `BTreeMap`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreTradeGate {
    global_mode: KillSwitchMode,
    dense: Vec<InstrumentState>,
    sparse: BTreeMap<u64, InstrumentState>,
}

impl PreTradeGate {
    /// Creates a new [`PreTradeGate`] in [`KillSwitchMode::Active`] with no configured limits.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            global_mode: KillSwitchMode::Active,
            dense: Vec::new(),
            sparse: BTreeMap::new(),
        }
    }

    /// Sets the global kill-switch mode.
    pub fn set_global_mode(&mut self, mode: KillSwitchMode) {
        self.global_mode = mode;
    }

    /// Returns the current global kill-switch mode.
    #[must_use]
    pub const fn global_mode(&self) -> KillSwitchMode {
        self.global_mode
    }

    /// Sets the kill-switch mode for a specific instrument.
    pub fn set_instrument_mode(&mut self, instrument_id: u64, mode: KillSwitchMode) {
        self.state_mut(instrument_id).mode = mode;
    }

    /// Sets the pre-trade limits for a specific instrument.
    pub fn set_limits(&mut self, instrument_id: u64, limits: OrderLimits) {
        self.state_mut(instrument_id).limits = limits;
    }

    fn state_mut(&mut self, instrument_id: u64) -> &mut InstrumentState {
        if let Ok(idx) = usize::try_from(instrument_id) {
            if idx < DENSE_LIMIT {
                if idx >= self.dense.len() {
                    self.dense.resize(idx + 1, InstrumentState::default());
                }
                return &mut self.dense[idx];
            }
        }
        self.sparse.entry(instrument_id).or_default()
    }

    #[inline]
    fn state(&self, instrument_id: u64) -> Option<&InstrumentState> {
        if let Ok(idx) = usize::try_from(instrument_id) {
            if idx < DENSE_LIMIT {
                return self.dense.get(idx);
            }
        }
        self.sparse.get(&instrument_id)
    }

    /// Evaluates an incoming order against kill switches and instrument limits.
    #[inline]
    #[must_use]
    pub fn evaluate(&self, input: &OrderCheckInput) -> RiskVerdict {
        if input.qty == 0 {
            return RiskVerdict::Rejected(RejectReason::ZeroQuantity);
        }

        if self.global_mode == KillSwitchMode::Halted {
            return RiskVerdict::Rejected(RejectReason::KillSwitchHalted);
        }

        let inst_state = self.state(input.instrument_id);
        let instrument_mode = inst_state.map_or(KillSwitchMode::Active, |s| s.mode);
        let effective_mode = self.global_mode.stricter(instrument_mode);

        if effective_mode == KillSwitchMode::Halted {
            return RiskVerdict::Rejected(RejectReason::KillSwitchHalted);
        }

        let qty_i128 = i128::from(input.qty);
        let delta = match input.side {
            Side::Buy => qty_i128,
            Side::Sell => match qty_i128.checked_neg() {
                Some(neg) => neg,
                None => return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow),
            },
        };

        let Some(new_position) = input.current_position.checked_add(delta) else {
            return RiskVerdict::Rejected(RejectReason::ArithmeticOverflow);
        };

        if effective_mode == KillSwitchMode::ReduceOnly && !is_risk_reducing(input) {
            return RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired);
        }

        if let Some(state) = inst_state {
            let limits = &state.limits;
            if limits.max_order_qty.is_some_and(|max| input.qty > max) {
                return RiskVerdict::Rejected(RejectReason::OrderQtyExceeded);
            }
            if limits
                .max_open_orders
                .is_some_and(|max| input.open_orders >= max)
            {
                return RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded);
            }
            if limits
                .max_position_abs
                .is_some_and(|max| max < 0 || new_position.unsigned_abs() > max.unsigned_abs())
            {
                return RiskVerdict::Rejected(RejectReason::PositionLimitExceeded);
            }
        }

        RiskVerdict::Approved
    }
}

#[inline]
fn is_risk_reducing(input: &OrderCheckInput) -> bool {
    match input.side {
        Side::Sell => input.current_position > 0 && i128::from(input.qty) <= input.current_position,
        Side::Buy => {
            input.current_position < 0
                && u128::from(input.qty) <= input.current_position.unsigned_abs()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_input() -> OrderCheckInput {
        OrderCheckInput {
            instrument_id: 1,
            side: Side::Buy,
            qty: 10,
            current_position: 0,
            open_orders: 0,
        }
    }

    #[test]
    fn approves_valid_order_without_limits() {
        let gate = PreTradeGate::new();
        assert_eq!(gate.evaluate(&sample_input()), RiskVerdict::Approved);
        assert!(gate.evaluate(&sample_input()).is_approved());
    }

    #[test]
    fn rejects_zero_quantity() {
        let gate = PreTradeGate::new();
        let mut input = sample_input();
        input.qty = 0;
        assert_eq!(
            gate.evaluate(&input),
            RiskVerdict::Rejected(RejectReason::ZeroQuantity)
        );
    }

    #[test]
    fn global_and_instrument_kill_switch_halted() {
        let mut gate = PreTradeGate::new();
        gate.set_global_mode(KillSwitchMode::Halted);
        assert_eq!(
            gate.evaluate(&sample_input()),
            RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
        );

        gate.set_global_mode(KillSwitchMode::Active);
        gate.set_instrument_mode(1, KillSwitchMode::Halted);
        assert_eq!(
            gate.evaluate(&sample_input()),
            RiskVerdict::Rejected(RejectReason::KillSwitchHalted)
        );
    }

    #[test]
    fn reduce_only_allows_reducing_and_rejects_increasing_or_flipping() {
        let mut gate = PreTradeGate::new();
        gate.set_global_mode(KillSwitchMode::ReduceOnly);

        let increasing = OrderCheckInput {
            instrument_id: 1,
            side: Side::Buy,
            qty: 5,
            current_position: 10,
            open_orders: 0,
        };
        assert_eq!(
            gate.evaluate(&increasing),
            RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired)
        );

        let flipping = OrderCheckInput {
            instrument_id: 1,
            side: Side::Sell,
            qty: 15,
            current_position: 10,
            open_orders: 0,
        };
        assert_eq!(
            gate.evaluate(&flipping),
            RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired)
        );

        let reducing_long = OrderCheckInput {
            instrument_id: 1,
            side: Side::Sell,
            qty: 10,
            current_position: 10,
            open_orders: 0,
        };
        assert_eq!(gate.evaluate(&reducing_long), RiskVerdict::Approved);

        let reducing_short = OrderCheckInput {
            instrument_id: 1,
            side: Side::Buy,
            qty: 4,
            current_position: -10,
            open_orders: 0,
        };
        assert_eq!(gate.evaluate(&reducing_short), RiskVerdict::Approved);
    }

    #[test]
    fn enforces_order_qty_open_orders_and_position_limits() {
        let mut gate = PreTradeGate::new();
        gate.set_limits(
            1,
            OrderLimits {
                max_order_qty: Some(20),
                max_position_abs: Some(50),
                max_open_orders: Some(3),
            },
        );

        let too_large = OrderCheckInput {
            qty: 21,
            ..sample_input()
        };
        assert_eq!(
            gate.evaluate(&too_large),
            RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
        );

        let too_many_open = OrderCheckInput {
            open_orders: 3,
            ..sample_input()
        };
        assert_eq!(
            gate.evaluate(&too_many_open),
            RiskVerdict::Rejected(RejectReason::MaxOpenOrdersExceeded)
        );

        let exceeds_position = OrderCheckInput {
            side: Side::Sell,
            qty: 15,
            current_position: -40,
            ..sample_input()
        };
        assert_eq!(
            gate.evaluate(&exceeds_position),
            RiskVerdict::Rejected(RejectReason::PositionLimitExceeded)
        );

        let within_limits = OrderCheckInput {
            side: Side::Buy,
            qty: 10,
            current_position: 40,
            open_orders: 2,
            ..sample_input()
        };
        assert_eq!(gate.evaluate(&within_limits), RiskVerdict::Approved);
    }

    #[test]
    fn dense_and_sparse_instrument_ids_behave_identically() {
        let mut gate = PreTradeGate::new();
        let dense_id = 42_u64;
        let sparse_id = 1_000_000_u64;
        let limits = OrderLimits {
            max_order_qty: Some(15),
            max_position_abs: Some(30),
            max_open_orders: Some(2),
        };

        for id in [dense_id, sparse_id] {
            gate.set_limits(id, limits);
            assert_eq!(
                gate.evaluate(&OrderCheckInput {
                    instrument_id: id,
                    side: Side::Buy,
                    qty: 10,
                    current_position: 10,
                    open_orders: 1,
                }),
                RiskVerdict::Approved
            );
            assert_eq!(
                gate.evaluate(&OrderCheckInput {
                    instrument_id: id,
                    side: Side::Buy,
                    qty: 16,
                    current_position: 0,
                    open_orders: 0,
                }),
                RiskVerdict::Rejected(RejectReason::OrderQtyExceeded)
            );
            gate.set_instrument_mode(id, KillSwitchMode::ReduceOnly);
            assert_eq!(
                gate.evaluate(&OrderCheckInput {
                    instrument_id: id,
                    side: Side::Buy,
                    qty: 5,
                    current_position: 10,
                    open_orders: 0,
                }),
                RiskVerdict::Rejected(RejectReason::ReduceOnlyRequired)
            );
        }
    }

    #[test]
    fn rejects_checked_arithmetic_overflow() {
        let gate = PreTradeGate::new();
        let overflow_buy = OrderCheckInput {
            instrument_id: 1,
            side: Side::Buy,
            qty: 1,
            current_position: i128::MAX,
            open_orders: 0,
        };
        assert_eq!(
            gate.evaluate(&overflow_buy),
            RiskVerdict::Rejected(RejectReason::ArithmeticOverflow)
        );

        let overflow_sell = OrderCheckInput {
            instrument_id: 1,
            side: Side::Sell,
            qty: 1,
            current_position: i128::MIN,
            open_orders: 0,
        };
        assert_eq!(
            gate.evaluate(&overflow_sell),
            RiskVerdict::Rejected(RejectReason::ArithmeticOverflow)
        );
    }
}
