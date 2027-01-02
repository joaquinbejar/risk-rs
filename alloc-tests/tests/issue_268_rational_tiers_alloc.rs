//! Exact rational tiers evaluate without heap allocations (#268).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::{Leverage, LinearTierTable, MarginRate, RationalMarginTier};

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

#[test]
fn rational_tier_evaluation_performs_zero_heap_allocations() {
    let half = MarginRate::new(1, 2).unwrap();
    let tiers = [(0, 25), (1_000_000, 15)]
        .into_iter()
        .map(|(floor, lev)| {
            RationalMarginTier::from_max_leverage(floor, Leverage::from_integer(lev).unwrap(), half)
                .unwrap()
        })
        .collect();
    let table = LinearTierTable::from_rational(tiers, 1).unwrap();

    let start = ALLOC_COUNT.load(Ordering::SeqCst);
    let mut total = 0_i128;
    // Covers the single-word path, the split path, and the 256-bit path.
    for (mark, den) in [(1_500_000, 1), (1 << 120, 1), (1 << 120, 1_000_000_007)] {
        let (im, mm) = table.margin_for_lots(3, mark, 1, 1, den).unwrap();
        total += im / 4 + mm / 4;
    }
    let end = ALLOC_COUNT.load(Ordering::SeqCst);
    assert!(total > 0);
    assert_eq!(end, start);
}
