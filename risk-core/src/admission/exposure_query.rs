//! Query of the resting orders that add exposure in one market.

use super::gate::AdmissionGate;
use crate::gate::is_per_instrument_reducing;
use crate::traits::AccountExposureView;
use crate::types::{AccountId, InstrumentId, OrderId, RiskError, Side};

/// Resting order that adds exposure, reported by
/// [`AdmissionGate::visit_exposure_adding_orders`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExposureAddingOrder {
    /// Order identifier.
    pub order_id: OrderId,
    /// Account that owns the order.
    pub account: AccountId,
    /// Order side.
    pub side: Side,
    /// Lots still open.
    pub remaining_lots: u64,
    /// `true` when a cancel was already sent and is not confirmed yet.
    pub pending_cancel: bool,
}

impl AdmissionGate {
    /// Visits the resting orders of `instrument`, in every account, that add exposure.
    ///
    /// The position of each account comes from `account_exposure`. Orders against the position are
    /// taken from the oldest to the newest, and each one is kept while the total kept does not
    /// exceed the position. Every other order is reported whole, also when only a part of it would
    /// cross zero. Once the reported orders are cancelled, the rest can only reduce.
    ///
    /// Orders with a cancel in flight count like the others, because they can still fill, and are
    /// marked with [`ExposureAddingOrder::pending_cancel`]. Holds that are not committed yet are
    /// not resting orders and are not reported.
    ///
    /// The query does not depend on the active causes, does not allocate and costs one pass over
    /// the account lines of the gate plus the orders of the market. The order of the visits is
    /// deterministic.
    ///
    /// # Errors
    /// Returns the error of `account_exposure`. Orders of other accounts may have been visited by
    /// then, so a failed query is not a complete list.
    pub fn visit_exposure_adding_orders(
        &self,
        instrument: InstrumentId,
        account_exposure: &dyn AccountExposureView,
        mut visit: impl FnMut(&ExposureAddingOrder),
    ) -> Result<(), RiskError> {
        for line in &self.acct_lines {
            if !line.active || line.instrument_id != instrument {
                continue;
            }
            // The list starts at the newest order: walk to its tail to begin with the oldest.
            let mut oldest = line.head_order_in_line;
            while let Some(slot) = oldest {
                match self.live_orders[slot].next_in_line {
                    Some(next) => oldest = Some(next),
                    None => break,
                }
            }
            if oldest.is_none() {
                continue;
            }

            let position = i128::from(account_exposure.position_lots(line.account, instrument)?);
            let mut kept_lots = 0_u64;
            let mut cursor = oldest;
            while let Some(slot) = cursor {
                let live = &self.live_orders[slot];
                cursor = live.prev_in_line;
                if !live.active || live.remaining_lots == 0 {
                    continue;
                }
                if is_per_instrument_reducing(
                    live.order.kind,
                    live.order.side,
                    live.remaining_lots,
                    position,
                    kept_lots,
                ) {
                    // Cannot overflow: the sum is at most the magnitude of an `i64` position.
                    kept_lots = kept_lots.saturating_add(live.remaining_lots);
                    continue;
                }
                visit(&ExposureAddingOrder {
                    order_id: live.order_id,
                    account: live.account,
                    side: live.order.side,
                    remaining_lots: live.remaining_lots,
                    pending_cancel: live.pending_cancel,
                });
            }
        }
        Ok(())
    }

    /// Writes the orders of [`AdmissionGate::visit_exposure_adding_orders`] to `out` and returns
    /// how many there are in total.
    ///
    /// When the total is larger than `out.len()`, only the first `out.len()` orders are written.
    ///
    /// # Errors
    /// Returns the error of `account_exposure`. The contents of `out` are then not a complete list.
    pub fn exposure_adding_orders_into(
        &self,
        instrument: InstrumentId,
        account_exposure: &dyn AccountExposureView,
        out: &mut [ExposureAddingOrder],
    ) -> Result<usize, RiskError> {
        let mut total = 0_usize;
        self.visit_exposure_adding_orders(instrument, account_exposure, |order| {
            if let Some(slot) = out.get_mut(total) {
                *slot = *order;
            }
            total += 1;
        })?;
        Ok(total)
    }
}
