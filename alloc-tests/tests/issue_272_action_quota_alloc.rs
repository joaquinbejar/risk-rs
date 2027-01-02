//! Zero-heap-allocation guard for `ActionQuota`, in Rust and through the C ABI.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use risk_ffi::*;
use risk_rs::{
    ActionQuota, ActionQuotaConfig, ActionQuotaReport, QuotaAction, QuotaActionClass,
    ReportedCredit, TimestampNs,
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

#[test]
fn action_quota_performs_zero_allocs() {
    let config = ActionQuotaConfig {
        initial_allowance: 100,
        credit_actions: 1,
        credit_notional: 10,
        cancel_extra: 50,
        cancel_multiplier: 2,
        reserve: 10,
        report_lag_ns: 5,
        recovery_interval_ns: Some(1_000),
    };
    let start = allocs();
    let mut quota = ActionQuota::new(config, TimestampNs(0)).unwrap();
    let batch = [
        QuotaAction {
            class: QuotaActionClass::Ordinary,
            weight: 1,
        },
        QuotaAction {
            class: QuotaActionClass::Cancel,
            weight: 2,
        },
    ];
    let mut rejected = 0;
    for i in 1..=500_u64 {
        let now = TimestampNs(i);
        rejected += u32::from(!quota.try_consume(now, &batch).unwrap().is_approved());
        quota.record_fill(now, now, 3).unwrap();
        if i % 100 == 0 {
            quota
                .resync(
                    now,
                    &ActionQuotaReport {
                        timestamp: now,
                        used: 20,
                        credit: ReportedCredit::TradedNotional(u128::from(i)),
                    },
                )
                .unwrap();
        }
        let _ = quota.status();
    }
    assert_eq!(allocs(), start);
    assert!(rejected > 0, "both verdicts must be exercised");
}

#[test]
fn ffi_action_quota_performs_zero_allocs() {
    let config = risk_action_quota_config_t {
        struct_size: core::mem::size_of::<risk_action_quota_config_t>() as u32,
        cancel_multiplier: 2,
        initial_allowance: 100,
        credit_actions: 1,
        credit_notional: risk_u128_t::from_u128(10),
        cancel_extra: 50,
        ..Default::default()
    };
    let mut quota = core::ptr::null_mut();
    assert_eq!(
        unsafe { risk_action_quota_create(&config, 0, &mut quota) },
        RISK_STATUS_OK
    );
    let actions = [risk_quota_action_t {
        class_: RISK_QUOTA_CLASS_ORDINARY,
        _pad: 0,
        weight: 1,
    }];
    let mut verdict = risk_verdict_t {
        struct_size: core::mem::size_of::<risk_verdict_t>() as u32,
        ..Default::default()
    };
    let mut flag = 0_u8;
    // Warm up the thread-local error slot.
    assert_eq!(
        unsafe { risk_action_quota_check(quota, 0, actions.as_ptr(), 1, &mut verdict) },
        RISK_STATUS_OK
    );

    let start = allocs();
    for i in 1..=200_u64 {
        assert_eq!(
            unsafe { risk_action_quota_try_consume(quota, i, actions.as_ptr(), 1, &mut verdict) },
            RISK_STATUS_OK
        );
        assert_eq!(
            unsafe {
                risk_action_quota_record_fill(quota, i, i, risk_u128_t::from_u128(1), &mut flag)
            },
            RISK_STATUS_OK
        );
    }
    assert_eq!(allocs(), start);
    assert_eq!(verdict.approved, 0);
    assert_eq!(verdict.reject_reason, RISK_REJECT_ACTION_QUOTA_EXCEEDED);
    unsafe { risk_action_quota_destroy(quota) };
}
