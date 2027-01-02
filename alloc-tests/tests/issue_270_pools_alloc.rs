//! Issue #270: the evaluation path with several collateral pools allocates nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig, AssetId,
    CollateralPool, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput, OrderId,
    OrderShape, PoolId, PoolValuation, PositionEntry, RiskContext, RiskError,
    ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, Side, StrategyId,
    TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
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

struct Host;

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
        Ok(0)
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
    fn pool_cash_quanta(&self, _: AccountId, _: PoolId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn pool_collateral_quanta(&self, _: AccountId, _: PoolId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn pool_open_positions(&self, _: AccountId, _: PoolId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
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

fn ctx(instrument: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: ACCT,
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(instrument),
    }
}

/// Reserve and rollback, then reserve, commit, resize, partial fill and release.
fn cycle(gate: &mut AdmissionGate, instrument: u64, id: u64) {
    let order = NewOrderInput {
        instrument_id: InstrumentId(instrument),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: 110,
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
    let shape = |qty_lots| OrderShape {
        side: Side::Buy,
        qty_lots,
        limit_price_ticks: 110,
        reduce_only: false,
        trigger: false,
    };
    for commit in [false, true] {
        let hold = gate
            .reserve(
                &ctx(instrument),
                &order,
                &Host,
                &Host,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        if commit {
            gate.commit(hold, OrderId(id));
        } else {
            gate.rollback(hold);
        }
    }
    let hold = gate
        .resize(
            &ctx(instrument),
            OrderId(id),
            &shape(10),
            &shape(12),
            &Host,
            &Host,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    gate.commit(hold, OrderId(id));
    gate.on_fill(OrderId(id), 2, 0, 0);
    gate.release(OrderId(id));
}

#[test]
fn pooled_admission_path_allocates_nothing() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let (mut gate, _cap) =
        AdmissionGate::new(AdmissionGateConfig::with_capacities(64), tiers.clone()).unwrap();
    gate.register_collateral_pool(
        CollateralPool {
            id: PoolId(7),
            asset: AssetId(9),
            cash_quantum: 1,
        },
        tiers,
    )
    .unwrap();
    gate.set_pool_valuation(
        PoolId(7),
        Some(PoolValuation {
            numerator: 3,
            denominator: 2,
        }),
    )
    .unwrap();
    gate.assign_instrument_pool(InstrumentId(1), PoolId::DEFAULT)
        .unwrap();
    gate.assign_instrument_pool(InstrumentId(2), PoolId(7))
        .unwrap();
    gate.hierarchy_mut()
        .set_scope_limits(
            ScopeKey::Account(ACCT),
            ScopeLimits {
                aggregates: ScopeAggregateThresholds {
                    max_gross_notional: Some(1_000_000),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    for instrument in [1, 2] {
        gate.pre_register(ACCT, &ctx(instrument).scope_chain());
        // The first use of each instrument compiles its rule.
        cycle(&mut gate, instrument, instrument);
    }

    let before = ALLOC_COUNT.load(Ordering::Relaxed);
    for i in 0..100 {
        cycle(&mut gate, 1 + i % 2, 100 + i);
    }
    assert_eq!(ALLOC_COUNT.load(Ordering::Relaxed) - before, 0);
    assert_eq!(gate.pool_reserved(ACCT, PoolId(7)), (0, 0));
}
