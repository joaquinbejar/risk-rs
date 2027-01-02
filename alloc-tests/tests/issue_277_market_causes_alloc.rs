//! Zero-heap-allocation guard for reduce-only causes, rule expiry, and the exposure query (#277).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use risk_rs::prelude::*;

struct CountingAllocator;

thread_local! {
    static THREAD_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = THREAD_ALLOC_COUNT.try_with(|c| c.set(c.get().wrapping_add(1)));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = THREAD_ALLOC_COUNT.try_with(|c| c.set(c.get().wrapping_add(1)));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

struct Host;

impl AccountExposureView for Host {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(10)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
}

impl ScopeExposureView for Host {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(10)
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

#[test]
fn causes_expiry_and_exposure_query_do_not_allocate() {
    let market = InstrumentId(1_000_007);
    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: market,
    };
    let order = |side| NewOrderInput {
        instrument_id: market,
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: 2,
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
    let (mut gate, _) = AdmissionGate::new(
        AdmissionGateConfig::default(),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    gate.pre_register(AccountId(1), &ctx.scope_chain());
    gate.hierarchy_mut().reserve_market_states(8);
    let reserve = |gate: &mut AdmissionGate, side, now| {
        gate.reserve(
            &ctx,
            &order(side),
            &Host,
            &Host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(now),
        )
    };
    for (id, side) in [(1, Side::Buy), (2, Side::Sell)] {
        let hold = reserve(&mut gate, side, 0).unwrap();
        gate.commit(hold, OrderId(id));
    }
    let mut out = [ExposureAddingOrder {
        order_id: OrderId(0),
        account: AccountId(0),
        side: Side::Buy,
        remaining_lots: 0,
        pending_cancel: false,
    }; 4];

    let before = THREAD_ALLOC_COUNT.with(Cell::get);
    for round in 0..200_u64 {
        let h = gate.hierarchy_mut();
        h.set_reduce_only_cause(market, ReduceOnlyCause::SessionClosed)
            .unwrap();
        h.set_market_rules_expiry(market, Some(TimestampNs(round)));
        assert_eq!(
            h.reduce_only_causes(market, TimestampNs(round)).bits(),
            ReduceOnlyCause::SessionClosed.bit() | ReduceOnlyCause::RulesExpired.bit()
        );
        assert_eq!(
            reserve(&mut gate, Side::Buy, round).unwrap_err(),
            RejectReason::ReduceOnlySessionClosed
        );
        let hold = reserve(&mut gate, Side::Sell, round).unwrap();
        gate.rollback(hold);
        assert_eq!(
            gate.exposure_adding_orders_into(market, &Host, &mut out),
            Ok(1)
        );
        assert_eq!(out[0].order_id, OrderId(1));
        let h = gate.hierarchy_mut();
        h.clear_reduce_only_cause(market, ReduceOnlyCause::SessionClosed)
            .unwrap();
        h.set_market_rules_expiry(market, None);
    }
    assert_eq!(THREAD_ALLOC_COUNT.with(Cell::get), before);
}
