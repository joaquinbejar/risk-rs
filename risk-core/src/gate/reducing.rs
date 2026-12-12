//! Per-instrument risk-reducing order checks.

use crate::types::{InstrumentKind, OrderCheckInput, Side};

/// Pure per-instrument risk-reducing check accounting for `resting_reducing` lots (including
/// `PendingCancel`, **I7**, ADR 0003 §1.4 & §3.2).
#[inline]
#[must_use]
pub fn is_risk_reducing_input(input: &OrderCheckInput) -> bool {
    let qty = u128::from(input.qty);
    let rest = u128::from(input.resting_reducing);
    let Some(total_red) = qty.checked_add(rest) else {
        return false;
    };
    match input.side {
        Side::Sell => {
            input.current_position > 0 && total_red <= input.current_position.unsigned_abs()
        }
        Side::Buy => {
            input.current_position < 0 && total_red <= input.current_position.unsigned_abs()
        }
    }
}

/// Checks the per-instrument reducing rule considering [`InstrumentKind`] (ADR 0003 §3.2):
/// Spot buys are **never** risk-reducing; option buys reduce only if `current_position < 0`.
#[inline]
#[must_use]
pub fn is_per_instrument_reducing(
    kind: InstrumentKind,
    side: Side,
    qty_lots: u64,
    current_position: i128,
    resting_reducing: u64,
) -> bool {
    if kind == InstrumentKind::Spot && side == Side::Buy {
        return false;
    }
    let Some(total_red) = u128::from(qty_lots).checked_add(u128::from(resting_reducing)) else {
        return false;
    };
    match side {
        Side::Sell => current_position > 0 && total_red <= current_position.unsigned_abs(),
        Side::Buy => current_position < 0 && total_red <= current_position.unsigned_abs(),
    }
}
