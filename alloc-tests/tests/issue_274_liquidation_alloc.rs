//! Issue #274: the minimum distance to liquidation allocates nothing, in Rust and through C, and
//! asks for one price per position and state.

use core::ffi::c_void;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_ffi::*;
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, IsolatedMargin, LinearMarginTier, LinearTierTable,
    LiquidationPrice, LiquidationPriceSource, LiquidationQuery, MarginMode, NewOrderInput, OrderId,
    PositionEntry, RiskContext, RiskError, ScopeExposureView, ScopeKey, ScopeLimits, Side,
    StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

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

const ACCT: AccountId = AccountId(1);
/// Cross positions, in instruments 1 to 16. Instrument 20 is isolated.
const CROSS: u64 = 16;
const ISOLATED: u64 = 20;

fn position(instrument: u64) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 20,
        basis_quanta: 2_000,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

struct Host {
    positions: Vec<PositionEntry>,
    calls: Cell<usize>,
}

impl LiquidationPriceSource for Host {
    fn liquidation_price(&self, q: &LiquidationQuery<'_>) -> Result<LiquidationPrice, RiskError> {
        self.calls.set(self.calls.get() + 1);
        assert!(q.target_position().is_some());
        Ok(LiquidationPrice::At(50))
    }
}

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
        Ok(20)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(2_000)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.positions)
    }
    fn isolated_margin(&self, _: AccountId, i: InstrumentId) -> Result<IsolatedMargin, RiskError> {
        Ok(IsolatedMargin {
            collateral_quanta: 1_000,
            position: Some(position(i.0)),
        })
    }
    fn liquidation_prices(&self) -> Option<&dyn LiquidationPriceSource> {
        Some(self)
    }
}

impl ScopeExposureView for Host {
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
        Ok(Some(1_000_000))
    }
}

/// Reserves, commits and releases one order, and returns the calls to the source.
fn cycle(gate: &mut AdmissionGate, host: &Host, instrument: u64, side: Side, id: u64) -> usize {
    host.calls.set(0);
    let ctx = RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    };
    let order = NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: 5,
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
    let hold = gate
        .reserve(
            &ctx,
            &order,
            host,
            host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(hold, OrderId(id));
    gate.release(OrderId(id));
    host.calls.get()
}

fn rust_path() {
    let tier = |floor_notional, im_bps| LinearMarginTier {
        floor_notional,
        im_bps,
        mm_bps: 500,
    };
    let (mut gate, _cap) = AdmissionGate::new(
        AdmissionGateConfig::with_capacities(64),
        LinearTierTable::new(vec![tier(0, 1_000), tier(2_200, 2_000)], 1).unwrap(),
    )
    .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Global,
            ScopeLimits {
                min_liquidation_distance_bps: Some(1_000),
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    gate.restore_margin_mode(ACCT, InstrumentId(ISOLATED), MarginMode::Isolated)
        .unwrap();
    let host = Host {
        positions: (1..=CROSS).map(position).collect(),
        calls: Cell::new(0),
    };
    let cases = [
        (1, Side::Buy),
        (1, Side::Sell),
        (ISOLATED, Side::Buy),
        (ISOLATED, Side::Sell),
    ];
    for (id, (instrument, side)) in (1..).zip(cases) {
        cycle(&mut gate, &host, instrument, side, id);
    }

    let positions = host.positions.len();
    let before = ALLOC_COUNT.load(Ordering::Relaxed);
    for id in 10..60 {
        assert_eq!(cycle(&mut gate, &host, 1, Side::Buy, id), positions);
        assert_eq!(cycle(&mut gate, &host, 1, Side::Sell, id), 2 * positions);
        // The cross positions count because the order takes its margin from their pool.
        let isolated = cycle(&mut gate, &host, ISOLATED, Side::Buy, id);
        assert!(
            (positions + 2..=positions + 6).contains(&isolated),
            "{isolated}"
        );
        let isolated = cycle(&mut gate, &host, ISOLATED, Side::Sell, id);
        assert!((2..=4).contains(&isolated), "{isolated}");
    }
    assert_eq!(ALLOC_COUNT.load(Ordering::Relaxed) - before, 0);
}

unsafe extern "C" fn price_of_fifty(
    user_data: *mut c_void,
    query: *const risk_liquidation_query_t,
    out_price_ticks: *mut risk_u128_t,
) -> risk_liquidation_answer_t {
    unsafe {
        *user_data.cast::<usize>() += (*query).positions_len;
        *out_price_ticks = risk_u128_t::from_u128(50);
    }
    RISK_LIQUIDATION_AT_PRICE
}

fn c_path() {
    let cfg = risk_admission_gate_config_t {
        struct_size: size_of::<risk_admission_gate_config_t>() as u32,
        cash_quantum: risk_u128_t::from_u128(1),
        accounts_capacity: 4,
        lines_capacity: 4,
        orders_capacity: 4,
        pending_holds_capacity: 4,
        ..Default::default()
    };
    let tier = risk_linear_tier_t {
        floor_notional: risk_u128_t::from_u128(0),
        im_bps: 1_000,
        mm_bps: 500,
    };
    let limits = risk_scope_limits_t {
        struct_size: size_of::<risk_scope_limits_t>() as u32,
        min_liquidation_distance_bps: 1_000,
        has_min_liquidation_distance_bps: 1,
        ..Default::default()
    };
    let one = risk_u128_t::from_u128(1);
    let hundred = risk_u128_t::from_u128(100);
    let entries = [1, 2].map(|instrument_id| risk_position_entry_t {
        instrument_id,
        kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
        _pad: 0,
        position_lots: 20,
        basis_quanta: risk_i128_t::from_i128(2_000),
        mark_price_ticks: hundred,
        index_price_ticks: hundred,
        lot_size: one,
        contract_num: one,
        contract_den: one,
        tick_size: one,
    });
    let mut seen = 0_usize;
    let snap = risk_account_snapshot_t {
        struct_size: size_of::<risk_account_snapshot_t>() as u32,
        has_positions_version: 0,
        _pad: [0; 3],
        positions_version: 0,
        cash_quanta: risk_i128_t::from_i128(100_000),
        collateral_quanta: risk_i128_t::from_i128(100_000),
        base_quanta: risk_i128_t::from_i128(0),
        positions: entries.as_ptr(),
        positions_len: entries.len(),
        pool_id: 0,
        isolated: std::ptr::null(),
        isolated_len: 0,
        liquidation_price: Some(price_of_fifty),
        liquidation_user_data: (&raw mut seen).cast(),
    };
    let ctx = risk_context_t {
        struct_size: size_of::<risk_context_t>() as u32,
        account_id: 1,
        instrument_id: 1,
        ..Default::default()
    };
    let order = risk_new_order_input_t {
        struct_size: size_of::<risk_new_order_input_t>() as u32,
        kind: RISK_INSTRUMENT_LINEAR_FUTURE_OR_PERP,
        side: RISK_SIDE_BUY,
        instrument_id: 1,
        qty_lots: 10,
        limit_price_ticks: hundred,
        lot_size: one,
        contract_num: one,
        contract_den: one,
        mark_price_ticks: hundred,
        index_price_ticks: hundred,
        tick_size: one,
        ..Default::default()
    };
    let fee = risk_fee_model_config_t {
        struct_size: size_of::<risk_fee_model_config_t>() as u32,
        kind: RISK_FEE_ZERO,
        ..Default::default()
    };
    let mut result = risk_hold_result_t {
        struct_size: size_of::<risk_hold_result_t>() as u32,
        ..Default::default()
    };
    let mut gate: *mut risk_admission_gate_t = core::ptr::null_mut();
    unsafe {
        let status = risk_admission_gate_create(&cfg, &tier, 1, &mut gate, core::ptr::null_mut());
        assert_eq!(status, RISK_STATUS_OK);
        let global = risk_scope_key_t::default();
        let status = risk_admission_gate_set_scope_limits(gate, global, &limits);
        assert_eq!(status, RISK_STATUS_OK);
    }
    let mut reserve = || unsafe {
        let status = risk_admission_gate_reserve(
            gate,
            &ctx,
            &order,
            &snap,
            core::ptr::null(),
            0,
            &fee,
            core::ptr::null(),
            1,
            &mut result,
        );
        assert_eq!((status, result.approved), (RISK_STATUS_OK, 1));
        let status = risk_admission_gate_rollback(gate, result.hold_token);
        assert_eq!(status, RISK_STATUS_OK);
    };
    reserve();
    let before = ALLOC_COUNT.load(Ordering::Relaxed);
    for _ in 0..50 {
        reserve();
    }
    assert_eq!(ALLOC_COUNT.load(Ordering::Relaxed) - before, 0);
    unsafe { risk_admission_gate_destroy(gate) };
    // Two calls with two positions in each.
    assert_eq!(seen, 51 * 4);
}

// One test, so that no other thread allocates at the same time.
#[test]
fn liquidation_distance_allocates_nothing() {
    rust_path();
    c_path();
}
