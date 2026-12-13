//! Zero-heap-allocation guard for `risk-ffi` `extern "C"` hot paths
//! (`risk_pre_trade_gate_evaluate` and `risk_monitor_on_reject` real 3-action trip).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_ffi::*;

struct CountingAllocator;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[test]
fn ffi_pre_trade_evaluate_and_monitor_on_reject_trip_zero_allocs() {
    let mut pre: *mut risk_pre_trade_gate_t = core::ptr::null_mut();
    assert_eq!(unsafe { risk_pre_trade_gate_create(&mut pre) }, RISK_STATUS_OK);

    let limits = risk_order_limits_t {
        struct_size: core::mem::size_of::<risk_order_limits_t>() as u32,
        has_max_order_qty: 1,
        has_max_position_abs: 1,
        has_max_open_orders: 1,
        _pad: 0,
        max_order_qty: 100,
        max_position_abs: risk_i128_t::from_i128(500),
        max_open_orders: 10,
        _pad2: 0,
    };
    assert_eq!(
        unsafe { risk_pre_trade_gate_set_limits(pre, 1, &limits) },
        RISK_STATUS_OK
    );

    let input_ok = risk_order_check_input_t {
        struct_size: core::mem::size_of::<risk_order_check_input_t>() as u32,
        side: RISK_SIDE_BUY,
        instrument_id: 1,
        qty: 20,
        current_position: risk_i128_t::from_i128(10),
        open_orders: 1,
        _pad: 0,
        resting_reducing: 0,
    };
    let input_rej = risk_order_check_input_t {
        qty: 150,
        ..input_ok
    };
    let mut verdict = risk_verdict_t {
        struct_size: core::mem::size_of::<risk_verdict_t>() as u32,
        ..Default::default()
    };

    let mon_cfg = risk_monitor_config_t {
        struct_size: core::mem::size_of::<risk_monitor_config_t>() as u32,
        loss_trip_mode: RISK_KILL_SWITCH_REDUCE_ONLY,
        scope: risk_scope_key_t {
            kind: RISK_SCOPE_GLOBAL,
            _pad: 0,
            id: 0,
        },
        has_max_intraday_drawdown_quanta: 0,
        has_max_daily_loss_quanta: 0,
        has_max_consecutive_losses: 0,
        has_reject_burst_limit: 1,
        has_deadman_timeout_ns: 0,
        cancel_increasing_on_loss_trip: 1,
        _pad: [0; 2],
        max_consecutive_losses: 0,
        reject_burst_limit: 8,
        max_intraday_drawdown_quanta: risk_i128_t::default(),
        max_daily_loss_quanta: risk_i128_t::default(),
        reject_burst_window_ns: 1_000,
        deadman_timeout_ns: 0,
        prealloc_reject_window_runs: 8,
    };
    let mut monitor: *mut risk_monitor_t = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_monitor_create(&mon_cfg, risk_i128_t::from_i128(10_000), 0, &mut monitor) },
        RISK_STATUS_OK
    );
    let mut actions = risk_monitor_actions_t {
        struct_size: core::mem::size_of::<risk_monitor_actions_t>() as u32,
        ..Default::default()
    };

    // Warm up TLS access once so thread-local initialization (if any) precedes measurement.
    assert_eq!(
        unsafe { risk_pre_trade_gate_evaluate(pre, &input_ok, &mut verdict) },
        RISK_STATUS_OK
    );
    assert_eq!(verdict.approved, 1);

    let start = ALLOC_COUNT.load(Ordering::SeqCst);

    for _ in 0..100 {
        assert_eq!(
            unsafe { risk_pre_trade_gate_evaluate(pre, &input_ok, &mut verdict) },
            RISK_STATUS_OK
        );
        assert_eq!(verdict.approved, 1);

        assert_eq!(
            unsafe { risk_pre_trade_gate_evaluate(pre, &input_rej, &mut verdict) },
            RISK_STATUS_OK
        );
        assert_eq!(verdict.approved, 0);
        assert_eq!(verdict.reject_reason, RISK_REJECT_ORDER_QTY_EXCEEDED);
    }

    // Fill reject window across 7 distinct timestamps, expire 2, then trip 8th with 3 actions.
    for i in 1..=7_u64 {
        assert_eq!(
            unsafe { risk_monitor_on_reject(monitor, i * 100, &mut actions) },
            RISK_STATUS_OK
        );
        assert_eq!(actions.len, 0);
    }
    assert_eq!(
        unsafe { risk_monitor_on_reject(monitor, 1_150, &mut actions) },
        RISK_STATUS_OK
    );
    assert_eq!(actions.len, 0);
    assert_eq!(
        unsafe { risk_monitor_on_reject(monitor, 1_250, &mut actions) },
        RISK_STATUS_OK
    );
    assert_eq!(actions.len, 0);

    // 8th active reject triggers real 3-action trip!
    assert_eq!(
        unsafe { risk_monitor_on_reject(monitor, 1_299, &mut actions) },
        RISK_STATUS_OK
    );
    assert_eq!(actions.len, 3);
    assert_eq!(actions.actions[0].kind, RISK_ACTION_SET_KILL_SWITCH);
    assert_eq!(actions.actions[0].mode, RISK_KILL_SWITCH_HALTED);
    assert_eq!(actions.actions[1].kind, RISK_ACTION_CANCEL_ALL_RESTING);
    assert_eq!(actions.actions[1].filter, RISK_ACTION_FILTER_ALL);
    assert_eq!(actions.actions[2].kind, RISK_ACTION_EMIT_ALERT);
    assert_eq!(actions.actions[2].alert_code, RISK_ALERT_REJECT_BURST);

    // Subsequent call after already Halted performs 0 allocations.
    assert_eq!(
        unsafe { risk_monitor_on_reject(monitor, 1_301, &mut actions) },
        RISK_STATUS_OK
    );
    assert_eq!(actions.len, 0);

    let end = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(
        end, start,
        "expected 0 heap allocations on FFI pre_trade_gate_evaluate and monitor_on_reject trip"
    );

    unsafe {
        risk_monitor_destroy(monitor);
        risk_pre_trade_gate_destroy(pre);
    }
}
