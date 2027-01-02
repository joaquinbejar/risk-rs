//! Open order limit that grows with traded volume and keeps room for protective orders.

use crate::types::{RejectReason, RiskError};

/// Host supplied schedule that turns traded volume into an open order limit.
///
/// The limit is `base` plus one order for each complete `volume_step` of traded volume, up to
/// `cap`. The crate holds no venue values and keeps no volume of its own: the host calls
/// [`OpenOrderSchedule::limit_at`] when its volume changes and stores the result in
/// [`OpenOrderLimit::limit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenOrderSchedule {
    /// Open orders allowed without any traded volume.
    pub base: u32,
    /// Traded volume (quote quanta) that earns one more open order (`>= 1`).
    pub volume_step: u128,
    /// Largest limit that volume can earn (`>= base`).
    pub cap: u32,
}

impl OpenOrderSchedule {
    /// Computes the open order limit for `traded_volume` (quote quanta), rounding incomplete
    /// steps down.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `volume_step == 0` or `cap < base`.
    pub const fn limit_at(&self, traded_volume: u128) -> Result<u32, RiskError> {
        if self.volume_step == 0 {
            return Err(RiskError::InvalidConfig(
                "open order volume_step must be positive",
            ));
        }
        if self.cap < self.base {
            return Err(RiskError::InvalidConfig(
                "open order cap must not be lower than base",
            ));
        }
        let room = self.cap - self.base;
        let earned = traded_volume / self.volume_step;
        // `room` is a `u32`, so the narrowing below is only reached with `earned < room`.
        if earned >= room as u128 {
            return Ok(self.cap);
        }
        #[allow(clippy::cast_possible_truncation)]
        let earned = earned as u32;
        Ok(self.base + earned)
    }
}

/// Open order limit of one scope, with a separate threshold for protective orders.
///
/// A protective order is one whose own flags say `reduce_only` or `trigger`
/// ([`NewOrderInput::is_protective`](crate::NewOrderInput::is_protective)). Every live order
/// counts, whatever its class, until it is released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OpenOrderLimit {
    /// Maximum number of concurrent open orders, usually from [`OpenOrderSchedule::limit_at`].
    pub limit: u32,
    /// Number of open orders from which protective orders are rejected.
    pub protective_threshold: Option<u32>,
    /// Slots kept free for protective orders (`0` turns this off).
    ///
    /// Ordinary orders stop at `min(limit, protective_threshold) - reserved_slots`, which gives
    /// up the capacity above the threshold.
    pub reserved_slots: u32,
}

impl OpenOrderLimit {
    /// Number of open orders from which ordinary orders are rejected.
    #[inline]
    #[must_use]
    pub const fn ordinary_limit(&self) -> u32 {
        if self.reserved_slots == 0 {
            return self.limit;
        }
        self.protective_limit().saturating_sub(self.reserved_slots)
    }

    /// Number of open orders from which protective orders are rejected.
    #[inline]
    #[must_use]
    pub const fn protective_limit(&self) -> u32 {
        match self.protective_threshold {
            Some(threshold) if threshold < self.limit => threshold,
            _ => self.limit,
        }
    }

    /// Checks whether one more order fits when `open_orders` are already open.
    ///
    /// # Errors
    /// Returns [`RejectReason::ProtectiveOrderLimitExceeded`] for a protective order that reaches
    /// a threshold lower than the limit, and [`RejectReason::OpenOrderLimitExceeded`] in every
    /// other case.
    #[inline]
    pub const fn check(&self, open_orders: u32, is_protective: bool) -> Result<(), RejectReason> {
        if is_protective {
            // The reason names the lower of both limits, so it does not depend on how far
            // the count is beyond it.
            return match self.protective_threshold {
                Some(threshold) if threshold < self.limit => {
                    if open_orders >= threshold {
                        Err(RejectReason::ProtectiveOrderLimitExceeded)
                    } else {
                        Ok(())
                    }
                }
                _ if open_orders >= self.limit => Err(RejectReason::OpenOrderLimitExceeded),
                _ => Ok(()),
            };
        }
        if open_orders >= self.ordinary_limit() {
            return Err(RejectReason::OpenOrderLimitExceeded);
        }
        Ok(())
    }
}
