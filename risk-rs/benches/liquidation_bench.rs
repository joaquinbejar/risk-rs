//! Cost of the minimum distance to liquidation: reserve and rollback without the limit and with it,
//! for an order that adds risk and for a reduction. The source of prices answers at once, so the
//! figures are those of the gate.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, LinearTierTable, LiquidationPrice, LiquidationPriceSource,
    LiquidationQuery, NewOrderInput, PositionEntry, RiskContext, RiskError, ScopeExposureView,
    ScopeKey, ScopeLimits, Side, StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

struct Host(Vec<PositionEntry>);

impl LiquidationPriceSource for Host {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        black_box(q);
        Ok(LiquidationPrice::At(50))
    }
}

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(20)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(2_000)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.0)
    }
    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        Some(self)
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(0)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

fn bench_liquidation_distance(c: &mut Criterion) {
    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    for count in [1_u64, 8, 32, 128] {
        let host = Host(
            (1..=count)
                .map(|id| PositionEntry {
                    instrument_id: InstrumentId(id),
                    kind: InstrumentKind::LinearFutureOrPerp,
                    position_lots: 20,
                    basis_quanta: 2_000,
                    mark_price_ticks: 100,
                    index_price_ticks: 100,
                    lot_size: 1,
                    contract_num: 1,
                    contract_den: 1,
                    tick_size: 1,
                })
                .collect(),
        );
        for (label, side, limit) in [
            ("off", Side::Buy, None),
            ("add", Side::Buy, Some(1_000)),
            ("reduce", Side::Sell, Some(1_000)),
        ] {
            let (mut gate, _cap) = AdmissionGate::new(
                AdmissionGateConfig::with_capacities(256),
                LinearTierTable::flat(1_000, 500, 1).unwrap(),
            )
            .unwrap();
            let limits = ScopeLimits {
                min_liquidation_distance_bps: limit,
                ..ScopeLimits::default()
            };
            gate.hierarchy_mut()
                .set_scope_limits(ScopeKey::Global, limits)
                .unwrap();
            let order = NewOrderInput {
                instrument_id: InstrumentId(1),
                kind: InstrumentKind::LinearFutureOrPerp,
                side,
                qty_lots: 5,
                limit_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                tick_size: 1,
                is_cancel: false,
                reduce_only: false,
                trigger: false,
            };
            c.bench_function(
                &format!("liquidation_distance_{label}_{count}_positions"),
                |b| {
                    b.iter(|| {
                        let hold = gate
                            .reserve(
                                &ctx,
                                black_box(&order),
                                &host,
                                &host,
                                &ZeroFeeModel,
                                None,
                                None,
                                TimestampNs(1),
                            )
                            .unwrap();
                        gate.rollback(hold);
                    });
                },
            );
        }
    }
}

criterion_group!(benches, bench_liquidation_distance);
criterion_main!(benches);
