//! Deterministic short-locate / borrow availability tracker.

use std::collections::BTreeMap;

#[cfg(feature = "serde")]
use super::slot_map::map_as_vec;
use crate::types::{AccountId, AssetId, RejectReason};

/// Deterministic short-locate / borrow availability tracker (ADR 0004 §5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorrowTracker {
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    allocations: BTreeMap<(AccountId, AssetId), u64>,
}

impl BorrowTracker {
    /// Creates an empty borrow allocation tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            allocations: BTreeMap::new(),
        }
    }

    /// Sets located borrow capacity in integer units/lots for `(account, asset)`.
    pub fn set_allocated_borrow(&mut self, account: AccountId, asset: AssetId, qty: u64) {
        self.allocations.insert((account, asset), qty);
    }

    /// Returns current allocated borrow capacity for `(account, asset)`.
    #[must_use]
    pub fn allocated_borrow(&self, account: AccountId, asset: AssetId) -> u64 {
        self.allocations
            .get(&(account, asset))
            .copied()
            .unwrap_or(0)
    }

    /// Verifies that a short sell stays within allocated borrow including existing short
    /// exposure and resting short sell orders (`(-new_pos).max(0) + resting_short_sells <= borrow`).
    ///
    /// `resting_short_sells` counts only resting orders that were marked as short. They need
    /// borrow on their own, also while `new_pos` stays long or flat.
    ///
    /// # Errors
    /// Returns [`RejectReason::ShortLocateInsufficient`] or [`RejectReason::ArithmeticOverflow`].
    pub fn check_short_locate(
        &self,
        account: AccountId,
        asset: AssetId,
        current_position: i128,
        resting_short_sells: u64,
        sell_qty: u64,
    ) -> Result<(), RejectReason> {
        let borrow = u128::from(self.allocated_borrow(account, asset));
        let next_pos = current_position
            .checked_sub(i128::from(sell_qty))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let short_needed = next_pos
            .min(0)
            .unsigned_abs()
            .checked_add(u128::from(resting_short_sells))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if short_needed > borrow {
            return Err(RejectReason::ShortLocateInsufficient);
        }
        Ok(())
    }
}
