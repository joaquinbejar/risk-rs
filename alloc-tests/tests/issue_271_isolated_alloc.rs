//! Issue #271: the evaluation path with isolated positions allocates nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    InstrumentId, InstrumentKind, IsolatedFill, IsolatedMargin, LinearTierTable, MarginBucket,
    MarginMode, NewOrderInput, OrderId, OrderShape, PoolId, PositionEntry, RiskContext, RiskError,
    ScopeExposureView, ScopeKey, Side, StrategyId, TimestampNs, UnderlyingId, VenueId,
    ZeroFeeModel,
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
/// Instrument 1 is in cross mode; 2 and 3 are isolated and only 2 has a position.
const INSTRUMENTS: [u64; 3] = [1, 2, 3];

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
    fn position_lots(&self, _: AccountId, i: InstrumentId) -> Result<i64, RiskError> {
        Ok(if i.0 == 2 { 20 } else { 0 })
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(0)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&[])
    }
    fn isolated_margin(&self, _: AccountId, i: InstrumentId) -> Result<IsolatedMargin, RiskError> {
        if i.0 != 2 {
            return Ok(IsolatedMargin::default());
        }
        Ok(IsolatedMargin {
            collateral_quanta: 500,
            position: Some(PositionEntry {
                instrument_id: i,
                kind: InstrumentKind::LinearFutureOrPerp,
                position_lots: 20,
                basis_quanta: 2_000,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
            }),
        })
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

/// Reserve and rollback, then reserve, commit, resize, read the margins, fill and release.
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

    let mut seen = 0;
    gate.account_margins(
        ACCT,
        PoolId::DEFAULT,
        &Host,
        &ZeroFeeModel,
        None,
        &mut |_| {
            seen += 1;
        },
    )
    .unwrap();
    assert_eq!(seen, 2);
    let bucket = gate.margin_bucket(ACCT, InstrumentId(instrument)).unwrap();
    gate.bucket_margin(ACCT, bucket, &Host, &ZeroFeeModel, None)
        .unwrap();
    if instrument != 1 {
        assert_eq!(bucket, MarginBucket::Isolated(InstrumentId(instrument)));
        gate.settle_isolated_fill(
            ACCT,
            &IsolatedFill {
                instrument_id: InstrumentId(instrument),
                side: Side::Buy,
                qty_lots: 2,
                price_ticks: 110,
                mark_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                position_lots: 0,
                margin_quanta: 0,
                realized_pnl_quanta: 0,
                fee_quanta: 0,
            },
        )
        .unwrap();
    }
    if instrument == 2 {
        let amount = 100;
        gate.check_isolated_deposit(ACCT, InstrumentId(2), amount, &Host, &ZeroFeeModel, None)
            .unwrap();
        gate.check_isolated_withdrawal(
            ACCT,
            InstrumentId(2),
            amount,
            0,
            &Host,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    }
    gate.on_fill(OrderId(id), 2, 0, 0);
    gate.release(OrderId(id));
}

#[test]
fn isolated_admission_path_allocates_nothing() {
    let (mut gate, _cap) = AdmissionGate::new(
        AdmissionGateConfig::with_capacities(64),
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    for instrument in [2, 3] {
        gate.restore_margin_mode(ACCT, InstrumentId(instrument), MarginMode::Isolated)
            .unwrap();
    }
    for instrument in INSTRUMENTS {
        gate.pre_register(ACCT, &ctx(instrument).scope_chain());
        // The first use of each instrument compiles its rule.
        cycle(&mut gate, instrument, instrument);
    }

    let before = ALLOC_COUNT.load(Ordering::Relaxed);
    for i in 0..99 {
        cycle(&mut gate, INSTRUMENTS[i as usize % 3], 100 + i);
    }
    assert_eq!(ALLOC_COUNT.load(Ordering::Relaxed) - before, 0);
    assert_eq!(gate.isolated_reserved(ACCT, InstrumentId(2)), (0, 0));
}
