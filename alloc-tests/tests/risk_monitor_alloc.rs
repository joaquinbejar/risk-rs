//! Zero-heap-allocation guard for `RiskMonitor::*_into` with preallocated reject window.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::RISK_MONITOR_MAX_ACTIONS as FacadeMaxActions;
use risk_rs::prelude::*;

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
fn risk_monitor_into_trip_performs_zero_heap_allocations() {
    assert_eq!(RISK_MONITOR_MAX_ACTIONS, 3);
    assert_eq!(FacadeMaxActions, 3);

    let cfg = RiskMonitorConfig {
        scope: ScopeKey::Global,
        max_intraday_drawdown_quanta: Some(500),
        max_consecutive_losses: Some(3),
        reject_burst_limit: Some(8),
        reject_burst_window_ns: 1_000,
        deadman_timeout_ns: Some(10_000),
        loss_trip_mode: KillSwitchMode::ReduceOnly,
        cancel_increasing_on_loss_trip: true,
        ..RiskMonitorConfig::default()
    };

    let mut monitor = RiskMonitor::with_preallocated_reject_window(cfg, 10_000, TimestampNs(0), 8);
    let mut monitor_dd =
        RiskMonitor::with_preallocated_reject_window(cfg, 10_000, TimestampNs(0), 8);
    let mut out = [None; RISK_MONITOR_MAX_ACTIONS];

    let start = ALLOC_COUNT.load(Ordering::SeqCst);

    // Fill the reject window with 7 distinct timestamps (below limit=8), then slide past
    // two expired timestamps before tripping on the 8th active reject with 3 actions.
    for i in 1..=7_u64 {
        assert_eq!(monitor.on_reject_into(TimestampNs(i * 100), &mut out), 0);
    }
    // Expire ts=100 and ts=200 as window slides to 1_150 and 1_250.
    assert_eq!(monitor.on_reject_into(TimestampNs(1_150), &mut out), 0);
    assert_eq!(monitor.on_reject_into(TimestampNs(1_250), &mut out), 0);

    // 8th active reject inside (299, 1_299] trips Halted and emits all 3 actions.
    let n = monitor.on_reject_into(TimestampNs(1_299), &mut out);
    assert_eq!(n, 3);
    assert_eq!(
        out,
        [
            Some(RiskAction::SetKillSwitch {
                scope: ScopeKey::Global,
                mode: KillSwitchMode::Halted,
            }),
            Some(RiskAction::CancelAllResting {
                scope: ScopeKey::Global,
                filter: KillSwitchActionFilter::All,
            }),
            Some(RiskAction::EmitAlert {
                scope: ScopeKey::Global,
                code: "REJECT_BURST",
            }),
        ]
    );
    // Subsequent calls while already Halted emit 0 actions and allocate 0 bytes.
    assert_eq!(monitor.on_reject_into(TimestampNs(1_301), &mut out), 0);
    assert_eq!(monitor.on_equity_update_into(0, &mut out), 0);
    assert_eq!(monitor.on_trade_pnl_into(-100, &mut out), 0);
    assert_eq!(monitor.check_deadman_into(TimestampNs(50_000), &mut out), 0);

    // Exercise ReduceOnly drawdown trip followed by deadman Halted trip on second monitor.
    assert_eq!(monitor_dd.on_equity_update_into(9_400, &mut out), 3);
    assert_eq!(monitor_dd.current_mode(), KillSwitchMode::ReduceOnly);
    assert_eq!(
        monitor_dd.check_deadman_into(TimestampNs(20_000), &mut out),
        3
    );
    assert_eq!(monitor_dd.current_mode(), KillSwitchMode::Halted);

    let end = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(
        end, start,
        "expected 0 heap allocations on preallocated RiskMonitor *_into paths"
    );
}
