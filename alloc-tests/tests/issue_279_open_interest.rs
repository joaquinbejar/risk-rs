//! Zero-heap-allocation guard for the open interest limit of `AdmissionGate` (#279).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use risk_rs::prelude::*;

struct CountingAllocator;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

struct Flat;

impl AccountExposureView for Flat {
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
        Ok(0)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
}

impl ScopeExposureView for Flat {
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

#[test]
fn open_interest_limit_performs_zero_heap_allocations() {
    let instrument = InstrumentId(3);
    let account = AccountId(1);
    let ctx = RiskContext {
        venue: VenueId(1),
        account,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument,
    };
    let order = NewOrderInput {
        instrument_id: instrument,
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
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
    for source in [
        OpenInterestSource::ConservativeEstimate,
        OpenInterestSource::AccountCapacity,
    ] {
        let (mut gate, _) = AdmissionGate::new(
            AdmissionGateConfig::default(),
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        gate.pre_register(account, &ctx.scope_chain());
        gate.set_open_interest_limit(
            instrument,
            Some(OpenInterestConfig {
                unit: OpenInterestUnit::Notional,
                source,
                max_data_age_ns: 1_000,
            }),
        );
        let feed = |gate: &mut AdmissionGate, time: u64| {
            let timestamp = TimestampNs(time);
            let data = OpenInterestData {
                open_interest: 0,
                cap: 100_000,
                timestamp,
            };
            let capacity = AccountOpenInterestCapacity {
                available: 100_000,
                timestamp,
            };
            gate.update_open_interest(instrument, data).unwrap();
            gate.update_account_open_interest_capacity(account, instrument, capacity)
                .unwrap();
        };
        feed(&mut gate, 0);

        let start = ALLOCS.with(Cell::get);
        for n in 1..=500_u64 {
            let hold = gate
                .reserve(
                    &ctx,
                    &order,
                    &Flat,
                    &Flat,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(n),
                )
                .unwrap();
            gate.commit(hold, OrderId(n));
            gate.on_fill_at(OrderId(n), 1, 0, 0, TimestampNs(n));
            assert!(gate.open_interest_usage(instrument, None).is_some());
            gate.release(OrderId(n));
            if n % 40 == 0 {
                feed(&mut gate, n);
            }
        }
        assert_eq!(ALLOCS.with(Cell::get) - start, 0);
    }
}
