//! A chosen leverage is evaluated without heap allocations (#269).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::{
    AccountId, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
    InstrumentKind, Leverage, LinearTierTable, NewOrderInput, PositionEntry, Side, ZeroFeeModel,
};

struct CountingAllocator;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

fn position(inst: u64) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 10,
        basis_quanta: 0,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn candidate(inst: u64) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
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
    }
}

#[test]
fn margin_at_a_chosen_leverage_performs_zero_heap_allocations() {
    let leverage = Some(Leverage::new(5, 2).unwrap());
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let positions = [position(1), position(2)];
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        table.clone(),
    )
    .unwrap();
    cache.set_leverage(InstrumentId(1), leverage).unwrap();
    cache.rebuild(&positions, &[], 0);
    let orders = [candidate(1), candidate(2)];

    let start = ALLOC_COUNT.load(Ordering::SeqCst);
    let mut total = 0_i128;
    // Covers the single-word path and the 256-bit path.
    for mark in [1_500_000, 1 << 125] {
        let (im, mm) = table
            .margin_for_lots_at(leverage, 1, mark, 1, 1, 1_000_000_007)
            .unwrap();
        total += im / 4 + mm / 4;
    }
    for _ in 0..100 {
        for order in &orders {
            total += cache.evaluate_cached(0, order, &ZeroFeeModel).unwrap().2;
        }
        // Changing a leverage that exists reuses its entry.
        cache
            .set_leverage(InstrumentId(1), Some(Leverage::new(3, 1).unwrap()))
            .unwrap();
        cache.set_leverage(InstrumentId(1), leverage).unwrap();
    }
    let end = ALLOC_COUNT.load(Ordering::SeqCst);
    assert!(total > 0);
    assert_eq!(end, start);
}
