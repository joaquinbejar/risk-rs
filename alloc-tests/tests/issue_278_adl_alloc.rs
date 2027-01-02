//! Zero-heap-allocation guard for `AdlMonitor`, in Rust and through the C ABI.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use risk_ffi::*;
use risk_rs::{
    AccountId, AdlExposure, AdlFormula, AdlMonitor, AdlMonitorConfig, AdlThreshold, AdlThresholds,
    InstrumentId, InstrumentKind, PoolId, PositionEntry,
};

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

fn allocs() -> usize {
    THREAD_ALLOC_COUNT.with(Cell::get)
}

const POSITIONS: u64 = 16;

/// The index of a long from 100 to 200 is `4000 / account_value`.
fn long(instrument: u64, lots: i64, account_value: i128) -> AdlExposure {
    AdlExposure {
        account: AccountId(1),
        pool: PoolId::DEFAULT,
        position: PositionEntry {
            instrument_id: InstrumentId(instrument),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: lots,
            basis_quanta: 1_000,
            mark_price_ticks: 200,
            index_price_ticks: 200,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        },
        account_value_quanta: account_value,
    }
}

#[test]
fn adl_monitor_performs_zero_allocs() {
    let threshold = |n| AdlThreshold::new(n, 1).unwrap();
    let config = AdlMonitorConfig {
        formula: AdlFormula::MarkToEntry,
        thresholds: AdlThresholds::new(threshold(4), threshold(2)).unwrap(),
    };
    let original = AdlMonitor::new(config, POSITIONS as u32).unwrap();
    // A clone keeps the reserved memory.
    for mut monitor in [original.clone(), original] {
        let start = allocs();
        let mut alerts = 0;
        for _ in 0..50 {
            for (lots, account_value) in [(10, 1_000), (10, 1_333), (10, 0), (0, 1_000)] {
                // From the last to the first, so that every new alert moves the others.
                for instrument in (0..POSITIONS).rev() {
                    let exposure = long(instrument, lots, account_value);
                    let update = monitor.observe(&exposure).unwrap();
                    alerts += u64::from(update.alert.is_some());
                }
            }
        }
        assert_eq!(allocs(), start);
        assert_eq!(alerts, 50 * POSITIONS);
    }
}

#[test]
fn ffi_adl_monitor_performs_zero_allocs() {
    let config = risk_adl_monitor_config_t {
        struct_size: core::mem::size_of::<risk_adl_monitor_config_t>() as u32,
        formula: RISK_ADL_FORMULA_MARK_TO_ENTRY,
        thresholds: risk_adl_thresholds_t {
            raise_num: 4,
            raise_den: 1,
            clear_num: 2,
            clear_den: 1,
        },
        max_raised: 2,
        _pad: 0,
    };
    let mut monitor = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_adl_monitor_create(&config, &mut monitor) },
        RISK_STATUS_OK
    );
    let one = risk_u128_t::from_u128(1);
    let mut exposure = risk_adl_exposure_t {
        struct_size: core::mem::size_of::<risk_adl_exposure_t>() as u32,
        account_id: 1,
        position: risk_position_entry_t {
            instrument_id: 7,
            kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
            position_lots: 10,
            basis_quanta: risk_i128_t::from_i128(1_000),
            mark_price_ticks: risk_u128_t::from_u128(200),
            lot_size: one,
            contract_num: one,
            contract_den: one,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut update = risk_adl_update_t {
        struct_size: core::mem::size_of::<risk_adl_update_t>() as u32,
        ..Default::default()
    };
    let mut alerts = 0;
    let mut start = 0;
    for i in 0..200 {
        exposure.account_value_quanta = risk_i128_t::from_i128(1_000 * (1 + i % 2));
        assert_eq!(
            unsafe { risk_adl_monitor_observe(monitor, &exposure, core::ptr::null(), &mut update) },
            RISK_STATUS_OK
        );
        alerts += u32::from(update.alert);
        if i == 0 {
            // The first call prepares the thread-local error slot.
            start = allocs();
        }
    }
    assert_eq!(allocs(), start);
    assert_eq!(alerts, 100);
    unsafe { risk_adl_monitor_destroy(monitor) };
}
