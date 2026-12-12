//! Fast stateless single-level `PreTradeGate`.

use std::collections::BTreeMap;

use super::reducing::is_risk_reducing_input;
use crate::types::{KillSwitchMode, OrderCheckInput, OrderLimits, RejectReason, RiskVerdict, Side};

/// Maximum instrument ID stored in the O(1) dense lookup table.
const DENSE_LIMIT: usize = 4_096;

/// Combined per-instrument kill switch and limits for single-lookup hot-path evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct InstrumentState {
    mode: KillSwitchMode,
    limits: OrderLimits,
}

/// Deterministic, sans-I/O single-level pre-trade risk gate.
///
/// Instrument configurations for IDs `< 4_096` are stored in a dense contiguous
/// table for `O(1)` single-lookup evaluation without heap allocation on
/// [`Self::evaluate`], while larger sparse IDs fall back to an ordered `BTreeMap`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
        if let Ok(idx) = usize::try_from(instrument_id)
            && idx < DENSE_LIMIT
        {
            if idx >= self.dense.len() {
                self.dense.resize(idx + 1, InstrumentState::default());
            }
            return &mut self.dense[idx];
        }
        self.sparse.entry(instrument_id).or_default()
    }

    #[inline]
    fn state(&self, instrument_id: u64) -> Option<&InstrumentState> {
        if let Ok(idx) = usize::try_from(instrument_id)
            && idx < DENSE_LIMIT
        {
            return self.dense.get(idx);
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

        if effective_mode == KillSwitchMode::ReduceOnly && !is_risk_reducing_input(input) {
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
            if let Some(max) = limits.max_position_abs {
                let strictly_reducing = new_position.unsigned_abs()
                    < input.current_position.unsigned_abs()
                    && (new_position == 0
                        || new_position.signum() == input.current_position.signum());
                if max < 0
                    || (!strictly_reducing && new_position.unsigned_abs() > max.unsigned_abs())
                {
                    return RiskVerdict::Rejected(RejectReason::PositionLimitExceeded);
                }
            }
        }

        RiskVerdict::Approved
    }
}
