//! Issue #276: the oracle and mark price checks perform no heap allocation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::{
    PriceBand, ReferencePriceLimits, ReferenceQuote, RejectReason, Side, TimedPrice, TimestampNs,
    check_reference_prices,
};

struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn reference_price_checks_perform_zero_heap_allocations() {
    let limits = ReferencePriceLimits {
        oracle_band: PriceBand::two_sided(500),
        mark_band: PriceBand::two_sided(300),
        mark_oracle_band_bps: Some(400),
        max_oracle_age_ns: Some(100),
        max_mark_age_ns: Some(10),
    };
    let at = |price_ticks| {
        Some(TimedPrice {
            price_ticks,
            timestamp: TimestampNs(1_000),
        })
    };
    let quote = ReferenceQuote {
        oracle_price: at(10_000),
        mark_price: at(10_000),
        ..ReferenceQuote::default()
    };
    let now = TimestampNs(1_000);

    let start = ALLOCS.load(Ordering::SeqCst);
    let merged = limits.stricter(limits);
    let ok = check_reference_prices(Side::Buy, 10_000, Some(&quote), now, &merged, None);
    let far = check_reference_prices(Side::Sell, 1, Some(&quote), now, &merged, None);
    let end = ALLOCS.load(Ordering::SeqCst);

    assert_eq!(ok, Ok(()));
    assert_eq!(far, Err(RejectReason::OracleBandExceeded));
    assert_eq!(end, start, "expected 0 heap allocations");
}
