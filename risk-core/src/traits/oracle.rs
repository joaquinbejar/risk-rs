//! Authoritative margin oracle trait and query/result payloads.

use crate::incremental::InstrumentLeverage;
use crate::types::{
    AccountId, CollateralPool, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind,
    NewOrderInput, PositionEntry, RiskError, Side,
};

/// Resting order description passed into [`MarginOracle::evaluate_margin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RestingOrderExposure {
    /// Target instrument identifier.
    pub instrument_id: InstrumentId,
    /// Instrument kind.
    pub kind: InstrumentKind,
    /// Order side.
    pub side: Side,
    /// Remaining open lots (`> 0`).
    pub qty_lots: u64,
    /// Limit price in ticks.
    pub limit_price_ticks: u128,
    /// Mark price at query epoch in ticks.
    pub mark_price_ticks: u128,
    /// Underlying index price at query epoch in ticks.
    pub index_price_ticks: u128,
    /// Lot size (`>= 1`).
    pub lot_size: u128,
    /// Contract numerator (`>= 1`).
    pub contract_num: u128,
    /// Contract denominator (`>= 1`).
    pub contract_den: u128,
    /// Tick size (`>= 1`).
    pub tick_size: u128,
    /// Precomputed worst-case execution loss + fee in cash quanta (matching `FeeTreatment`).
    pub frag_loss_quanta: i128,
    /// Precomputed raw mark loss `max(0, d_o)` or signed `d_o` without resting fees (for `Adr0014`).
    pub raw_loss_quanta: i128,
    /// Cash reservation excluded from additive `dv_i` (to avoid double counting with `RES`).
    pub res_excluded: bool,
    /// Cash reservation amount in quanta (principal + fee for Spot buys).
    pub res_quanta: i128,
}

/// Query payload passed to [`MarginOracle::evaluate_margin`], for one `(account, pool)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MarginQuery<'a> {
    /// Target account.
    pub account: AccountId,
    /// Current collateral of the pool in cash quanta.
    pub collateral_quanta: i128,
    /// Active fee treatment mode.
    pub fee_treatment: FeeTreatment,
    /// Account's open positions.
    pub positions: &'a [PositionEntry],
    /// Resting orders committed on the account (including candidate order when evaluating).
    pub resting_orders: &'a [RestingOrderExposure],
    /// Optional candidate order under risk-reducing evaluation.
    pub candidate: Option<&'a NewOrderInput>,
    /// Leverage chosen per instrument, sorted by `instrument_id`; empty when every line follows
    /// the margin rule of the oracle. Look entries up with [`InstrumentLeverage::find`].
    pub leverages: &'a [InstrumentLeverage],
    /// Collateral pool that backs every position and order of the query.
    pub pool: CollateralPool,
}

/// Full-path margin requirement returned by [`MarginOracle::evaluate_margin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarginResult {
    /// Portfolio initial margin requirement across positions only (`B(P)` or `sum im(Q_i)`).
    pub initial_margin_positions_only: i128,
    /// Portfolio maintenance margin requirement.
    pub maintenance_margin: i128,
    /// Total margin + adverse order loss requirement under the oracle's `FillSubsetSemantics`.
    pub required_with_orders: i128,
}

/// Authoritative margin rule abstraction against which incremental caches are differentially
/// tested and to which out-of-domain queries fall back (ADR 0002, ADR 0003).
pub trait MarginOracle {
    /// Fill-subset semantics implemented by this oracle (must match `IncrementalAccountCache`).
    fn fill_subset_semantics(&self) -> FillSubsetSemantics;

    /// Evaluates full-precision margin requirements for `query`.
    ///
    /// The result must not include expected funding: the caller adds its own reserve.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid inputs, arithmetic overflow, or unsupported instruments.
    fn evaluate_margin(&self, query: &MarginQuery<'_>) -> Result<MarginResult, RiskError>;
}
