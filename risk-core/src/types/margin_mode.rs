//! Margin mode of an instrument and figures of isolated positions.

use super::enums::Side;
use super::ids::InstrumentId;
use super::orders::PositionEntry;
use super::pool::PoolId;

/// How the position of one account on one instrument is backed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginMode {
    /// The position shares the collateral of its pool.
    #[default]
    Cross,
    /// The position has its own collateral, which can be added and withdrawn.
    Isolated,
    /// The position has its own collateral, which can be added but not withdrawn by hand.
    /// Reducing or closing the position still releases it.
    IsolatedNoWithdrawal,
}

impl MarginMode {
    /// Returns `true` for both isolated modes.
    #[inline]
    #[must_use]
    pub const fn is_isolated(self) -> bool {
        !matches!(self, Self::Cross)
    }

    /// Returns `true` when margin of the position can be withdrawn by hand.
    #[inline]
    #[must_use]
    pub const fn allows_withdrawal(self) -> bool {
        matches!(self, Self::Isolated)
    }
}

/// What backs the position and the orders of one account on one instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginBucket {
    /// The cross margin of a collateral pool.
    Pool(PoolId),
    /// The own collateral of the isolated position on this instrument.
    Isolated(InstrumentId),
}

/// Host figures of one isolated position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IsolatedMargin {
    /// Equity of the position: the margin assigned to it plus its unrealized profit and loss,
    /// in cash quanta of the pool of the instrument.
    pub collateral_quanta: i128,
    /// The open position, or `None` without one.
    pub position: Option<PositionEntry>,
}

impl IsolatedMargin {
    /// Signed position in lots, zero without a position.
    #[inline]
    #[must_use]
    pub fn position_lots(&self) -> i64 {
        self.position.map_or(0, |p| p.position_lots)
    }
}

/// A fill on an isolated instrument, with the host figures from just before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IsolatedFill {
    /// Instrument identifier.
    pub instrument_id: InstrumentId,
    /// Side of the fill.
    pub side: Side,
    /// Filled lots (`> 0`).
    pub qty_lots: u64,
    /// Fill price in ticks.
    pub price_ticks: u128,
    /// Mark price in ticks.
    pub mark_price_ticks: u128,
    /// Lot size (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Signed position in lots before the fill.
    pub position_lots: i64,
    /// Margin assigned to the position before the fill, without unrealized profit and loss.
    pub margin_quanta: i128,
    /// Profit or loss that the fill realizes. It must be zero when the fill closes nothing.
    pub realized_pnl_quanta: i128,
    /// Fee of the fill; negative for a rebate.
    pub fee_quanta: i128,
}

/// Transfers that a fill causes between an isolated position and its pool.
///
/// `margin before + from_pool + realized_pnl - fee + shortfall = margin_quanta + to_pool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IsolatedSettlement {
    /// Lots of the previous position that the fill closed.
    pub closed_lots: u64,
    /// Lots that the fill opened.
    pub opened_lots: u64,
    /// Amount that leaves the pool (`>= 0`).
    pub from_pool_quanta: i128,
    /// Amount that returns to the pool (`>= 0`).
    pub to_pool_quanta: i128,
    /// Margin assigned to the position after the fill, without unrealized profit and loss.
    pub margin_quanta: i128,
    /// Loss beyond the margin of a position that was closed in full (`>= 0`). It is never
    /// charged to the pool: the host decides who covers it.
    pub shortfall_quanta: i128,
}
