//! Liquidation prices supplied by the host, and the state that they are asked for.

use super::oracle::RestingOrderExposure;
use crate::incremental::InstrumentLeverage;
use crate::types::{
    AccountId, CollateralPool, FeeTreatment, MarginBucket, PoolId, PositionEntry, RiskError,
};

/// Answer of a [`LiquidationPriceSource`]. A failure is the `Err` of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationPrice {
    /// Price of the target, in its ticks, at which the position is liquidated. Round it toward
    /// the mark, so that the position is never closer than reported.
    At(u128),
    /// No price of the target liquidates the position.
    NotLiquidatable,
    /// The host does not know the price now.
    Unknown,
}

/// State whose liquidation price is asked for: one bucket and one of its positions.
///
/// Every position is valued at its own mark. `collateral_quanta` is the equity at those marks, so
/// it includes the unrealized result, and `basis_quanta` is zero in every entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiquidationQuery<'a> {
    /// Target account.
    pub account: AccountId,
    /// What backs the positions: a pool in cross margin or one isolated position.
    pub bucket: MarginBucket,
    /// Pool of the bucket: it gives the asset and the quantum of every amount.
    pub pool: CollateralPool,
    /// Equity of the bucket in this state, in cash quanta. `order_cost_quanta` and, for an
    /// isolated position, the margin of the opened lots are already applied.
    pub collateral_quanta: i128,
    /// Losses against the mark and fees of the fills that this state assumes, already deducted.
    pub order_cost_quanta: i128,
    /// Fee treatment of the gate.
    pub fee_treatment: FeeTreatment,
    /// Positions of the bucket in this state, after the fills that it assumes.
    pub positions: &'a [PositionEntry],
    /// Index in `positions` of the position whose price is asked for. Only its price moves.
    pub target: usize,
    /// Orders and holds of the bucket, for reference. The fills that matter are already in
    /// `positions` and `collateral_quanta`: do not apply them again.
    pub resting_orders: &'a [RestingOrderExposure],
    /// Leverage chosen per instrument, sorted by `instrument_id`.
    pub leverages: &'a [InstrumentLeverage],
}

impl Default for LiquidationQuery<'_> {
    fn default() -> Self {
        Self {
            account: AccountId::default(),
            bucket: MarginBucket::Pool(PoolId::default()),
            pool: CollateralPool::default(),
            collateral_quanta: 0,
            order_cost_quanta: 0,
            fee_treatment: FeeTreatment::default(),
            positions: &[],
            target: 0,
            resting_orders: &[],
            leverages: &[],
        }
    }
}

impl LiquidationQuery<'_> {
    /// The position whose liquidation price is asked for.
    #[inline]
    #[must_use]
    pub fn target_position(&self) -> Option<&PositionEntry> {
        self.positions.get(self.target)
    }
}

/// Source of liquidation prices for `ScopeLimits::min_liquidation_distance_bps`.
///
/// The gate never computes a liquidation price. Its bound over partial fills holds for a source
/// that meets these conditions, which every margin rule that adds the maintenance of each
/// position satisfies:
///
/// - The target is liquidated when the collateral, plus its result at the price, is below the
///   maintenance margin and the closing fee.
/// - Maintenance and fee depend on the size of each position, not on its side, and their rate
///   does not go down with size. Together they grow slower than the notional.
///
/// A source with offsets between positions does not meet them: it has to answer for the worst
/// case of those offsets.
pub trait LiquidationPriceSource {
    /// Liquidation price of `query.target_position()` in the state of `query`.
    ///
    /// The gate treats an error like [`LiquidationPrice::Unknown`].
    ///
    /// # Errors
    /// Returns [`RiskError`] if the price cannot be computed.
    fn liquidation_price(
        &self,
        query: &LiquidationQuery<'_>,
    ) -> Result<LiquidationPrice, RiskError>;
}
