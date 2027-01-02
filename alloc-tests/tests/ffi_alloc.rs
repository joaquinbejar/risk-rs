//! Zero-heap-allocation guard for `risk-ffi` `extern "C"` hot paths
//! (`risk_pre_trade_gate_evaluate` and `risk_monitor_on_reject` real 3-action trip).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;

use risk_ffi::*;

struct CountingAllocator;

thread_local! {
    static THREAD_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

static MEASURE_LOCK: Mutex<()> = Mutex::new(());

#[inline]
fn current_thread_alloc_count() -> usize {
    THREAD_ALLOC_COUNT.with(Cell::get)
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

#[test]
fn ffi_pre_trade_evaluate_and_monitor_on_reject_trip_zero_allocs() {
    let mut pre: *mut risk_pre_trade_gate_t = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_pre_trade_gate_create(&mut pre) },
        RISK_STATUS_OK
    );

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

    let _measure_guard = MEASURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let start = current_thread_alloc_count();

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

    let end = current_thread_alloc_count();
    assert_eq!(
        end, start,
        "expected 0 heap allocations on FFI pre_trade_gate_evaluate and monitor_on_reject trip"
    );
    drop(_measure_guard);

    unsafe {
        risk_monitor_destroy(monitor);
        risk_pre_trade_gate_destroy(pre);
    }
}

#[test]
fn ffi_admission_reserve_commit_release_and_dense_scenario_zero_allocs() {
    let mut cfg = risk_admission_gate_config_t {
        struct_size: core::mem::size_of::<risk_admission_gate_config_t>() as u32,
        fill_subset_semantics: RISK_FILL_SUBSET_WORST_CASE,
        fee_treatment: RISK_FEE_TREATMENT_RESTING_FEES_INCLUDED,
        option_buyback_policy: RISK_OPTION_BUYBACK_COLLATERAL_DELTA,
        strict_cash_default_policy: RISK_STRICT_CASH_ALLOW_PRIVILEGED_ONLY,
        enable_privileged_cap: 0,
        has_logical_gate_id: 1,
        _pad: [0; 2],
        logical_gate_id: 42,
        cash_quantum: risk_u128_t::from_u128(1),
        accounts_capacity: 16,
        lines_capacity: 16,
        orders_capacity: 64,
        pending_holds_capacity: 16,
    };
    let _ = &mut cfg;
    let tier = risk_linear_tier_t {
        floor_notional: risk_u128_t::from_u128(0),
        im_bps: 1_000,
        mm_bps: 500,
    };
    let mut gate: *mut risk_admission_gate_t = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_admission_gate_create(&cfg, &tier, 1, &mut gate, core::ptr::null_mut()) },
        RISK_STATUS_OK
    );

    let ctx = risk_context_t {
        struct_size: core::mem::size_of::<risk_context_t>() as u32,
        _pad: 0,
        venue_id: 1,
        account_id: 7,
        strategy_id: 10,
        underlying_id: 100,
        instrument_id: 1,
    };
    assert_eq!(
        unsafe { risk_admission_gate_pre_register(gate, &ctx) },
        RISK_STATUS_OK
    );

    let acct_scope = risk_scope_key_t {
        kind: RISK_SCOPE_ACCOUNT,
        _pad: 0,
        id: 7,
    };
    let mut scope_lim = risk_scope_limits_t {
        struct_size: core::mem::size_of::<risk_scope_limits_t>() as u32,
        kill_switch: RISK_KILL_SWITCH_ACTIVE,
        ..Default::default()
    };
    scope_lim.aggregates.has_max_gross_notional = 1;
    scope_lim.aggregates.max_gross_notional = risk_u128_t::from_u128(1_000_000);
    scope_lim.aggregates.has_max_position_abs = 1;
    scope_lim.aggregates.max_position_abs = risk_i128_t::from_i128(1_000);
    assert_eq!(
        unsafe { risk_admission_gate_set_scope_limits(gate, acct_scope, &scope_lim) },
        RISK_STATUS_OK
    );

    let positions = [
        risk_position_entry_t {
            instrument_id: 1,
            kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
            _pad: 0,
            position_lots: 5,
            basis_quanta: risk_i128_t::from_i128(5_000),
            mark_price_ticks: risk_u128_t::from_u128(1_000),
            index_price_ticks: risk_u128_t::from_u128(1_000),
            lot_size: risk_u128_t::from_u128(1),
            contract_num: risk_u128_t::from_u128(1),
            contract_den: risk_u128_t::from_u128(1),
            tick_size: risk_u128_t::from_u128(1),
        },
        risk_position_entry_t {
            instrument_id: 2,
            kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
            _pad: 0,
            position_lots: -2,
            basis_quanta: risk_i128_t::from_i128(-2_000),
            mark_price_ticks: risk_u128_t::from_u128(1_000),
            index_price_ticks: risk_u128_t::from_u128(1_000),
            lot_size: risk_u128_t::from_u128(1),
            contract_num: risk_u128_t::from_u128(1),
            contract_den: risk_u128_t::from_u128(1),
            tick_size: risk_u128_t::from_u128(1),
        },
    ];
    let snap = risk_account_snapshot_t {
        struct_size: core::mem::size_of::<risk_account_snapshot_t>() as u32,
        has_positions_version: 0,
        _pad: [0; 3],
        positions_version: 0,
        cash_quanta: risk_i128_t::from_i128(100_000),
        collateral_quanta: risk_i128_t::from_i128(100_000),
        base_quanta: risk_i128_t::from_i128(0),
        positions: positions.as_ptr(),
        positions_len: positions.len(),
        pool_id: 0,
        isolated: std::ptr::null(),
        isolated_len: 0,
        liquidation_price: None,
        liquidation_user_data: std::ptr::null_mut(),
    };
    let scope_exps = [
        risk_scope_exposure_t {
            scope: acct_scope,
            position_lots: 5,
            gross_notional: risk_i128_t::from_i128(7_000),
            net_notional: risk_i128_t::from_i128(3_000),
            has_equity_quanta: 1,
            _pad: [0; 7],
            equity_quanta: risk_i128_t::from_i128(100_000),
        },
        risk_scope_exposure_t {
            scope: risk_scope_key_t {
                kind: RISK_SCOPE_GLOBAL,
                _pad: 0,
                id: 0,
            },
            position_lots: 5,
            gross_notional: risk_i128_t::from_i128(7_000),
            net_notional: risk_i128_t::from_i128(3_000),
            has_equity_quanta: 0,
            _pad: [0; 7],
            equity_quanta: risk_i128_t::default(),
        },
    ];
    let order = risk_new_order_input_t {
        struct_size: core::mem::size_of::<risk_new_order_input_t>() as u32,
        kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
        side: RISK_SIDE_BUY,
        is_cancel: 0,
        reduce_only: 0,
        trigger: 0,
        _pad: 0,
        instrument_id: 1,
        qty_lots: 10,
        limit_price_ticks: risk_u128_t::from_u128(1_000),
        lot_size: risk_u128_t::from_u128(1),
        contract_num: risk_u128_t::from_u128(1),
        contract_den: risk_u128_t::from_u128(1),
        mark_price_ticks: risk_u128_t::from_u128(1_000),
        index_price_ticks: risk_u128_t::from_u128(1_000),
        tick_size: risk_u128_t::from_u128(1),
    };
    let fee = risk_fee_model_config_t {
        struct_size: core::mem::size_of::<risk_fee_model_config_t>() as u32,
        kind: RISK_FEE_PROPORTIONAL,
        rate_bps: 10,
        cap_bps: 0,
        truncate_whole_order: 0,
        _pad: [0; 7],
        flat_per_fill_quanta: risk_u128_t::from_u128(0),
        lot_size: risk_u128_t::from_u128(1),
        contract_num: risk_u128_t::from_u128(1),
        contract_den: risk_u128_t::from_u128(1),
        cash_quantum: risk_u128_t::from_u128(1),
    };

    let mut hold_res = risk_hold_result_t {
        struct_size: core::mem::size_of::<risk_hold_result_t>() as u32,
        ..Default::default()
    };
    let mut outcome: risk_commit_outcome_t = RISK_COMMIT_COMMITTED;

    // Warm up non-empty snapshot conversion, core caches, hold table, and TLS.
    assert_eq!(
        unsafe {
            risk_admission_gate_reserve(
                gate,
                &ctx,
                &order,
                &snap,
                scope_exps.as_ptr(),
                scope_exps.len(),
                &fee,
                core::ptr::null(),
                100,
                &mut hold_res,
            )
        },
        RISK_STATUS_OK
    );
    assert_eq!(hold_res.approved, 1);
    assert_eq!(
        unsafe { risk_admission_gate_commit(gate, hold_res.hold_token, 1, &mut outcome) },
        RISK_STATUS_OK
    );
    assert_eq!(outcome, RISK_COMMIT_COMMITTED);
    assert_eq!(
        unsafe { risk_admission_gate_release(gate, 1) },
        RISK_STATUS_OK
    );

    // Warm up DenseScenarioCache as well.
    let grid = [-1000_i32, 0, 1000];
    let sc_cfg = risk_dense_scenario_config_t {
        struct_size: core::mem::size_of::<risk_dense_scenario_config_t>() as u32,
        cash_dp: 2,
        product_scale_k: 4,
        short_option_floor_bps: 500,
        linear_floor_bps: 200,
        fee_treatment: RISK_FEE_TREATMENT_ADR0014,
        num_scenarios: 3,
        grid_moves_bps: grid.as_ptr(),
        grid_moves_len: grid.len(),
    };
    let mut sc: *mut risk_dense_scenario_cache_t = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_dense_scenario_cache_create(&sc_cfg, &mut sc) },
        RISK_STATUS_OK
    );
    let leg = [
        risk_i128_t::from_i128(-5000),
        risk_i128_t::from_i128(0),
        risk_i128_t::from_i128(5000),
    ];
    let cand = [
        risk_i128_t::from_i128(1000),
        risk_i128_t::from_i128(500),
        risk_i128_t::from_i128(200),
    ];
    let mut b_out = risk_i128_t::default();
    assert_eq!(
        unsafe {
            risk_dense_scenario_cache_apply_leg_delta(sc, core::ptr::null(), 0, leg.as_ptr(), 3)
        },
        RISK_STATUS_OK
    );

    let _measure_guard = MEASURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let start = current_thread_alloc_count();

    for i in 2..=101_u64 {
        assert_eq!(
            unsafe {
                risk_admission_gate_reserve(
                    gate,
                    &ctx,
                    &order,
                    &snap,
                    scope_exps.as_ptr(),
                    scope_exps.len(),
                    &fee,
                    core::ptr::null(),
                    100 + i,
                    &mut hold_res,
                )
            },
            RISK_STATUS_OK
        );
        assert_eq!(hold_res.approved, 1);
        assert_eq!(
            unsafe { risk_admission_gate_commit(gate, hold_res.hold_token, i, &mut outcome) },
            RISK_STATUS_OK
        );
        assert_eq!(outcome, RISK_COMMIT_COMMITTED);
        assert_eq!(
            unsafe { risk_admission_gate_release(gate, i) },
            RISK_STATUS_OK
        );

        assert_eq!(
            unsafe {
                risk_dense_scenario_cache_evaluate_candidate_delta(
                    sc,
                    cand.as_ptr(),
                    3,
                    risk_i128_t::from_i128(500),
                    risk_i128_t::from_i128(100),
                    risk_i128_t::from_i128(50),
                    &mut b_out,
                )
            },
            RISK_STATUS_OK
        );
        assert_eq!(b_out.to_i128(), 5350);
    }

    let end = current_thread_alloc_count();
    assert_eq!(
        end, start,
        "expected 0 heap allocations on warmed FFI reserve/commit/release and DenseScenarioCache"
    );
    drop(_measure_guard);

    let mut active_holds = 99_usize;
    assert_eq!(
        unsafe { risk_admission_gate_active_holds(gate, &mut active_holds) },
        RISK_STATUS_OK
    );
    assert_eq!(active_holds, 0);

    unsafe {
        risk_dense_scenario_cache_destroy(sc);
        risk_admission_gate_destroy(gate);
    }
}
