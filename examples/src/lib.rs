//! Shared deterministic host views, builders, and sample instruments for `risk-examples`.

use risk_rs::prelude::*;

/// Minimal deterministic host implementing [`AccountExposureView`] and [`ScopeExposureView`].
#[derive(Debug, Clone)]
pub struct DemoHost {
    pub cash: i128,
    pub collateral: i128,
    pub base_balance: i128,
    pub positions: Vec<PositionEntry>,
    pub scope_gross: i128,
    pub scope_net: i128,
}

impl DemoHost {
    #[must_use]
    pub fn new(collateral: i128, positions: Vec<PositionEntry>) -> Self {
        Self {
            cash: collateral,
            collateral,
            base_balance: 1_000_000,
            positions,
            scope_gross: 0,
            scope_net: 0,
        }
    }
}

impl AccountExposureView for DemoHost {
    fn cash_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.cash)
    }

    fn collateral_quanta(&self, _account: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }

    fn base_quanta(&self, _account: AccountId, _asset: u64) -> Result<i128, RiskError> {
        Ok(self.base_balance)
    }

    fn position_lots(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == instrument)
            .map_or(0, |p| p.position_lots))
    }

    fn basis_quanta(
        &self,
        _account: AccountId,
        instrument: InstrumentId,
    ) -> Result<i128, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == instrument)
            .map_or(0, |p| p.basis_quanta))
    }

    fn open_positions(&self, _account: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
    }
}

impl ScopeExposureView for DemoHost {
    fn scope_position_lots(
        &self,
        _scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Result<i64, RiskError> {
        Ok(self
            .positions
            .iter()
            .find(|p| p.instrument_id == instrument)
            .map_or(0, |p| p.position_lots))
    }

    fn scope_gross_notional(&self, _scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(self.scope_gross)
    }

    fn scope_net_notional(&self, _scope: ScopeKey) -> Result<i128, RiskError> {
        Ok(self.scope_net)
    }

    fn scope_equity_quanta(&self, _scope: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(self.collateral))
    }
}

/// Constructs a standard 6-level [`RiskContext`].
#[must_use]
pub const fn demo_context(account: u64, instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(10),
        underlying: UnderlyingId(100),
        instrument: InstrumentId(instrument),
    }
}

/// Constructs a standard perpetual futures [`NewOrderInput`].
#[must_use]
pub const fn perp_order(
    instrument_id: u64,
    side: Side,
    qty_lots: u64,
    limit_price_ticks: u128,
    mark_price_ticks: u128,
) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(instrument_id),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots,
        limit_price_ticks,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks,
        index_price_ticks: mark_price_ticks,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

/// Constructs a standard perpetual futures [`PositionEntry`].
#[must_use]
pub const fn perp_position(
    instrument_id: u64,
    position_lots: i64,
    mark_price_ticks: u128,
) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument_id),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots,
        basis_quanta: (position_lots as i128) * (mark_price_ticks as i128),
        mark_price_ticks,
        index_price_ticks: mark_price_ticks,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}
