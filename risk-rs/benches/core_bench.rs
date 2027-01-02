//! Criterion microbenchmarks for `risk-rs` hot paths.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    CompiledScopeRule, DenseScenarioCache, DenseScenarioConfig, FeeModel, FeeTreatment,
    FillSubsetSemantics, HierarchicalGate, IncrementalAccountCache, InstrumentId, InstrumentKind,
    KillSwitchMode, LinearMarginTier, LinearTierTable, NewOrderInput, OrderCheckInput, OrderId,
    OrderLimits, PositionEntry, PreTradeGate, ProportionalFeeModel, RestingOrderExposure,
    RiskContext, RiskError, ScaledTokenBucket, ScopeAggregateThresholds, ScopeExposureView,
    ScopeKey, ScopeLimits, ScopeOrderLedger, SellFeeBound, Side, StrategyId, TimestampNs,
    UnderlyingId, VenueId, ZeroFeeModel, compute_order_risk_terms,
};

#[cfg(feature = "analytics")]
use risk_rs::analytics::{CovarianceMatrix, ledoit_wolf_scaled_identity, monte_carlo_var_es};

#[cfg(feature = "margin")]
use risk_rs::{MarginOracle, MarginQuery, MarginRsOracle};

#[cfg(feature = "decimal")]
use std::collections::BTreeMap;

#[cfg(feature = "decimal")]
use risk_rs::{
    Decimal, Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals,
    PortfolioGreeks, RhoPerRatePoint, StressEngine, StressPosition, StressScenario, ThetaPerDay,
    UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, Volga,
};

struct BenchHost {
    pos: Vec<PositionEntry>,
    collateral: i128,
}

impl BenchHost {
    fn new(pos: Vec<PositionEntry>, collateral: i128) -> Self {
        Self { pos, collateral }
    }
}

impl AccountExposureView for BenchHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(self.collateral)
    }
    fn position_lots(&self, _: AccountId, inst: InstrumentId) -> Result<i64, RiskError> {
        Ok(self
            .pos
            .iter()
            .find(|p| p.instrument_id == inst)
            .map_or(0, |p| p.position_lots))
    }
    fn basis_quanta(&self, _: AccountId, _: InstrumentId) -> Result<i128, RiskError> {
        Ok(1_000)
    }
    fn open_positions(&self, _: AccountId) -> Result<&[PositionEntry], RiskError> {
        Ok(&self.pos)
    }
}

impl ScopeExposureView for BenchHost {
    fn scope_position_lots(&self, _: ScopeKey, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(10)
    }
    fn scope_gross_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(1_000)
    }
    fn scope_net_notional(&self, _: ScopeKey) -> Result<i128, RiskError> {
        Ok(1_000)
    }
    fn scope_equity_quanta(&self, _: ScopeKey) -> Result<Option<i128>, RiskError> {
        Ok(Some(self.collateral))
    }
}

fn perp_pos(inst: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 1_000,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn perp_order(inst: u64, side: Side, qty: u64, px: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: px,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: px,
        index_price_ticks: px,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn resting_order(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> RestingOrderExposure {
    RestingOrderExposure {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: (qty as i128) * (limit as i128) / 10,
    }
}

fn bench_prop_fee() -> ProportionalFeeModel {
    ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    }
}

/// Custom forwarding `FeeModel` inheriting default `schedule_identity() -> None` (`#107`).
struct NoIdForwardingFeeModel(ProportionalFeeModel);

impl FeeModel for NoIdForwardingFeeModel {
    fn max_fee_order(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.0
            .max_fee_order(instrument, side, price_ticks, qty_lots, index_ticks)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.0
            .max_fee_per_lot_index_independent(instrument, side, price_ticks)
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.0
            .max_fee_per_lot_at_index(instrument, side, price_ticks, index_ticks)
    }

    fn sell_fee_bound(&self, instrument: InstrumentId) -> SellFeeBound {
        self.0.sell_fee_bound(instrument)
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        instrument: InstrumentId,
        side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        self.0.certified_max_loss_plus_fee_per_lot(
            instrument,
            side,
            limit_ticks,
            mark_ticks,
            index_ticks,
        )
    }
}

fn resting_order_with_fee(
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> RestingOrderExposure {
    let (fl, rl, res, _, _) = compute_order_risk_terms(
        InstrumentId(inst),
        InstrumentKind::LinearFutureOrPerp,
        side,
        qty,
        limit,
        mark,
        mark,
        1,
        1,
        1,
        1,
        fee_treatment,
        fee_model,
    )
    .unwrap();
    RestingOrderExposure {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: fl,
        raw_loss_quanta: rl,
        res_excluded: false,
        res_quanta: res,
    }
}

fn build_cache_pr_distinct(
    p: usize,
    r: usize,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> (Vec<PositionEntry>, Vec<RestingOrderExposure>) {
    let positions: Vec<PositionEntry> = (0..p as u64).map(|id| perp_pos(id, 10, 100)).collect();
    let resting: Vec<RestingOrderExposure> = (0..r)
        .map(|k| {
            let inst = (k % p) as u64;
            let limit = 100 + ((k / p) as u128);
            resting_order_with_fee(inst, Side::Buy, 5, limit, 100, fee_treatment, fee_model)
        })
        .collect();
    (positions, resting)
}

fn setup_admission_pr(
    p: usize,
    r: usize,
    tiers: &LinearTierTable,
    init_ver: Option<u64>,
) -> (AdmissionGate, BenchHost, BenchHost) {
    let mut adm = AdmissionGate::new(AdmissionGateConfig::with_capacities(r + 512), tiers.clone())
        .unwrap()
        .0;
    let insts: Vec<InstrumentId> = (1..=p as u64).map(InstrumentId).collect();
    adm.pre_register_instruments(AccountId(1), &insts);
    for inst in 1..=p as u64 {
        adm.pre_register(AccountId(1), &make_ctx(1, inst).scope_chain());
    }
    adm.pre_register(AccountId(2), &make_ctx(2, 9_000_000).scope_chain());
    let host_a = BenchHost::new(
        (1..=p as u64).map(|id| perp_pos(id, 10, 100)).collect(),
        1_000_000_000_000,
    );
    let host_b = BenchHost::new(Vec::new(), 1_000_000_000_000);
    for k in 0..r as u64 {
        let inst = (k % (p as u64)) + 1;
        let o = perp_order(inst, Side::Buy, 5, 100);
        let c_inst = make_ctx(1, inst);
        let h = match init_ver {
            Some(ver) => adm
                .reserve_with_positions_version(
                    &c_inst,
                    &o,
                    &host_a,
                    &host_a,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                    ver,
                )
                .unwrap(),
            None => adm
                .reserve(
                    &c_inst,
                    &o,
                    &host_a,
                    &host_a,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap(),
        };
        adm.commit(h, OrderId(1_000_000 + k));
    }
    (adm, host_a, host_b)
}

fn make_ctx(account: u64, inst: u64) -> RiskContext {
    RiskContext {
        venue: VenueId(1),
        account: AccountId(account),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(inst),
    }
}

fn build_gate(base_id: u64, count: u64) -> PreTradeGate {
    let mut gate = PreTradeGate::new();
    let limits = OrderLimits {
        max_order_qty: Some(1_000),
        max_position_abs: Some(50_000),
        max_open_orders: Some(64),
    };
    for offset in 0..count {
        gate.set_limits(base_id + offset, limits);
    }
    gate
}

fn build_realistic_hierarchy() -> (HierarchicalGate, ScopeOrderLedger) {
    let lim = ScopeLimits {
        max_order_qty: Some(1_000),
        max_order_notional: Some(10_u128.pow(12)),
        aggregates: ScopeAggregateThresholds {
            max_open_orders: Some(1_000_000),
            max_position_abs: Some(1_000_000),
            max_gross_notional: Some(10_u128.pow(15)),
            max_net_notional: Some(10_u128.pow(15)),
            max_leverage_bps: None,
            open_order_limit: None,
        },
        ..ScopeLimits::default()
    };
    let mut h_gate = HierarchicalGate::new();
    let mut ledger = ScopeOrderLedger::new();
    h_gate.set_scope_limits(ScopeKey::Global, lim).unwrap();
    h_gate
        .set_scope_limits(ScopeKey::Venue(VenueId(1)), lim)
        .unwrap();
    ledger.register_scope(ScopeKey::Global);
    ledger.register_scope(ScopeKey::Venue(VenueId(1)));
    for a in 0..100_000_u64 {
        let k = ScopeKey::Account(AccountId(a));
        h_gate.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for s in 0..10_000_u64 {
        let k = ScopeKey::Strategy(StrategyId(s));
        h_gate.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for u in 0..1_000_u64 {
        let k = ScopeKey::Underlying(UnderlyingId(u));
        h_gate.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    for i in 0..10_000_u64 {
        let k = ScopeKey::Instrument(InstrumentId(1_000_000 + i));
        h_gate.set_scope_limits(k, lim).unwrap();
        ledger.register_scope(k);
    }
    (h_gate, ledger)
}

fn bench_evaluate_approve_dense_1024(c: &mut Criterion) {
    let gate = build_gate(0, 1_024);
    let mut idx = 0_u64;
    c.bench_function("evaluate_approve_dense_1024", |b| {
        b.iter(|| {
            idx = (idx + 1) & 1_023;
            let input = OrderCheckInput {
                instrument_id: idx,
                side: Side::Buy,
                qty: 25,
                current_position: 500,
                open_orders: 4,
                resting_reducing: 0,
            };
            black_box(black_box(&gate).evaluate(black_box(&input)))
        });
    });
}

fn bench_evaluate_approve_sparse_1024(c: &mut Criterion) {
    let base = 1_000_000_u64;
    let gate = build_gate(base, 1_024);
    let mut idx = 0_u64;
    c.bench_function("evaluate_approve_sparse_1024", |b| {
        b.iter(|| {
            idx = (idx + 1) & 1_023;
            let input = OrderCheckInput {
                instrument_id: base + idx,
                side: Side::Buy,
                qty: 25,
                current_position: 500,
                open_orders: 4,
                resting_reducing: 0,
            };
            black_box(black_box(&gate).evaluate(black_box(&input)))
        });
    });
}

fn bench_evaluate_reject_position_limit(c: &mut Criterion) {
    let gate = build_gate(0, 64);
    let input = OrderCheckInput {
        instrument_id: 7,
        side: Side::Buy,
        qty: 500,
        current_position: 49_800,
        open_orders: 2,
        resting_reducing: 0,
    };
    c.bench_function("evaluate_reject_position_limit", |b| {
        b.iter(|| black_box(black_box(&gate).evaluate(black_box(&input))));
    });
}

fn bench_evaluate_reduce_only(c: &mut Criterion) {
    let mut gate = build_gate(0, 64);
    gate.set_global_mode(KillSwitchMode::ReduceOnly);
    let reducing = OrderCheckInput {
        instrument_id: 7,
        side: Side::Sell,
        qty: 100,
        current_position: 500,
        open_orders: 2,
        resting_reducing: 0,
    };
    let increasing = OrderCheckInput {
        instrument_id: 7,
        side: Side::Buy,
        qty: 100,
        current_position: 500,
        open_orders: 2,
        resting_reducing: 0,
    };
    let mut toggle = false;
    c.bench_function("evaluate_reduce_only", |b| {
        b.iter(|| {
            toggle = !toggle;
            let input = if toggle { &reducing } else { &increasing };
            black_box(black_box(&gate).evaluate(black_box(input)))
        });
    });
}

fn bench_evaluate_kill_switch_halted(c: &mut Criterion) {
    let mut gate = build_gate(0, 64);
    gate.set_global_mode(KillSwitchMode::Halted);
    let input = OrderCheckInput {
        instrument_id: 7,
        side: Side::Buy,
        qty: 25,
        current_position: 500,
        open_orders: 4,
        resting_reducing: 0,
    };
    c.bench_function("evaluate_kill_switch_halted", |b| {
        b.iter(|| black_box(black_box(&gate).evaluate(black_box(&input))));
    });
}

fn bench_admission_gates(c: &mut Criterion, tiers: &LinearTierTable) {
    let ctx = make_ctx(1, 1);
    let ord = perp_order(1, Side::Buy, 5, 100);
    let host_1pos = BenchHost::new(vec![perp_pos(1, 10, 100)], 1_000_000_000_000);

    // 1) Baseline: 1 position, 0 resting, dense OrderId(1).
    let (mut adm_dense, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    adm_dense.pre_register(AccountId(1), &ctx.scope_chain());
    c.bench_function("admission_reserve_commit_release", |b| {
        b.iter(|| {
            let hold = adm_dense
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            adm_dense.commit(hold, OrderId(1));
            adm_dense.release(OrderId(1));
        });
    });

    // 2) Sparse OrderId >= 1_000_000: 1 position, 0 resting.
    let (mut adm_sparse, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    adm_sparse.pre_register(AccountId(1), &ctx.scope_chain());
    let mut next_oid = 1_000_000_u64;
    c.bench_function("admission_reserve_commit_release_sparse_id", |b| {
        b.iter(|| {
            next_oid += 1;
            let hold = adm_sparse
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            adm_sparse.commit(hold, OrderId(next_oid));
            adm_sparse.release(OrderId(next_oid));
        });
    });

    // 3) Design target: 1 position, 100 resting orders, sparse OrderId >= 1_000_000.
    let (mut adm_100r, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    adm_100r.pre_register(AccountId(1), &ctx.scope_chain());
    for k in 0..100_u64 {
        let h = adm_100r
            .reserve(
                &ctx,
                &ord,
                &host_1pos,
                &host_1pos,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        adm_100r.commit(h, OrderId(1_000_000 + k));
    }
    let mut oid_100r = 2_000_000_u64;
    c.bench_function("admission_reserve_commit_100_resting", |b| {
        b.iter(|| {
            oid_100r += 1;
            let hold = adm_100r
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2),
                )
                .unwrap();
            adm_100r.commit(hold, OrderId(oid_100r));
            adm_100r.release(OrderId(oid_100r));
        });
    });

    // 4) 32 positions, 0 resting orders, sparse OrderId >= 1_000_000.
    let host_32pos = BenchHost::new(
        (1..=32_u64).map(|id| perp_pos(id, 10, 100)).collect(),
        1_000_000_000_000,
    );
    let (mut adm_32p_0r, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    adm_32p_0r.pre_register(AccountId(1), &ctx.scope_chain());
    let mut oid_32p_0r = 2_000_000_u64;
    c.bench_function("admission_reserve_commit_32pos_0_resting", |b| {
        b.iter(|| {
            oid_32p_0r += 1;
            let hold = adm_32p_0r
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_32pos,
                    &host_32pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2),
                )
                .unwrap();
            adm_32p_0r.commit(hold, OrderId(oid_32p_0r));
            adm_32p_0r.release(OrderId(oid_32p_0r));
        });
    });

    // 5) 32 positions, 100 resting orders across instruments, sparse OrderId >= 1_000_000.
    let (mut adm_32p_100r, _) =
        AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone()).unwrap();
    adm_32p_100r.pre_register(AccountId(1), &ctx.scope_chain());
    for k in 0..100_u64 {
        let inst = (k % 32) + 1;
        let o = perp_order(inst, Side::Buy, 5, 100);
        let c_inst = make_ctx(1, inst);
        let h = adm_32p_100r
            .reserve(
                &c_inst,
                &o,
                &host_32pos,
                &host_32pos,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        adm_32p_100r.commit(h, OrderId(1_000_000 + k));
    }
    let mut oid_32p_100r = 2_000_000_u64;
    c.bench_function("admission_reserve_commit_32pos_100_resting", |b| {
        b.iter(|| {
            oid_32p_100r += 1;
            let hold = adm_32p_100r
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_32pos,
                    &host_32pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2),
                )
                .unwrap();
            adm_32p_100r.commit(hold, OrderId(oid_32p_100r));
            adm_32p_100r.release(OrderId(oid_32p_100r));
        });
    });

    // 6) Scaling benchmark (#2 / #27): 4,096 peak slab with 1,000 unrelated accounts + sparse IDs.
    let mut big_adm = AdmissionGate::new(
        AdmissionGateConfig {
            initial_order_capacity: 4_096,
            ..AdmissionGateConfig::default()
        },
        tiers.clone(),
    )
    .unwrap()
    .0;
    let mut to_release = Vec::with_capacity(3_096);
    for slot_i in 0..4_096_u64 {
        let acct = AccountId(100 + (slot_i % 1_000));
        let ctx_u = make_ctx(acct.0, 1);
        big_adm.pre_register(acct, &ctx_u.scope_chain());
        let h = big_adm
            .reserve(
                &ctx_u,
                &ord,
                &host_1pos,
                &host_1pos,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        let oid = OrderId(1_000_000 + slot_i);
        big_adm.commit(h, oid);
        if slot_i >= 1_000 {
            to_release.push(oid);
        }
    }
    for oid in to_release {
        big_adm.release(oid);
    }
    big_adm.pre_register(AccountId(1), &ctx.scope_chain());
    let h1 = big_adm
        .reserve(
            &ctx,
            &ord,
            &host_1pos,
            &host_1pos,
            &ZeroFeeModel,
            None,
            None,
            TimestampNs(1),
        )
        .unwrap();
    big_adm.commit(h1, OrderId(2_000_000));
    c.bench_function("reserve_4096_peak_slab_1000_unrelated", |b| {
        b.iter(|| {
            let hold = big_adm
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2),
                )
                .unwrap();
            big_adm.rollback(hold);
        });
    });

    // 7) Issue #41: scoped_reserve_unrelated_pending_and_freed_slab
    for &(label, unrelated_pending, freed_slab) in &[
        (
            "scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed",
            0_usize,
            0_usize,
        ),
        (
            "scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed",
            1_000_usize,
            0_usize,
        ),
        (
            "scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed",
            1_000_usize,
            4_096_usize,
        ),
    ] {
        let mut adm = AdmissionGate::new(
            AdmissionGateConfig {
                initial_order_capacity: 6_144,
                ..AdmissionGateConfig::default()
            },
            tiers.clone(),
        )
        .unwrap()
        .0;
        adm.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(1_000_000),
                        max_position_abs: Some(1_000_000_000),
                        max_gross_notional: Some(10_u128.pow(15)),
                        max_net_notional: Some(10_u128.pow(15)),
                        max_leverage_bps: Some(100_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        adm.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Account(AccountId(1)),
                ScopeLimits {
                    aggregates: ScopeAggregateThresholds {
                        max_open_orders: Some(100_000),
                        max_position_abs: Some(1_000_000),
                        max_gross_notional: Some(10_u128.pow(12)),
                        max_net_notional: Some(10_u128.pow(12)),
                        max_leverage_bps: Some(50_000),
                        open_order_limit: None,
                    },
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        adm.pre_register(AccountId(1), &ctx.scope_chain());
        let h_rel_live = adm
            .reserve(
                &ctx,
                &ord,
                &host_1pos,
                &host_1pos,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();
        adm.commit(h_rel_live, OrderId(9_000_000));
        let h_rel_pend = adm
            .reserve(
                &ctx,
                &ord,
                &host_1pos,
                &host_1pos,
                &ZeroFeeModel,
                None,
                None,
                TimestampNs(1),
            )
            .unwrap();

        let mut kept_holds = Vec::with_capacity(unrelated_pending + 1);
        kept_holds.push(h_rel_pend);
        let mut to_rollback = Vec::with_capacity(freed_slab);
        for i in 0..(unrelated_pending + freed_slab) {
            let acct = AccountId(100 + ((i as u64) % 1_000));
            let ctx_u = make_ctx(acct.0, 1);
            adm.pre_register(acct, &ctx_u.scope_chain());
            let h = adm
                .reserve(
                    &ctx_u,
                    &ord,
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            if i < unrelated_pending {
                kept_holds.push(h);
            } else {
                to_rollback.push(h);
            }
        }
        for h in to_rollback {
            adm.rollback(h);
        }

        c.bench_function(label, |b| {
            b.iter(|| {
                let hold = adm
                    .reserve(
                        &ctx,
                        black_box(&ord),
                        &host_1pos,
                        &host_1pos,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                adm.rollback(hold);
            });
        });

        for h in kept_holds {
            adm.rollback(h);
        }
    }

    // 8) Issue #64 (R4P-01): 16,384 distinct RiskContexts round-robin (no-limits and 6-level limits with distinct bodies).
    {
        let contexts_16k: Vec<RiskContext> = (1..=16_384_u64)
            .map(|s| RiskContext {
                venue: VenueId(1),
                account: AccountId(1),
                strategy: StrategyId(s),
                underlying: UnderlyingId(1),
                instrument: InstrumentId(1),
            })
            .collect();

        let mut adm_nolim =
            AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers.clone())
                .unwrap()
                .0;
        adm_nolim.reserve_rule_cache_capacity(65_536);
        adm_nolim.pre_register(AccountId(1), &contexts_16k[0].scope_chain());
        for c_k in &contexts_16k {
            adm_nolim.register_scope(ScopeKey::Strategy(c_k.strategy));
        }
        let mut idx_nolim = 0_usize;
        c.bench_function("admission_reserve_rollback_16k_contexts_no_limits", |b| {
            b.iter(|| {
                let c_k = &contexts_16k[idx_nolim];
                idx_nolim = (idx_nolim + 1) & 16_383;
                let hold = adm_nolim
                    .reserve(
                        c_k,
                        black_box(&ord),
                        &host_1pos,
                        &host_1pos,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                adm_nolim.rollback(hold);
            });
        });

        let (mut adm_6lvl, cap_6lvl) =
            AdmissionGate::new(AdmissionGateConfig::with_capacities(4_096), tiers.clone()).unwrap();
        let cap_6lvl = cap_6lvl.unwrap();
        adm_6lvl.reserve_rule_cache_with_bodies(65_536, 16_384);
        let lim_6 = ScopeLimits {
            max_order_qty: Some(1_000),
            max_order_notional: Some(10_u128.pow(12)),
            aggregates: ScopeAggregateThresholds {
                max_open_orders: Some(1_000_000),
                max_position_abs: Some(1_000_000),
                max_gross_notional: Some(10_u128.pow(15)),
                max_net_notional: Some(10_u128.pow(15)),
                max_leverage_bps: None,
                open_order_limit: None,
            },
            ..ScopeLimits::default()
        };
        adm_6lvl
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Global, lim_6)
            .unwrap();
        adm_6lvl
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Venue(VenueId(1)), lim_6)
            .unwrap();
        adm_6lvl
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Account(AccountId(1)), lim_6)
            .unwrap();
        adm_6lvl
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Underlying(UnderlyingId(1)), lim_6)
            .unwrap();
        adm_6lvl
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Instrument(InstrumentId(1)), lim_6)
            .unwrap();
        adm_6lvl.pre_register(AccountId(1), &contexts_16k[0].scope_chain());
        for c_k in &contexts_16k {
            adm_6lvl
                .hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(c_k.strategy),
                    ScopeLimits {
                        max_order_qty: Some(500),
                        aggregates: ScopeAggregateThresholds {
                            max_gross_notional: Some(10_u128.pow(12) + u128::from(c_k.strategy.0)),
                            ..ScopeAggregateThresholds::default()
                        },
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
            adm_6lvl.register_scope(ScopeKey::Strategy(c_k.strategy));
        }
        let mut idx_6lvl = 0_usize;
        c.bench_function("admission_reserve_rollback_16k_contexts", |b| {
            b.iter(|| {
                let c_k = &contexts_16k[idx_6lvl];
                idx_6lvl = (idx_6lvl + 1) & 16_383;
                let hold = adm_6lvl
                    .reserve(
                        c_k,
                        black_box(&ord),
                        &host_1pos,
                        &host_1pos,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                adm_6lvl.rollback(hold);
            });
        });

        // 9) Issue #98 (1): Default (unsized) rule cache with 4,096 (> 512) distinct contexts.
        let mut adm_4k_default = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        adm_4k_default
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Global, lim_6)
            .unwrap();
        adm_4k_default
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Venue(VenueId(1)), lim_6)
            .unwrap();
        adm_4k_default
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Account(AccountId(1)), lim_6)
            .unwrap();
        adm_4k_default
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Underlying(UnderlyingId(1)), lim_6)
            .unwrap();
        adm_4k_default
            .hierarchy_mut()
            .set_scope_limits(ScopeKey::Instrument(InstrumentId(1)), lim_6)
            .unwrap();
        adm_4k_default.pre_register(AccountId(1), &contexts_16k[0].scope_chain());
        for c_k in &contexts_16k[..4_096] {
            adm_4k_default
                .hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(c_k.strategy),
                    ScopeLimits {
                        max_order_qty: Some(500),
                        aggregates: ScopeAggregateThresholds {
                            max_gross_notional: Some(10_u128.pow(12) + u128::from(c_k.strategy.0)),
                            ..ScopeAggregateThresholds::default()
                        },
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
            adm_4k_default.register_scope(ScopeKey::Strategy(c_k.strategy));
        }
        let mut idx_4k = 0_usize;
        c.bench_function(
            "admission_reserve_rollback_4k_contexts_default_cache",
            |b| {
                b.iter(|| {
                    let c_k = &contexts_16k[idx_4k];
                    idx_4k = (idx_4k + 1) & 4_095;
                    let hold = adm_4k_default
                        .reserve(
                            c_k,
                            black_box(&ord),
                            &host_1pos,
                            &host_1pos,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm_4k_default.rollback(hold);
                });
            },
        );

        // 10) Issue #98 (2): Limit change bumping config epoch -> O(1) lazy invalidation + 64-context warm-up.
        for c_k in &contexts_16k {
            let hold = adm_6lvl
                .reserve(
                    c_k,
                    &ord,
                    &host_1pos,
                    &host_1pos,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(2),
                )
                .unwrap();
            adm_6lvl.rollback(hold);
        }
        // Issue #108 (R6P-04): standby failover via `clone_with_cap` preserves rule-cache and
        // body-pool capacities across 16,384 distinct contexts without cache thrashing.
        let (mut adm_standby, _standby_cap) = adm_6lvl.clone_with_cap(&cap_6lvl).unwrap();
        let mut idx_standby = 0_usize;
        c.bench_function(
            "admission_clone_with_cap_16k_contexts_reserve_rollback",
            |b| {
                b.iter(|| {
                    let c_k = &contexts_16k[idx_standby];
                    idx_standby = (idx_standby + 1) & 16_383;
                    let hold = adm_standby
                        .reserve(
                            c_k,
                            black_box(&ord),
                            &host_1pos,
                            &host_1pos,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm_standby.rollback(hold);
                });
            },
        );
        let mut epoch_toggle = false;
        let mut epoch_base = 0_usize;
        c.bench_function("admission_epoch_invalidation_and_warmup_64_contexts", |b| {
            b.iter(|| {
                epoch_toggle = !epoch_toggle;
                let cap = if epoch_toggle { 500 } else { 600 };
                adm_6lvl
                    .hierarchy_mut()
                    .set_scope_limits(
                        ScopeKey::Global,
                        ScopeLimits {
                            max_order_qty: Some(cap),
                            ..lim_6
                        },
                    )
                    .unwrap();
                for offset in 0..64_usize {
                    let c_k = &contexts_16k[(epoch_base + offset) & 16_383];
                    let hold = adm_6lvl
                        .reserve(
                            c_k,
                            black_box(&ord),
                            &host_1pos,
                            &host_1pos,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm_6lvl.rollback(hold);
                }
                epoch_base = (epoch_base + 64) & 16_383;
            });
        });
    }

    // 11) Issue #98 (4): rollback_token lookup & release path vs rollback(hold).
    {
        let mut adm_rb_hold = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        adm_rb_hold.pre_register(AccountId(1), &ctx.scope_chain());
        c.bench_function("admission_reserve_rollback_hold", |b| {
            b.iter(|| {
                let hold = adm_rb_hold
                    .reserve(
                        &ctx,
                        black_box(&ord),
                        &host_1pos,
                        &host_1pos,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                adm_rb_hold.rollback(hold);
            });
        });

        let mut adm_rb_tok = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        adm_rb_tok.pre_register(AccountId(1), &ctx.scope_chain());
        c.bench_function("admission_reserve_rollback_token", |b| {
            b.iter(|| {
                let hold = adm_rb_tok
                    .reserve(
                        &ctx,
                        black_box(&ord),
                        &host_1pos,
                        &host_1pos,
                        &ZeroFeeModel,
                        None,
                        None,
                        TimestampNs(2),
                    )
                    .unwrap();
                let tok = hold.token();
                std::mem::forget(hold);
                assert!(adm_rb_tok.rollback_token(black_box(tok)));
            });
        });
    }

    bench_admission_moving_marks(c, tiers);
}

fn bench_admission_moving_marks(c: &mut Criterion, tiers: &LinearTierTable) {
    let ctx_a = make_ctx(1, 1);
    let ctx_b = make_ctx(2, 9_000_000);

    for &(p, r) in &[(1_usize, 100_usize), (32, 100), (100, 1_000)] {
        // 1) Candidate mark changes every call (100 <-> 101).
        {
            let (mut adm, host_a, _) = setup_admission_pr(p, r, tiers, None);
            let mut tick = 0_u128;
            let name = format!("admission_cand_mark_move_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    let m = 100 + tick;
                    let cand = perp_order(1, Side::Buy, 5, m);
                    let hold = adm
                        .reserve(
                            &ctx_a,
                            black_box(&cand),
                            &host_a,
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm.rollback(hold);
                });
            });
        }

        // 1b) Candidate mark changes every call using `reserve_with_positions_version` (unchanged version).
        {
            let (mut adm, host_a, _) = setup_admission_pr(p, r, tiers, Some(1));
            let mut tick = 0_u128;
            let name = format!("admission_cand_mark_move_versioned_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    let m = 100 + tick;
                    let cand = perp_order(1, Side::Buy, 5, m);
                    let hold = adm
                        .reserve_with_positions_version(
                            &ctx_a,
                            black_box(&cand),
                            &host_a,
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                            1,
                        )
                        .unwrap();
                    adm.rollback(hold);
                });
            });
        }

        // 2a) All P position marks change every call (100 <-> 101) via `reserve`.
        {
            let (mut adm, mut host_a, _) = setup_admission_pr(p, r, tiers, None);
            let mut tick = 0_u128;
            let name = format!("admission_all_pos_marks_move_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    let m = 100 + tick;
                    for pos in &mut host_a.pos {
                        pos.mark_price_ticks = m;
                        pos.index_price_ticks = m;
                    }
                    let cand = perp_order(1, Side::Buy, 5, m);
                    let hold = adm
                        .reserve(
                            &ctx_a,
                            black_box(&cand),
                            black_box(&host_a),
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm.rollback(hold);
                });
            });
        }

        // 2b) All P position marks change every call (100 <-> 101) via `reserve_with_positions_version`.
        {
            let (mut adm, mut host_a, _) = setup_admission_pr(p, r, tiers, Some(1));
            let mut tick = 0_u128;
            let mut ver = 1_u64;
            let name = format!("admission_all_pos_marks_move_versioned_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    ver += 1;
                    let m = 100 + tick;
                    for pos in &mut host_a.pos {
                        pos.mark_price_ticks = m;
                        pos.index_price_ticks = m;
                    }
                    let cand = perp_order(1, Side::Buy, 5, m);
                    let hold = adm
                        .reserve_with_positions_version(
                            &ctx_a,
                            black_box(&cand),
                            black_box(&host_a),
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                            ver,
                        )
                        .unwrap();
                    adm.rollback(hold);
                });
            });
        }

        // 3a) Unrelated Account B moves mark on InstrumentId(9_000_000) while Account A reserves on unchanged marks (`reserve`).
        {
            let (mut adm, host_a, host_b) = setup_admission_pr(p, r, tiers, None);
            let mut tick = 0_u128;
            let cand_a = perp_order(1, Side::Buy, 5, 100);
            let name = format!("admission_unrelated_acct_mark_move_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    let m = 100 + tick;
                    let cand_b = perp_order(9_000_000, Side::Buy, 1, m);
                    let hb = adm
                        .reserve(
                            &ctx_b,
                            black_box(&cand_b),
                            &host_b,
                            &host_b,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm.rollback(hb);
                    let ha = adm
                        .reserve(
                            &ctx_a,
                            black_box(&cand_a),
                            &host_a,
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                        )
                        .unwrap();
                    adm.rollback(ha);
                });
            });
        }

        // 3b) Same cross-account mark isolation via `reserve_with_positions_version` (O(1) on unchanged positions).
        {
            let (mut adm, host_a, host_b) = setup_admission_pr(p, r, tiers, Some(1));
            let mut tick = 0_u128;
            let cand_a = perp_order(1, Side::Buy, 5, 100);
            let name = format!("admission_unrelated_acct_mark_move_versioned_p{p}_r{r}");
            c.bench_function(&name, |b| {
                b.iter(|| {
                    tick = 1 - tick;
                    let m = 100 + tick;
                    let cand_b = perp_order(9_000_000, Side::Buy, 1, m);
                    let hb = adm
                        .reserve_with_positions_version(
                            &ctx_b,
                            black_box(&cand_b),
                            &host_b,
                            &host_b,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                            1,
                        )
                        .unwrap();
                    adm.rollback(hb);
                    let ha = adm
                        .reserve_with_positions_version(
                            &ctx_a,
                            black_box(&cand_a),
                            &host_a,
                            &host_a,
                            &ZeroFeeModel,
                            None,
                            None,
                            TimestampNs(2),
                            1,
                        )
                        .unwrap();
                    adm.rollback(ha);
                });
            });
        }
    }
}

fn bench_v02_hot_paths(c: &mut Criterion) {
    let (h_gate, ledger) = build_realistic_hierarchy();
    let host_1pos = BenchHost::new(vec![perp_pos(1, 10, 100)], 1_000_000_000_000);
    let mut rng_state = 0x9E37_79B9_7F4A_7C15_u64;
    c.bench_function("hierarchical_gate_6level", |b| {
        b.iter(|| {
            rng_state = rng_state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let r = rng_state >> 16;
            let inst = 1_000_000 + (r % 10_000);
            let cx = RiskContext {
                venue: VenueId(1),
                account: AccountId((r >> 8) % 100_000),
                strategy: StrategyId((r >> 20) % 10_000),
                underlying: UnderlyingId((r >> 30) % 1_000),
                instrument: InstrumentId(inst),
            };
            let o = perp_order(inst, Side::Buy, 5, 100);
            black_box(black_box(&h_gate).evaluate(
                black_box(&cx),
                black_box(&o),
                10,
                0,
                &host_1pos,
                black_box(&ledger),
                None,
                TimestampNs(10),
            ))
        });
    });

    let compiled_entries: Vec<(RiskContext, NewOrderInput, CompiledScopeRule)> = (0..256_u64)
        .map(|i| {
            let mut s = 0x9E37_79B9_7F4A_7C15_u64 ^ i.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let r = s >> 16;
            let inst = 1_000_000 + (r % 10_000);
            let cx = RiskContext {
                venue: VenueId(1),
                account: AccountId((r >> 8) % 100_000),
                strategy: StrategyId((r >> 20) % 10_000),
                underlying: UnderlyingId((r >> 30) % 1_000),
                instrument: InstrumentId(inst),
            };
            let o = perp_order(inst, Side::Buy, 5, 100);
            let rule = h_gate.compile_rule(&cx);
            (cx, o, rule)
        })
        .collect();
    let mut comp_idx = 0_usize;
    c.bench_function("hierarchical_gate_6level_compiled_replaced", |b| {
        b.iter(|| {
            comp_idx = (comp_idx + 1) & 255;
            let (cx, o, rule) = &compiled_entries[comp_idx];
            black_box(black_box(&h_gate).evaluate_compiled_with_replaced(
                black_box(cx),
                black_box(rule),
                black_box(o),
                10,
                0,
                &host_1pos,
                black_box(&ledger),
                None,
                TimestampNs(10),
                Some((Side::Buy, 2, 200)),
            ))
        });
    });

    let mut tb = ScaledTokenBucket::new(1_000_000, 100_000, TimestampNs(0), true).unwrap();
    let mut ts = 1_u64;
    c.bench_function("scaled_token_bucket_consume", |b| {
        b.iter(|| {
            ts += 1_000;
            if !tb.try_consume(TimestampNs(ts), 1, false).unwrap() {
                tb = ScaledTokenBucket::new(1_000_000, 100_000, TimestampNs(ts), true).unwrap();
            }
            black_box(tb.scaled_tokens())
        });
    });

    let ord = perp_order(1, Side::Buy, 5, 100);
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache.rebuild(&host_1pos.pos, &[], 0);
    c.bench_function("incremental_cache_evaluate", |b| {
        b.iter(|| {
            black_box(
                cache
                    .evaluate_candidate(
                        1_000_000,
                        &host_1pos.pos,
                        &[],
                        black_box(&ord),
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap(),
            )
        });
    });

    // Realistic 18-dp scale, 5 tiers, contract_den = 3.
    let tiers_18dp = LinearTierTable::new(
        (0..5)
            .map(|i| LinearMarginTier {
                floor_notional: (i as u128) * 10_u128.pow(24),
                im_bps: 500 + 250 * i,
                mm_bps: 250 + 125 * i,
            })
            .collect(),
        1,
    )
    .unwrap();
    let mut cache_18dp = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers_18dp,
    )
    .unwrap();
    let mut pos_18dp = perp_pos(0, 1_000, 6_500_000);
    pos_18dp.contract_num = 10_u128.pow(13);
    pos_18dp.contract_den = 3;
    let mut ord_18dp = perp_order(0, Side::Buy, 250, 6_500_100);
    ord_18dp.mark_price_ticks = 6_500_000;
    ord_18dp.index_price_ticks = 6_500_000;
    ord_18dp.contract_num = 10_u128.pow(13);
    ord_18dp.contract_den = 3;
    let positions_18dp = [pos_18dp];
    cache_18dp.rebuild(&positions_18dp, &[], 0);
    c.bench_function("incremental_cache_evaluate_18dp_5tier", |b| {
        b.iter(|| {
            black_box(
                cache_18dp
                    .evaluate_candidate(
                        10_i128.pow(30),
                        &positions_18dp,
                        &[],
                        black_box(&ord_18dp),
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap(),
            )
        });
    });

    // IncrementalAccountCache: versioned O(1) vs fresh slice addresses O(P+R) vs incremental cycle.
    let pos_100a: Vec<PositionEntry> = (1..=100_u64).map(|id| perp_pos(id, 10, 100)).collect();
    let pos_100b = pos_100a.clone();
    let rest_100a: Vec<RestingOrderExposure> = (1..=100_u64)
        .map(|id| resting_order(id, Side::Buy, 5, 100, 100))
        .collect();
    let rest_100b = rest_100a.clone();
    let mut cache_ver = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_ver.rebuild(&pos_100a, &rest_100a, 1);
    c.bench_function("incremental_cache_evaluate_versioned_100p_100r", |b| {
        b.iter(|| {
            black_box(
                cache_ver
                    .evaluate_candidate_versioned(
                        1_000_000_000,
                        &pos_100a,
                        &rest_100a,
                        1,
                        black_box(&ord),
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap(),
            )
        });
    });

    // Issue #98 (3) / #45: differing candidate mark overlay memoization (empty vs populated line 0).
    let pos_100_line0: Vec<PositionEntry> = (0..100_u64).map(|id| perp_pos(id, 10, 100)).collect();
    let rest_100_empty_line0: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|k| resting_order(1 + (k % 99), Side::Buy, 5, 100, 100))
        .collect();
    let rest_100_pop_line0: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|k| resting_order(k % 100, Side::Buy, 5, 100, 100))
        .collect();
    let cand_diff_line0 = perp_order(0, Side::Buy, 5, 101);

    let mut cache_diff_empty = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_diff_empty.rebuild(&pos_100_line0, &rest_100_empty_line0, 1);
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r",
        |b| {
            b.iter(|| {
                black_box(
                    cache_diff_empty
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_line0,
                            &rest_100_empty_line0,
                            1,
                            black_box(&cand_diff_line0),
                            &ZeroFeeModel,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    let mut cache_diff_pop = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_diff_pop.rebuild(&pos_100_line0, &rest_100_pop_line0, 1);
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r",
        |b| {
            b.iter(|| {
                black_box(
                    cache_diff_pop
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_line0,
                            &rest_100_pop_line0,
                            1,
                            black_box(&cand_diff_line0),
                            &ZeroFeeModel,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    // Issue #45 (R6P-01) & #107 (R6P-02) / #109 (R6P-05):
    // Realistic differing-mark overlay flows (Flows C, D, E) and forwarding FeeModel without `schedule_identity`.
    let prop_fee = bench_prop_fee();
    let no_id_fee = NoIdForwardingFeeModel(prop_fee);
    let (pos_100_10k, rest_100_10k) =
        build_cache_pr_distinct(100, 10_000, FeeTreatment::RestingFeesIncluded, &prop_fee);

    // Flow C: inst 0 differing-mark memo hit interleaved with apply_order + remove_order on inst 1 (O(1)).
    let mut cache_flow_c = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_flow_c.rebuild(&pos_100_10k, &rest_100_10k, 1);
    let extra_inst1 = resting_order_with_fee(
        1,
        Side::Buy,
        5,
        250,
        100,
        FeeTreatment::RestingFeesIncluded,
        &prop_fee,
    );
    let _ = cache_flow_c
        .evaluate_candidate_versioned(
            1_000_000_000,
            &pos_100_10k,
            &rest_100_10k,
            1,
            &cand_diff_line0,
            &prop_fee,
            None,
        )
        .unwrap();
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r",
        |b| {
            b.iter(|| {
                cache_flow_c.apply_order(black_box(&extra_inst1)).unwrap();
                black_box(
                    cache_flow_c
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_10k,
                            &rest_100_10k,
                            1,
                            black_box(&cand_diff_line0),
                            &prop_fee,
                            None,
                        )
                        .unwrap(),
                );
                cache_flow_c.remove_order(black_box(&extra_inst1)).unwrap();
            });
        },
    );

    // Flow D: alternating differing-mark evaluations across inst 0 and inst 1 (both lines stay memoized O(1)).
    let mut cache_flow_d = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_flow_d.rebuild(&pos_100_10k, &rest_100_10k, 1);
    let cand_diff_line1 = perp_order(1, Side::Buy, 5, 101);
    let mut alt_inst_flip = false;
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r",
        |b| {
            b.iter(|| {
                alt_inst_flip = !alt_inst_flip;
                let cand = if alt_inst_flip {
                    &cand_diff_line0
                } else {
                    &cand_diff_line1
                };
                black_box(
                    cache_flow_d
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_10k,
                            &rest_100_10k,
                            1,
                            black_box(cand),
                            &prop_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    // Flow E (P=100, R=10_000, R_line=100): mark ticking 101 <-> 102 on line 0 (O(R_line) per-line index miss).
    let mut cache_flow_e_10k = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_flow_e_10k.rebuild(&pos_100_10k, &rest_100_10k, 1);
    let cand_diff_line0_102 = perp_order(0, Side::Buy, 5, 102);
    let mut tick_10k_flip = false;
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r",
        |b| {
            b.iter(|| {
                tick_10k_flip = !tick_10k_flip;
                let cand = if tick_10k_flip {
                    &cand_diff_line0
                } else {
                    &cand_diff_line0_102
                };
                black_box(
                    cache_flow_e_10k
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_10k,
                            &rest_100_10k,
                            1,
                            black_box(cand),
                            &prop_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    // Flow E (P=1_000, R=100_000, R_line=100): mark ticking 101 <-> 102 scales with R_line, not R_total.
    let (pos_1000_100k, rest_1000_100k) =
        build_cache_pr_distinct(1_000, 100_000, FeeTreatment::RestingFeesIncluded, &prop_fee);
    let mut cache_flow_e_100k = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_flow_e_100k.rebuild(&pos_1000_100k, &rest_1000_100k, 1);
    let mut tick_100k_flip = false;
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r",
        |b| {
            b.iter(|| {
                tick_100k_flip = !tick_100k_flip;
                let cand = if tick_100k_flip {
                    &cand_diff_line0
                } else {
                    &cand_diff_line0_102
                };
                black_box(
                    cache_flow_e_100k
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_1000_100k,
                            &rest_1000_100k,
                            1,
                            black_box(cand),
                            &prop_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    // #107: Forwarding FeeModel without schedule_identity under RestingFeesIncluded (O(R_line) unmemoizable miss).
    let mut cache_noid_resting = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_noid_resting.rebuild(&pos_100_10k, &rest_100_10k, 1);
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r",
        |b| {
            b.iter(|| {
                black_box(
                    cache_noid_resting
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_10k,
                            &rest_100_10k,
                            1,
                            black_box(&cand_diff_line0),
                            &no_id_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    // #107: Same forwarding FeeModel without schedule_identity under Adr0014 (O(1) fee-free overlay memo hit).
    let (pos_100_10k_adr, rest_100_10k_adr) =
        build_cache_pr_distinct(100, 10_000, FeeTreatment::Adr0014, &no_id_fee);
    let mut cache_noid_adr = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    cache_noid_adr.rebuild(&pos_100_10k_adr, &rest_100_10k_adr, 1);
    c.bench_function(
        "incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r",
        |b| {
            b.iter(|| {
                black_box(
                    cache_noid_adr
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            &pos_100_10k_adr,
                            &rest_100_10k_adr,
                            1,
                            black_box(&cand_diff_line0),
                            &no_id_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        },
    );

    let mut cache_fresh = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_fresh.rebuild(&pos_100a, &rest_100a, 0);
    let mut slice_flip = false;
    c.bench_function("incremental_cache_evaluate_fresh_slice_100p_100r", |b| {
        b.iter(|| {
            slice_flip = !slice_flip;
            let (p_slice, r_slice) = if slice_flip {
                (&pos_100a[..], &rest_100a[..])
            } else {
                (&pos_100b[..], &rest_100b[..])
            };
            black_box(
                cache_fresh
                    .evaluate_candidate(
                        1_000_000_000,
                        black_box(p_slice),
                        black_box(r_slice),
                        black_box(&ord),
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap(),
            )
        });
    });

    let mut cache_cycle = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache_cycle.rebuild(&pos_100a, &[], 0);
    let cycle_buy = resting_order(1, Side::Buy, 5, 100, 100);
    let cycle_buy_at_101 = resting_order(1, Side::Buy, 5, 100, 101);
    let cycle_sell = resting_order(1, Side::Sell, 5, 101, 101);
    let cycle_sell_at_100 = resting_order(1, Side::Sell, 5, 101, 100);
    let mut cycle_flip = false;
    c.bench_function("incremental_cache_incremental_cycle", |b| {
        b.iter(|| {
            cycle_flip = !cycle_flip;
            if cycle_flip {
                cache_cycle.apply_order(black_box(&cycle_buy)).unwrap();
                cache_cycle
                    .on_mark_with_losses(InstrumentId(1), 101, 101, 0, 0)
                    .unwrap();
                cache_cycle.on_mark(InstrumentId(2), 101, 101).unwrap();
                cache_cycle
                    .on_fill(black_box(&cycle_buy_at_101), None, 5)
                    .unwrap();
            } else {
                cache_cycle.apply_order(black_box(&cycle_sell)).unwrap();
                cache_cycle
                    .on_mark_with_losses(InstrumentId(1), 100, 100, 0, 0)
                    .unwrap();
                cache_cycle.on_mark(InstrumentId(2), 100, 100).unwrap();
                cache_cycle
                    .on_fill(black_box(&cycle_sell_at_100), None, 5)
                    .unwrap();
            }
        });
    });

    bench_incremental_resting_index(
        c,
        &tiers,
        &prop_fee,
        &pos_100_10k,
        &rest_100_10k,
        &pos_1000_100k,
        &rest_1000_100k,
    );

    // DenseScenarioCache S = 15 (20 legs, 20 orders).
    let ds_cfg = DenseScenarioConfig {
        cash_dp: 8,
        product_scale_k: 16,
        num_scenarios: 15,
        short_option_floor_bps: 100,
        linear_floor_bps: 100,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        grid_moves_bps: (0..15).map(|i| -700 + 100 * i).collect(),
    };
    let mut ds_cache = DenseScenarioCache::new(ds_cfg).unwrap();
    let ds_legs: Vec<i128> = (0..20 * 15)
        .map(|k| (k as i128 % 37) * 1_000 - 15_000)
        .collect();
    let ds_orders: Vec<i128> = (0..20 * 15)
        .map(|k| (k as i128 % 23) * 500 - 4_000)
        .collect();
    let ds_d: Vec<i128> = (0..20).map(|k| k as i128 * 10).collect();
    c.bench_function("dense_scenario_cache_s15", |b| {
        b.iter(|| {
            black_box(
                ds_cache
                    .evaluate_portfolio_b(
                        black_box(&ds_legs),
                        black_box(&ds_orders),
                        black_box(&ds_d),
                        100,
                        100,
                    )
                    .unwrap(),
            )
        });
    });

    // O(S) incremental DenseScenarioCache paths (S = 15).
    for leg_idx in 0..20 {
        ds_cache
            .add_leg_delta(&ds_legs[leg_idx * 15..(leg_idx + 1) * 15])
            .unwrap();
    }
    for ord_idx in 0..20 {
        ds_cache
            .add_order(&ds_orders[ord_idx * 15..(ord_idx + 1) * 15], ds_d[ord_idx])
            .unwrap();
    }
    ds_cache.set_floors(100, 100);
    let leg_old: Vec<i128> = (0..15).map(|i| (i as i128 - 7) * 1_000).collect();
    let leg_new: Vec<i128> = (0..15).map(|i| (i as i128 - 6) * 1_100).collect();
    let mut leg_flip = false;
    c.bench_function("dense_scenario_cache_s15_apply_leg_delta", |b| {
        b.iter(|| {
            leg_flip = !leg_flip;
            let (old_s, new_s) = if leg_flip {
                (&leg_old[..], &leg_new[..])
            } else {
                (&leg_new[..], &leg_old[..])
            };
            ds_cache
                .apply_leg_delta(Some(black_box(old_s)), Some(black_box(new_s)))
                .unwrap();
        });
    });
    let cand_losses: Vec<i128> = (0..15).map(|i| (i as i128) * 500).collect();
    c.bench_function("dense_scenario_cache_s15_evaluate_candidate_delta", |b| {
        b.iter(|| {
            black_box(
                ds_cache
                    .evaluate_candidate_delta(
                        black_box(&cand_losses),
                        black_box(250),
                        black_box(50),
                        black_box(25),
                    )
                    .unwrap(),
            )
        });
    });

    bench_admission_gates(c, &tiers);

    #[cfg(feature = "decimal")]
    bench_decimal(c);

    #[cfg(feature = "margin")]
    bench_margin(c);

    #[cfg(feature = "analytics")]
    bench_analytics(c);
}

#[cfg(feature = "margin")]
fn bench_margin(c: &mut Criterion) {
    let tiers_wide = [
        LinearMarginTier {
            floor_notional: 0,
            im_bps: 500,
            mm_bps: 250,
        },
        LinearMarginTier {
            floor_notional: 10_000_000_000_000_000_000_000,
            im_bps: 750,
            mm_bps: 375,
        },
        LinearMarginTier {
            floor_notional: 100_000_000_000_000_000_000_000,
            im_bps: 1_000,
            mm_bps: 500,
        },
        LinearMarginTier {
            floor_notional: 1_000_000_000_000_000_000_000_000,
            im_bps: 1_250,
            mm_bps: 625,
        },
        LinearMarginTier {
            floor_notional: 10_000_000_000_000_000_000_000_000,
            im_bps: 1_500,
            mm_bps: 750,
        },
    ];
    let oracle = MarginRsOracle::new_with_quantum(
        tiers_wide,
        18,
        1,
        FillSubsetSemantics::WorstCaseFillSubset,
    )
    .unwrap();
    let mark = 6_500_000_u128;
    let cnum = 10_000_000_000_000_000_000_u128;
    let cden = 3_u128;
    let positions: Vec<PositionEntry> = (1..=64_u64)
        .map(|id| PositionEntry {
            instrument_id: InstrumentId(id),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 100_000_000_000,
            basis_quanta: 0,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: cnum,
            contract_den: cden,
            tick_size: 1,
        })
        .collect();
    let resting: Vec<RestingOrderExposure> = (1..=64_u64)
        .map(|id| RestingOrderExposure {
            instrument_id: InstrumentId(id),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 5,
            limit_price_ticks: mark,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: cnum,
            contract_den: cden,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        })
        .collect();
    let query = MarginQuery {
        account: AccountId(1),
        collateral_quanta: 1_000_000_000_000,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        positions: &positions,
        resting_orders: &resting,
        candidate: None,
        ..MarginQuery::default()
    };
    c.bench_function("margin_rs_oracle_wide_64p_64r_5tier_18dp", |b| {
        b.iter(|| black_box(oracle.evaluate_margin(black_box(&query)).unwrap()));
    });
}

#[cfg(feature = "decimal")]
fn bench_decimal(c: &mut Criterion) {
    let ug = UnitGreeks {
        delta: Delta(Decimal::new(55, 2)),
        gamma: Gamma(Decimal::new(12, 4)),
        vega: VegaPerVolPoint(Decimal::new(1234, 2)),
        theta: ThetaPerDay(Decimal::new(-321, 2)),
        rho: RhoPerRatePoint(Decimal::new(77, 2)),
        vanna: Vanna(Decimal::new(3, 3)),
        volga: Volga(Decimal::new(4, 3)),
    };

    let greeks_positions: Vec<GreeksPosition> = (0..500_u64)
        .map(|i| GreeksPosition {
            instrument_id: InstrumentId(i),
            underlying_id: UnderlyingId(i % 10),
            bucket: ExpiryBucket::from_days((i % 120) as u32),
            contracts: Decimal::new(if i % 2 == 0 { 10 } else { -7 }, 0),
            multiplier: Decimal::new(100, 0),
            underlying_price: Decimal::new(6_512_345, 2),
            beta: Decimal::new(11, 1),
            unit_greeks: ug,
        })
        .collect();
    let pg = PortfolioGreeks::from_positions(&greeks_positions).unwrap();
    let mut limits = GreeksLimits {
        max_abs_delta: Some(Decimal::new(1_000_000_000, 0)),
        max_abs_vega: Some(Decimal::new(1_000_000_000, 0)),
        ..GreeksLimits::default()
    };
    limits.bucket_limits.insert(
        ExpiryBucket::OneToSevenDays,
        (
            Some(Decimal::new(1_000_000_000, 0)),
            Some(Decimal::new(1_000_000_000, 0)),
        ),
    );
    c.bench_function("portfolio_greeks_evaluate", |b| {
        b.iter(|| {
            black_box(
                black_box(&pg)
                    .evaluate_with_greeks(
                        black_box(&limits),
                        UnderlyingId(1),
                        ExpiryBucket::OneToSevenDays,
                        Side::Buy,
                        Decimal::new(3, 0),
                        Decimal::new(100, 0),
                        Decimal::new(6_512_345, 2),
                        Decimal::new(11, 1),
                        black_box(&ug),
                    )
                    .is_ok(),
            )
        });
    });

    let mut pg_fill = pg;
    let fill_pos = GreeksTotals::from_scaled(
        Decimal::new(300, 0),
        Decimal::new(6_512_345, 2),
        Decimal::new(11, 1),
        &ug,
    )
    .unwrap();
    let fill_neg = GreeksTotals::from_scaled(
        Decimal::new(-300, 0),
        Decimal::new(6_512_345, 2),
        Decimal::new(11, 1),
        &ug,
    )
    .unwrap();
    let mut fill_flip = false;
    c.bench_function("portfolio_greeks_apply_fill", |b| {
        b.iter(|| {
            fill_flip = !fill_flip;
            let delta = if fill_flip { fill_pos } else { fill_neg };
            pg_fill
                .apply_fill(
                    UnderlyingId(1),
                    ExpiryBucket::OneToSevenDays,
                    black_box(delta),
                )
                .unwrap();
        });
    });

    let scenarios: Vec<StressScenario> = (0..15_u64)
        .map(|s| {
            let mut shocks = BTreeMap::new();
            for u in 0..10_u64 {
                shocks.insert(
                    UnderlyingId(u),
                    UnderlyingShock {
                        spot_return: Decimal::new(-15 + 2 * (s as i64), 2),
                        vol_point_shift: Decimal::new(5, 0),
                    },
                );
            }
            StressScenario {
                scenario_id: s,
                underlying_shocks: shocks,
                full_repriced_values: BTreeMap::new(),
            }
        })
        .collect();
    let stress_engine = StressEngine::new(scenarios);
    let stress_positions: Vec<StressPosition> = (0..500_u64)
        .map(|i| StressPosition {
            instrument_id: InstrumentId(i),
            underlying_id: UnderlyingId(i % 10),
            contracts: Decimal::new(if i % 2 == 0 { 10 } else { -7 }, 0),
            multiplier: Decimal::new(100, 0),
            current_value: Decimal::new(1234, 2),
            spot_price: Decimal::new(6_512_345, 2),
            unit_greeks: ug,
        })
        .collect();
    c.bench_function("stress_grid_500_options_15_scenarios", |b| {
        b.iter(|| {
            black_box(
                black_box(&stress_engine)
                    .evaluate(black_box(&stress_positions))
                    .unwrap(),
            )
        });
    });
}

#[cfg(feature = "analytics")]
#[allow(clippy::float_arithmetic)]
fn bench_analytics(c: &mut Criterion) {
    let t_obs = 64_usize;
    let n = 32_usize;
    let returns: Vec<f64> = (0..(t_obs * n))
        .map(|k| (((k % 17) as f64) - 8.0) * 0.002)
        .collect();
    c.bench_function("ledoit_wolf_cov_32x32", |b| {
        b.iter(|| black_box(ledoit_wolf_scaled_identity(black_box(&returns), t_obs, n).unwrap()));
    });

    let mut data_10 = vec![0.0_f64; 10 * 10];
    for i in 0..10 {
        data_10[i * 10 + i] = 0.04;
    }
    let cov_10 = CovarianceMatrix::from_flat(10, data_10).unwrap();
    let mu_10 = vec![0.0_f64; 10];
    let w_10 = vec![0.1_f64; 10];
    c.bench_function("mc_var_10k_paths_10_assets", |b| {
        b.iter(|| {
            black_box(
                monte_carlo_var_es(
                    black_box(&mu_10),
                    black_box(&cov_10),
                    black_box(&w_10),
                    10_000,
                    0.99,
                    42,
                    None,
                )
                .unwrap(),
            )
        });
    });

    // 50 assets, 10k paths, dense non-diagonal covariance (design target).
    let n_50 = 50_usize;
    let mut data_50 = vec![0.0_f64; n_50 * n_50];
    for i in 0..n_50 {
        for j in 0..n_50 {
            data_50[i * n_50 + j] = if i == j { 0.04 } else { 0.01 };
        }
    }
    let cov_50 = CovarianceMatrix::from_flat(n_50, data_50).unwrap();
    let mu_50 = vec![0.0_f64; n_50];
    let w_50 = vec![1.0 / (n_50 as f64); n_50];
    c.bench_function("mc_var_10k_paths_50_assets", |b| {
        b.iter(|| {
            black_box(
                monte_carlo_var_es(
                    black_box(&mu_50),
                    black_box(&cov_50),
                    black_box(&w_50),
                    10_000,
                    0.99,
                    42,
                    None,
                )
                .unwrap(),
            )
        });
    });
}

criterion_group!(
    benches,
    bench_evaluate_approve_dense_1024,
    bench_evaluate_approve_sparse_1024,
    bench_evaluate_reject_position_limit,
    bench_evaluate_reduce_only,
    bench_evaluate_kill_switch_halted,
    bench_v02_hot_paths,
);
criterion_main!(benches);

fn build_single_line_orders(
    r_line: usize,
    alternating_sides: bool,
    fee_model: &dyn FeeModel,
) -> Vec<RestingOrderExposure> {
    (0..r_line)
        .map(|k| {
            let side = if alternating_sides && (k % 2 == 1) {
                Side::Sell
            } else {
                Side::Buy
            };
            resting_order_with_fee(
                0,
                side,
                5,
                100 + (k as u128),
                100,
                FeeTreatment::RestingFeesIncluded,
                fee_model,
            )
        })
        .collect()
}

fn line_resting_losses_at_mark(
    orders: &[RestingOrderExposure],
    inst: InstrumentId,
    mark: u128,
    fee_model: &dyn FeeModel,
) -> (i128, i128) {
    let mut frag_sum = 0_i128;
    let mut raw_pos_sum = 0_i128;
    for ord in orders {
        if ord.instrument_id != inst {
            continue;
        }
        let (fl, rl, _, _, _) = compute_order_risk_terms(
            ord.instrument_id,
            ord.kind,
            ord.side,
            ord.qty_lots,
            ord.limit_price_ticks,
            mark,
            mark,
            ord.lot_size,
            ord.contract_num,
            ord.contract_den,
            1,
            FeeTreatment::RestingFeesIncluded,
            fee_model,
        )
        .unwrap();
        frag_sum += fl;
        if rl > 0 {
            raw_pos_sum += rl;
        }
    }
    (frag_sum, raw_pos_sum)
}

#[allow(clippy::too_many_arguments)]
fn verify_flow_e_round_trip_mark_move(
    tiers: &LinearTierTable,
    prop_fee: &ProportionalFeeModel,
    pos: &[PositionEntry],
    rest: &[RestingOrderExposure],
    frag_100: i128,
    raw_100: i128,
    frag_101: i128,
    raw_101: i128,
) {
    let cand_at_100 = perp_order(0, Side::Buy, 5, 100);
    let cand_at_102 = perp_order(0, Side::Buy, 5, 102);

    let mut fresh_100 = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    fresh_100.rebuild(pos, rest, 1);
    let expected_100 = fresh_100
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 1, &cand_at_100, prop_fee, None)
        .unwrap();
    let expected_102 = fresh_100
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 1, &cand_at_102, prop_fee, None)
        .unwrap();

    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache.rebuild(pos, rest, 1);
    cache
        .on_mark_with_losses(InstrumentId(0), 101, 101, frag_101, raw_101)
        .unwrap();
    let overlay_100 = cache
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 1, &cand_at_100, prop_fee, None)
        .unwrap();
    assert_eq!(overlay_100, expected_100);
    let overlay_102 = cache
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 1, &cand_at_102, prop_fee, None)
        .unwrap();
    assert_eq!(overlay_102, expected_102);

    // Mirrored round-trip 101 -> 100 via on_mark_with_losses.
    cache
        .on_mark_with_losses(InstrumentId(0), 100, 100, frag_100, raw_100)
        .unwrap();
    let rt_mirrored = cache
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 1, &cand_at_100, prop_fee, None)
        .unwrap();
    assert_eq!(rt_mirrored, expected_100);

    // Unmirrored host slice return to 100 after on_mark_with_losses(101) (#120).
    cache
        .on_mark_with_losses(InstrumentId(0), 101, 101, frag_101, raw_101)
        .unwrap();
    let rt_unmirrored = cache
        .evaluate_candidate_versioned(1_000_000_000, pos, rest, 2, &cand_at_100, prop_fee, None)
        .unwrap();
    assert_eq!(rt_unmirrored, expected_100);
}

#[allow(clippy::too_many_arguments)]
fn bench_incremental_resting_index(
    c: &mut Criterion,
    tiers: &LinearTierTable,
    prop_fee: &ProportionalFeeModel,
    pos_100_10k: &[PositionEntry],
    rest_100_10k: &[RestingOrderExposure],
    pos_1000_100k: &[PositionEntry],
    rest_1000_100k: &[RestingOrderExposure],
) {
    // 1) Issue #119 (R7P-01 / R11): FIFO oldest-order remove_order on R_line = 1_000 & 10_000
    //    (remove tail + re-apply at head keeps true FIFO tail on every iteration), plus LIFO head comparison.
    let single_pos = [perp_pos(0, 10, 100)];
    for &(r_line, label) in &[
        (1_000_usize, "incremental_cache_remove_order_fifo_1000r"),
        (10_000_usize, "incremental_cache_remove_order_fifo_10000r"),
    ] {
        let orders = build_single_line_orders(r_line, false, prop_fee);
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity(r_line + 1);
        cache.rebuild(&single_pos, &orders, 1);
        let mut idx = 0_usize;
        c.bench_function(label, |b| {
            b.iter(|| {
                let ord = &orders[idx];
                idx += 1;
                if idx == r_line {
                    idx = 0;
                }
                cache.remove_order(black_box(ord)).unwrap();
                cache.apply_order(black_box(ord)).unwrap();
            });
        });
    }

    {
        let r_line = 10_000_usize;
        let orders = build_single_line_orders(r_line, false, prop_fee);
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity(r_line + 1);
        cache.rebuild(&single_pos, &orders, 1);
        let head_ord = &orders[r_line - 1];
        c.bench_function("incremental_cache_remove_order_lifo_10000r", |b| {
            b.iter(|| {
                cache.remove_order(black_box(head_ord)).unwrap();
                cache.apply_order(black_box(head_ord)).unwrap();
            });
        });
    }

    // 2) Issue #119 (R7P-01 / R11): FIFO oldest-order on_fill on R_line = 1_000 & 10_000
    //    (alternating Buy/Sell full fill at FIFO tail + re-apply at head keeps q_lots in {10, 15}).
    for &(r_line, label) in &[
        (1_000_usize, "incremental_cache_on_fill_fifo_1000r"),
        (10_000_usize, "incremental_cache_on_fill_fifo_10000r"),
    ] {
        let orders = build_single_line_orders(r_line, true, prop_fee);
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity(r_line + 1);
        cache.rebuild(&single_pos, &orders, 1);
        let mut idx = 0_usize;
        c.bench_function(label, |b| {
            b.iter(|| {
                let ord = &orders[idx];
                idx += 1;
                if idx == r_line {
                    idx = 0;
                }
                cache.on_fill(black_box(ord), None, 5).unwrap();
                cache.apply_order(black_box(ord)).unwrap();
            });
        });
    }

    // 3) Issue #119 (R7P-02 / #120): Flow E overlay after on_mark_with_losses & live mark ticks
    //    with R_line = 100 across (P=100, R=10_000) and (P=1_000, R=100_000).
    let (frag_10k_100, raw_10k_100) =
        line_resting_losses_at_mark(rest_100_10k, InstrumentId(0), 100, prop_fee);
    let (frag_10k_101, raw_10k_101) =
        line_resting_losses_at_mark(rest_100_10k, InstrumentId(0), 101, prop_fee);
    verify_flow_e_round_trip_mark_move(
        tiers,
        prop_fee,
        pos_100_10k,
        rest_100_10k,
        frag_10k_100,
        raw_10k_100,
        frag_10k_101,
        raw_10k_101,
    );

    let (frag_100k_100, raw_100k_100) =
        line_resting_losses_at_mark(rest_1000_100k, InstrumentId(0), 100, prop_fee);
    let (frag_100k_101, raw_100k_101) =
        line_resting_losses_at_mark(rest_1000_100k, InstrumentId(0), 101, prop_fee);
    verify_flow_e_round_trip_mark_move(
        tiers,
        prop_fee,
        pos_1000_100k,
        rest_1000_100k,
        frag_100k_100,
        raw_100k_100,
        frag_100k_101,
        raw_100k_101,
    );

    let cand_100 = perp_order(0, Side::Buy, 5, 100);
    let cand_102 = perp_order(0, Side::Buy, 5, 102);

    for &(label_after, label_live, pos, rest, frag_100, raw_100, frag_101, raw_101) in &[
        (
            "incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r",
            "incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r",
            pos_100_10k,
            rest_100_10k,
            frag_10k_100,
            raw_10k_100,
            frag_10k_101,
            raw_10k_101,
        ),
        (
            "incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r",
            "incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r",
            pos_1000_100k,
            rest_1000_100k,
            frag_100k_100,
            raw_100k_100,
            frag_100k_101,
            raw_100k_101,
        ),
    ] {
        let mut cache_after = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_after.rebuild(pos, rest, 1);
        cache_after
            .on_mark_with_losses(InstrumentId(0), 101, 101, frag_101, raw_101)
            .unwrap();
        let mut flip_after = false;
        c.bench_function(label_after, |b| {
            b.iter(|| {
                flip_after = !flip_after;
                let cand = if flip_after { &cand_100 } else { &cand_102 };
                black_box(
                    cache_after
                        .evaluate_candidate_versioned(
                            1_000_000_000,
                            pos,
                            rest,
                            1,
                            black_box(cand),
                            prop_fee,
                            None,
                        )
                        .unwrap(),
                )
            });
        });

        let mut cache_live = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_live.rebuild(pos, rest, 1);
        let mut flip_live = false;
        c.bench_function(label_live, |b| {
            b.iter(|| {
                flip_live = !flip_live;
                if flip_live {
                    cache_live
                        .on_mark_with_losses(InstrumentId(0), 101, 101, frag_101, raw_101)
                        .unwrap();
                    black_box(
                        cache_live
                            .evaluate_candidate_versioned(
                                1_000_000_000,
                                pos,
                                rest,
                                1,
                                black_box(&cand_100),
                                prop_fee,
                                None,
                            )
                            .unwrap(),
                    )
                } else {
                    cache_live
                        .on_mark_with_losses(InstrumentId(0), 100, 100, frag_100, raw_100)
                        .unwrap();
                    black_box(
                        cache_live
                            .evaluate_candidate_versioned(
                                1_000_000_000,
                                pos,
                                rest,
                                1,
                                black_box(&cand_102),
                                prop_fee,
                                None,
                            )
                            .unwrap(),
                    )
                }
            });
        });
    }

    // 4) Issue #118 / #119 (R7P-03): apply_order beyond initial rebuild size with reserve_resting_capacity.
    let pos_100: Vec<PositionEntry> = (0..100_u64).map(|id| perp_pos(id, 10, 100)).collect();
    let rest_1k: Vec<RestingOrderExposure> = (0..1_000)
        .map(|k| {
            resting_order_with_fee(
                (k % 100) as u64,
                Side::Buy,
                5,
                100 + ((k / 100) as u128),
                100,
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            )
        })
        .collect();
    let extra_9k: Vec<RestingOrderExposure> = (0..9_000)
        .map(|k| {
            resting_order_with_fee(
                (k % 100) as u64,
                Side::Buy,
                5,
                200 + ((k / 100) as u128),
                100,
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            )
        })
        .collect();

    {
        let mut cache_steady = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_steady.reserve_resting_capacity(10_000);
        cache_steady.rebuild(&pos_100, &rest_1k, 1);
        for ord in &extra_9k[..8_000] {
            cache_steady.apply_order(ord).unwrap();
        }
        let mut idx = 0_usize;
        c.bench_function(
            "incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k",
            |b| {
                b.iter(|| {
                    let ord = &extra_9k[8_000 + idx];
                    idx += 1;
                    if idx == 1_000 {
                        idx = 0;
                    }
                    cache_steady.apply_order(black_box(ord)).unwrap();
                    cache_steady.remove_order(black_box(ord)).unwrap();
                });
            },
        );
    }

    {
        let mut cache_burst = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_burst.reserve_resting_capacity(10_000);
        c.bench_function(
            "incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        cache_burst.rebuild(&pos_100, &rest_1k, 1);
                        let t0 = std::time::Instant::now();
                        for ord in &extra_9k {
                            cache_burst.apply_order(black_box(ord)).unwrap();
                        }
                        total += t0.elapsed();
                        black_box(&cache_burst);
                    }
                    total
                });
            },
        );
    }

    // 5) Issue #127 (R8P-02): 1_000 same-price 1-lot orders (Buy 1 @ 90) at distinct placement marks
    // on an open-position line (`single_pos` sets the line mark; mixed marks on position-less lines
    // deterministically use lexicographic max per #135).
    {
        let k_orders = 1_000_usize;
        let same_shape_orders: Vec<RestingOrderExposure> = (0..k_orders)
            .map(|k| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    100 + (k as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut cache_ops = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_ops.reserve_resting_capacity(k_orders + 1);
        cache_ops.rebuild(&single_pos, &same_shape_orders, 1);
        let mut idx = 0_usize;
        c.bench_function(
            "incremental_cache_same_shape_distinct_marks_remove_apply_1000r",
            |b| {
                b.iter(|| {
                    let ord = &same_shape_orders[idx];
                    idx += 1;
                    if idx == k_orders {
                        idx = 0;
                    }
                    cache_ops.remove_order(black_box(ord)).unwrap();
                    cache_ops.apply_order(black_box(ord)).unwrap();
                });
            },
        );

        let mut cache_reb = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_reb.reserve_resting_capacity(k_orders);
        let mut ver = 1_u64;
        c.bench_function(
            "incremental_cache_same_shape_distinct_marks_rebuild_1000r",
            |b| {
                b.iter(|| {
                    ver = ver.wrapping_add(1);
                    cache_reb.rebuild(black_box(&single_pos), black_box(&same_shape_orders), ver);
                    black_box(&cache_reb);
                });
            },
        );
    }

    // 6) Issue #128 (R8P-04): rebuild(P=10, R=100) after reserve_resting_capacity(1_000_000).
    {
        let pos_10: Vec<PositionEntry> = (0..10_u64).map(|id| perp_pos(id, 10, 100)).collect();
        let rest_100: Vec<RestingOrderExposure> = (0..100_usize)
            .map(|k| {
                resting_order_with_fee(
                    (k % 10) as u64,
                    Side::Buy,
                    1,
                    90 + ((k / 10) as u128),
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut cache_sparse = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_sparse.reserve_resting_capacity(1_000_000);
        cache_sparse.rebuild(&pos_10, &rest_100, 1);
        let mut ver = 2_u64;
        c.bench_function(
            "incremental_cache_rebuild_10p_100r_after_1m_reserved",
            |b| {
                b.iter(|| {
                    ver = ver.wrapping_add(1);
                    cache_sparse.rebuild(black_box(&pos_10), black_box(&rest_100), ver);
                    black_box(&cache_sparse);
                });
            },
        );
    }

    // 7) Issue #128 / #134 (R9P-01 / N9-02): FIRST rebuild(P=10, R=100) after 100k live orders
    // were cancelled down to 100 (leaving 99,900 freed tombstones in `resting_arena`).
    {
        let pos_10: Vec<PositionEntry> = (0..10_u64).map(|id| perp_pos(id, 10, 100)).collect();
        let rest_100k: Vec<RestingOrderExposure> = (0..100_000_usize)
            .map(|k| {
                resting_order_with_fee(
                    (k % 10) as u64,
                    Side::Buy,
                    1,
                    90 + ((k / 10) as u128),
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let rest_100 = &rest_100k[..100];
        let mut cache_mass_cancel = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        let mut ver = 1_u64;
        let mut group = c.benchmark_group("incremental_cache_mass_cancel");
        group.sample_size(10);
        group.warm_up_time(std::time::Duration::from_millis(1));
        group.measurement_time(std::time::Duration::from_millis(1));
        group.bench_function(
            "incremental_cache_rebuild_10p_100r_after_100k_cancelled_to_100",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver = ver.wrapping_add(1);
                        cache_mass_cancel.rebuild(&pos_10, &rest_100k, ver);
                        for ord in &rest_100k[100..] {
                            cache_mass_cancel.remove_order(ord).unwrap();
                        }
                        ver = ver.wrapping_add(1);
                        let t0 = std::time::Instant::now();
                        cache_mass_cancel.rebuild(black_box(&pos_10), black_box(rest_100), ver);
                        total += t0.elapsed();
                        black_box(&cache_mass_cancel);
                    }
                    total
                });
            },
        );
        group.finish();
    }

    // 8) Issue #138 (N10-01): Flow-E tick (`on_mark_with_losses` + `ack_state_version` +
    // `remove_order` + `apply_order`) with identical records after `2N` ticks, N = 1k and 10k.
    for &(n, label) in &[
        (
            1_000_usize,
            "incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_1000r",
        ),
        (
            10_000_usize,
            "incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_10000r",
        ),
    ] {
        let ord = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            90,
            100,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let resting = vec![ord; n];
        let frag_sum = ord.frag_loss_quanta * (n as i128);
        let raw_sum = ord.raw_loss_quanta.max(0) * (n as i128);
        let mut cache_n10 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_n10.reserve_resting_capacity(n + 2);
        cache_n10.rebuild(&single_pos, &resting, 1);
        let mut ver = 1_u64;
        for _ in 0..(2 * n) {
            ver = ver.wrapping_add(1);
            cache_n10
                .on_mark_with_losses(InstrumentId(0), 100, 100, frag_sum, raw_sum)
                .unwrap();
            cache_n10.ack_state_version(ver);
            cache_n10.remove_order(&ord).unwrap();
            cache_n10.apply_order(&ord).unwrap();
        }
        c.bench_function(label, |b| {
            b.iter(|| {
                ver = ver.wrapping_add(1);
                cache_n10
                    .on_mark_with_losses(InstrumentId(0), 100, 100, frag_sum, raw_sum)
                    .unwrap();
                cache_n10.ack_state_version(ver);
                cache_n10.remove_order(black_box(&ord)).unwrap();
                cache_n10.apply_order(black_box(&ord)).unwrap();
            });
        });
    }

    // 9) Issue #139 (N10-02): position-less top-mark cancel/replace & higher-mark `on_fill`
    // at K = 1k and 10k.
    for &(k, top_label, fill_label) in &[
        (
            1_000_usize,
            "incremental_cache_positionless_top_mark_cancel_replace_1000r",
            "incremental_cache_positionless_higher_mark_on_fill_1000r",
        ),
        (
            10_000_usize,
            "incremental_cache_positionless_top_mark_cancel_replace_10000r",
            "incremental_cache_positionless_higher_mark_on_fill_10000r",
        ),
    ] {
        let posless_orders: Vec<RestingOrderExposure> = (0..k)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    100 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let top_ord = *posless_orders.last().unwrap();
        let mut cache_top = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_top.reserve_resting_capacity(k + 2);
        cache_top.rebuild(&[], &posless_orders, 1);
        c.bench_function(top_label, |b| {
            b.iter(|| {
                cache_top.remove_order(black_box(&top_ord)).unwrap();
                cache_top.apply_order(black_box(&top_ord)).unwrap();
            });
        });

        let spot_base = RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Sell,
            qty_lots: 2,
            limit_price_ticks: 90,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            res_excluded: false,
            res_quanta: 0,
        };
        let spot_orders: Vec<RestingOrderExposure> = (0..k)
            .map(|i| RestingOrderExposure {
                mark_price_ticks: 100 + (i as u128),
                index_price_ticks: 100 + (i as u128),
                ..spot_base
            })
            .collect();
        let top_spot_mark = 100 + (k as u128);
        let spot_x = RestingOrderExposure {
            mark_price_ticks: top_spot_mark,
            index_price_ticks: top_spot_mark,
            ..spot_base
        };
        let spot_x_prime = RestingOrderExposure {
            qty_lots: 1,
            mark_price_ticks: top_spot_mark + 1,
            index_price_ticks: top_spot_mark + 1,
            ..spot_base
        };
        let mut cache_fill = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_fill.reserve_resting_capacity(k + 4);
        cache_fill.rebuild(&[], &spot_orders, 1);
        c.bench_function(fill_label, |b| {
            b.iter(|| {
                cache_fill.apply_order(black_box(&spot_x)).unwrap();
                cache_fill
                    .on_fill(black_box(&spot_x), Some(black_box(&spot_x_prime)), 1)
                    .unwrap();
                cache_fill.remove_order(black_box(&spot_x_prime)).unwrap();
            });
        });
    }

    // 9b) Issue #146 / #149 (N11-01 / N11-02 / N11-05):
    // - T1: remove_position on K=10k distinct-mark line (after on_position_entry)
    // - F1: fill through flat (pos_count==0, q_lots: 0 -> -1 -> 0) on K=10k distinct-mark line
    // - Warm rebuild of 100k and 1M position-less distinct-mark orders across 1,000 lines
    {
        let k = 10_000_usize;
        let mut posless_10k: Vec<RestingOrderExposure> = (0..k)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    80,
                    100 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let pos_top = PositionEntry {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 5,
            basis_quanta: 0,
            mark_price_ticks: 100 + (k as u128) - 1,
            index_price_ticks: 100 + (k as u128) - 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        };
        let mut cache_t1 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_t1.reserve_resting_capacity(k + 4);
        cache_t1.rebuild(&[], &posless_10k, 1);
        c.bench_function(
            "incremental_cache_positionless_remove_position_10000r",
            |b| {
                b.iter(|| {
                    cache_t1.on_position_entry(black_box(&pos_top)).unwrap();
                    cache_t1
                        .remove_position(black_box(InstrumentId(0)))
                        .unwrap();
                });
            },
        );

        let work_sell = resting_order_with_fee(
            0,
            Side::Sell,
            1,
            110,
            95,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let work_buy = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            90,
            95,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        posless_10k.push(work_sell);
        posless_10k.push(work_buy);
        let mut cache_f1 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_f1.reserve_resting_capacity(k + 8);
        cache_f1.rebuild(&[], &posless_10k, 1);
        c.bench_function(
            "incremental_cache_positionless_fill_through_flat_10000r",
            |b| {
                b.iter(|| {
                    cache_f1.on_fill(black_box(&work_sell), None, 1).unwrap();
                    cache_f1.on_fill(black_box(&work_buy), None, 1).unwrap();
                    cache_f1.apply_order(black_box(&work_sell)).unwrap();
                    cache_f1.apply_order(black_box(&work_buy)).unwrap();
                });
            },
        );

        let orders_100k: Vec<RestingOrderExposure> = (0..100_000_usize)
            .map(|i| {
                resting_order_with_fee(
                    (i % 1_000) as u64,
                    Side::Buy,
                    1,
                    90,
                    100 + ((i / 1_000) as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut cache_100k = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_100k.rebuild(&[], &orders_100k, 1);
        let mut ver_100k = 2_u64;
        let mut group_100k = c.benchmark_group("incremental_cache_posless_distinct_rebuild_100k");
        group_100k.sample_size(10);
        group_100k.warm_up_time(std::time::Duration::from_millis(1));
        group_100k.measurement_time(std::time::Duration::from_millis(1));
        group_100k.bench_function(
            "incremental_cache_rebuild_positionless_distinct_marks_100k",
            |b| {
                b.iter(|| {
                    ver_100k = ver_100k.wrapping_add(1);
                    cache_100k.rebuild(&[], black_box(&orders_100k), ver_100k);
                });
            },
        );
        group_100k.finish();

        let orders_1m: Vec<RestingOrderExposure> = (0..1_000_000_usize)
            .map(|i| {
                resting_order_with_fee(
                    (i % 1_000) as u64,
                    Side::Buy,
                    1,
                    90,
                    100 + ((i / 1_000) as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut cache_1m = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_1m.rebuild(&[], &orders_1m, 1);
        let mut ver_1m = 2_u64;
        let mut group_1m = c.benchmark_group("incremental_cache_posless_distinct_rebuild_1m");
        group_1m.sample_size(10);
        group_1m.warm_up_time(std::time::Duration::from_millis(1));
        group_1m.measurement_time(std::time::Duration::from_millis(1));
        group_1m.bench_function(
            "incremental_cache_rebuild_positionless_distinct_marks_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_1m = ver_1m.wrapping_add(1);
                        let t0 = std::time::Instant::now();
                        cache_1m.rebuild(&[], black_box(&orders_1m), ver_1m);
                        total += t0.elapsed();
                        black_box(&cache_1m);
                    }
                    total
                });
            },
        );
        group_1m.finish();
    }

    // 10) Issue #140 (N10-03): FIRST `rebuild(P=0, R=100)` after mass-cancelling `L_peak = 10,000`
    // position-less lines (10 orders each).
    {
        let l_peak = 10_000_usize;
        let mut peak_posless = Vec::with_capacity(l_peak * 10);
        for inst in 0..l_peak {
            for j in 0..10_u128 {
                peak_posless.push(resting_order_with_fee(
                    inst as u64,
                    Side::Buy,
                    1,
                    90 + j,
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                ));
            }
        }
        let small_posless: Vec<RestingOrderExposure> = (0..100_usize)
            .map(|k| {
                resting_order_with_fee(
                    (k % 10) as u64,
                    Side::Buy,
                    1,
                    90 + ((k / 10) as u128),
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut cache_lpeak = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        let mut ver = 1_u64;
        let mut group = c.benchmark_group("incremental_cache_posless_mass_cancel");
        group.sample_size(10);
        group.warm_up_time(std::time::Duration::from_millis(1));
        group.measurement_time(std::time::Duration::from_millis(1));
        group.bench_function(
            "incremental_cache_rebuild_posless_100r_after_10k_lines_cancelled",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver = ver.wrapping_add(1);
                        cache_lpeak.rebuild(&[], &peak_posless, ver);
                        for ord in &peak_posless {
                            cache_lpeak.remove_order(ord).unwrap();
                        }
                        for ord in &small_posless {
                            cache_lpeak.apply_order(ord).unwrap();
                        }
                        ver = ver.wrapping_add(1);
                        let t0 = std::time::Instant::now();
                        cache_lpeak.rebuild(&[], black_box(&small_posless), ver);
                        total += t0.elapsed();
                        black_box(&cache_lpeak);
                    }
                    total
                });
            },
        );
        group.finish();
    }

    // 11) Issue #141 (N10-03): 2,000 pre-sync shape-matched removals on a dirty line with 2,000
    // post-sync same-shape members.
    {
        let n_pre = 2_000_usize;
        let m_post = 2_000_usize;
        let pre_orders: Vec<RestingOrderExposure> = (0..n_pre)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    100 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let post_orders: Vec<RestingOrderExposure> = (0..m_post)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    50_000 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let synced_ord = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            90,
            200,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let synced_frag = synced_ord.frag_loss_quanta * (n_pre as i128);
        let synced_raw = synced_ord.raw_loss_quanta.max(0) * (n_pre as i128);
        let mut cache_shape = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_shape.reserve_resting_capacity(n_pre + m_post + 4);
        let mut ver = 1_u64;
        let mut group = c.benchmark_group("incremental_cache_dirty_shape_removals");
        group.sample_size(10);
        group.warm_up_time(std::time::Duration::from_millis(1));
        group.measurement_time(std::time::Duration::from_millis(1));
        group.bench_function(
            "incremental_cache_dirty_same_shape_pre_sync_removals_2k_2k",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver = ver.wrapping_add(1);
                        cache_shape.rebuild(&single_pos, &pre_orders, ver);
                        cache_shape
                            .on_mark_with_losses(InstrumentId(0), 200, 200, synced_frag, synced_raw)
                            .unwrap();
                        for ord in &post_orders {
                            cache_shape.apply_order(ord).unwrap();
                        }
                        let t0 = std::time::Instant::now();
                        for _ in 0..n_pre {
                            cache_shape.remove_order(black_box(&synced_ord)).unwrap();
                        }
                        total += t0.elapsed();
                        black_box(&cache_shape);
                    }
                    total
                });
            },
        );
        group.finish();
    }

    // 12) Issues #139 (R12-01) & #152 (N12-01 / N12-03):
    // - Uniform 10k distinct-limit book + quote above (posless and positioned)
    // - Flow-E tick with early-priced quote on positioned 10k book
    // - First + second top-mark cancel after ascending 100k distinct-mark rebuild
    {
        let k = 10_000_usize;
        let uniform_10k: Vec<RestingOrderExposure> = (0..k)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    1 + (i as u128),
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let quote_hi = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            60,
            101,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );

        let mut cache_ub_posless = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_ub_posless.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_ub_posless.rebuild(&[], &uniform_10k, 1);
        c.bench_function(
            "incremental_cache_uniform_book_high_quote_posless_10000r",
            |b| {
                b.iter(|| {
                    cache_ub_posless.apply_order(black_box(&quote_hi)).unwrap();
                    cache_ub_posless.remove_order(black_box(&quote_hi)).unwrap();
                });
            },
        );

        let mut cache_ub_pos = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_ub_pos.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_ub_pos.rebuild(&single_pos, &uniform_10k, 1);
        c.bench_function(
            "incremental_cache_uniform_book_high_quote_positioned_10000r",
            |b| {
                b.iter(|| {
                    cache_ub_pos.apply_order(black_box(&quote_hi)).unwrap();
                    cache_ub_pos.remove_order(black_box(&quote_hi)).unwrap();
                });
            },
        );

        let frag_sum: i128 = uniform_10k.iter().map(|o| o.frag_loss_quanta).sum();
        let raw_sum: i128 = uniform_10k.iter().map(|o| o.raw_loss_quanta.max(0)).sum();
        let mut cache_flow_e_q = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_flow_e_q.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_flow_e_q.rebuild(&single_pos, &uniform_10k, 1);
        let mut ver = 1_u64;
        c.bench_function(
            "incremental_cache_flow_e_early_quote_positioned_10000r",
            |b| {
                b.iter(|| {
                    ver = ver.wrapping_add(1);
                    cache_flow_e_q
                        .on_mark_with_losses(InstrumentId(0), 100, 100, frag_sum, raw_sum)
                        .unwrap();
                    cache_flow_e_q.ack_state_version(ver);
                    cache_flow_e_q.apply_order(black_box(&quote_hi)).unwrap();
                    cache_flow_e_q.remove_order(black_box(&quote_hi)).unwrap();
                });
            },
        );

        let mut cache_p2 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_p2.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_p2.rebuild(&single_pos, &uniform_10k, 1);
        c.bench_function(
            "incremental_cache_uniform_book_quote_close_position_p2_10000r",
            |b| {
                b.iter(|| {
                    cache_p2.apply_order(black_box(&quote_hi)).unwrap();
                    cache_p2.remove_position(InstrumentId(0)).unwrap();
                    cache_p2.remove_order(black_box(&quote_hi)).unwrap();
                    cache_p2
                        .on_position_entry(black_box(&single_pos[0]))
                        .unwrap();
                });
            },
        );

        let quote_sell_hi = resting_order_with_fee(
            0,
            Side::Sell,
            1,
            140,
            101,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let mut init_p3 = uniform_10k.clone();
        init_p3.push(quote_hi);
        let mut cache_p3 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_p3.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_p3.rebuild(&[], &init_p3, 1);
        c.bench_function(
            "incremental_cache_uniform_book_fill_roundtrip_p3_10000r",
            |b| {
                b.iter(|| {
                    cache_p3.on_fill(black_box(&quote_hi), None, 1).unwrap();
                    cache_p3.apply_order(black_box(&quote_sell_hi)).unwrap();
                    cache_p3
                        .on_fill(black_box(&quote_sell_hi), None, 1)
                        .unwrap();
                    cache_p3.apply_order(black_box(&quote_hi)).unwrap();
                });
            },
        );

        // Issue #160 (R14-03): Z1 closing fill (q: +1 -> 0) and Z3 remove_position with an
        // off-mark quote placed while positioned still resting on a K=10,000 uniform line.
        let z1_x0 = resting_order_with_fee(
            0,
            Side::Sell,
            1_000_000_000,
            200,
            100,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let z1_y0 = resting_order_with_fee(
            0,
            Side::Buy,
            1_000_000_000,
            95,
            100,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let mut z1_init = uniform_10k.clone();
        z1_init.push(z1_x0);
        z1_init.push(z1_y0);
        let mut cache_z1 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_z1.reserve_resting_capacity_with_mark_pairs(k + 16, 16);
        cache_z1.rebuild(&[], &z1_init, 1);
        let mut z1_x = z1_x0;
        let mut z1_y = z1_y0;

        let mut cache_z3 = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_z3.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
        cache_z3.rebuild(&[], &uniform_10k, 1);

        let mut group_z = c.benchmark_group("incremental_cache_z1_z3_position_close_10000r");
        group_z.sample_size(30);
        group_z.warm_up_time(std::time::Duration::from_millis(20));
        group_z.measurement_time(std::time::Duration::from_millis(100));
        group_z.bench_function(
            "incremental_cache_z1_quote_while_positioned_closing_fill_10000r",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        if z1_x.qty_lots <= 2 || z1_y.qty_lots <= 2 {
                            cache_z1.remove_order(&z1_x).unwrap();
                            cache_z1.remove_order(&z1_y).unwrap();
                            z1_x = z1_x0;
                            z1_y = z1_y0;
                            cache_z1.apply_order(&z1_x).unwrap();
                            cache_z1.apply_order(&z1_y).unwrap();
                        }
                        let ny = resting_order_with_fee(
                            0,
                            Side::Buy,
                            z1_y.qty_lots - 1,
                            95,
                            100,
                            FeeTreatment::RestingFeesIncluded,
                            prop_fee,
                        );
                        cache_z1.on_fill(&z1_y, Some(&ny), 1).unwrap();
                        z1_y = ny;
                        cache_z1.apply_order(&quote_hi).unwrap();
                        let nx = resting_order_with_fee(
                            0,
                            Side::Sell,
                            z1_x.qty_lots - 1,
                            200,
                            100,
                            FeeTreatment::RestingFeesIncluded,
                            prop_fee,
                        );
                        let t0 = std::time::Instant::now();
                        cache_z1
                            .on_fill(black_box(&z1_x), Some(black_box(&nx)), 1)
                            .unwrap();
                        total += t0.elapsed();
                        z1_x = nx;
                        cache_z1.remove_order(&quote_hi).unwrap();
                        black_box(&cache_z1);
                    }
                    total
                });
            },
        );
        group_z.bench_function(
            "incremental_cache_z3_quote_while_positioned_remove_position_10000r",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        cache_z3.on_position_entry(&single_pos[0]).unwrap();
                        cache_z3.apply_order(&quote_hi).unwrap();
                        let t0 = std::time::Instant::now();
                        cache_z3
                            .remove_position(black_box(InstrumentId(0)))
                            .unwrap();
                        total += t0.elapsed();
                        cache_z3.remove_order(&quote_hi).unwrap();
                        black_box(&cache_z3);
                    }
                    total
                });
            },
        );
        group_z.finish();

        let k_100k = 100_000_usize;
        let asc_100k: Vec<RestingOrderExposure> = (0..k_100k)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    100 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let scr_100k: Vec<RestingOrderExposure> = (0..k_100k)
            .map(|i| asc_100k[(i.wrapping_mul(2_654_435_761)) % k_100k])
            .collect();
        let top1 = asc_100k[k_100k - 1];
        let top2 = asc_100k[k_100k - 2];
        let mut cache_top_100k = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_top_100k.reserve_resting_capacity(k_100k + 4);
        let mut ver_100k = 1_u64;
        let mut group_top =
            c.benchmark_group("incremental_cache_first_and_second_top_cancel_100kr");
        group_top.sample_size(10);
        group_top.warm_up_time(std::time::Duration::from_millis(1));
        group_top.measurement_time(std::time::Duration::from_millis(1));
        group_top.bench_function(
            "incremental_cache_first_and_second_top_cancel_after_rebuild_100kr",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_100k = ver_100k.wrapping_add(1);
                        cache_top_100k.rebuild(&[], &asc_100k, ver_100k);
                        let t0 = std::time::Instant::now();
                        cache_top_100k.remove_order(black_box(&top1)).unwrap();
                        cache_top_100k.remove_order(black_box(&top2)).unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_100k);
                    }
                    total
                });
            },
        );
        group_top.bench_function(
            "incremental_cache_first_and_second_top_cancel_unreserved_100kr",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let mut cold = IncrementalAccountCache::new(
                            AccountId(1),
                            FillSubsetSemantics::WorstCaseFillSubset,
                            FeeTreatment::RestingFeesIncluded,
                            tiers.clone(),
                        )
                        .unwrap();
                        cold.rebuild(&[], &asc_100k, 1);
                        let t0 = std::time::Instant::now();
                        cold.remove_order(black_box(&top1)).unwrap();
                        cold.remove_order(black_box(&top2)).unwrap();
                        total += t0.elapsed();
                        black_box(&cold);
                    }
                    total
                });
            },
        );
        group_top.bench_function(
            "incremental_cache_first_top_cancel_scrambled_reserved_100kr",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_100k = ver_100k.wrapping_add(1);
                        cache_top_100k.rebuild(&[], &scr_100k, ver_100k);
                        let t0 = std::time::Instant::now();
                        cache_top_100k.remove_order(black_box(&top1)).unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_100k);
                    }
                    total
                });
            },
        );
        group_top.finish();

        let k_1m = 1_000_000_usize;
        let asc_1m: Vec<RestingOrderExposure> = (0..k_1m)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    100 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let scr_1m: Vec<RestingOrderExposure> = (0..k_1m)
            .map(|i| asc_1m[(i.wrapping_mul(2_654_435_761)) % k_1m])
            .collect();
        let top1_1m = asc_1m[k_1m - 1];
        let splitmix_bench = |mut x: u64| -> u64 {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        let random_wide_1m: Vec<RestingOrderExposure> = (0..k_1m)
            .map(|i| {
                let mark = if i == k_1m - 1 {
                    100 + (1_u128 << 40)
                } else {
                    100 + u128::from(splitmix_bench(i as u64) & ((1_u64 << 40) - 1))
                };
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    mark,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let top1_random_wide_1m = random_wide_1m[k_1m - 1];
        let mut outlier_1m: Vec<RestingOrderExposure> = (0..k_1m)
            .map(|i| {
                let key = (i.wrapping_mul(2_654_435_761)) % k_1m;
                let mark = if i == 0 {
                    1
                } else {
                    (1_u128 << 43) + (key as u128)
                };
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    mark,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let top1_outlier_1m = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            90,
            (1_u128 << 43) + (k_1m as u128),
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        outlier_1m.push(top1_outlier_1m);
        let mut cache_top_1m = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache_top_1m.reserve_resting_capacity(k_1m + 4);
        let mut ver_1m = 1_u64;
        let mut group_top_1m = c.benchmark_group("incremental_cache_first_top_cancel_1m");
        group_top_1m.sample_size(10);
        group_top_1m.warm_up_time(std::time::Duration::from_millis(1));
        group_top_1m.measurement_time(std::time::Duration::from_millis(1));
        group_top_1m.bench_function(
            "incremental_cache_first_top_cancel_after_rebuild_reserved_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_1m = ver_1m.wrapping_add(1);
                        cache_top_1m.rebuild(&[], &asc_1m, ver_1m);
                        let t0 = std::time::Instant::now();
                        cache_top_1m.remove_order(black_box(&top1_1m)).unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_1m);
                    }
                    total
                });
            },
        );
        group_top_1m.bench_function(
            "incremental_cache_first_top_cancel_after_rebuild_scrambled_reserved_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_1m = ver_1m.wrapping_add(1);
                        cache_top_1m.rebuild(&[], &scr_1m, ver_1m);
                        let t0 = std::time::Instant::now();
                        cache_top_1m.remove_order(black_box(&top1_1m)).unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_1m);
                    }
                    total
                });
            },
        );
        group_top_1m.bench_function(
            "incremental_cache_first_top_cancel_after_rebuild_random_wide_reserved_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_1m = ver_1m.wrapping_add(1);
                        cache_top_1m.rebuild(&[], &random_wide_1m, ver_1m);
                        let t0 = std::time::Instant::now();
                        cache_top_1m
                            .remove_order(black_box(&top1_random_wide_1m))
                            .unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_1m);
                    }
                    total
                });
            },
        );
        group_top_1m.bench_function(
            "incremental_cache_first_top_cancel_after_rebuild_outlier_reserved_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_1m = ver_1m.wrapping_add(1);
                        cache_top_1m.rebuild(&[], &outlier_1m, ver_1m);
                        let t0 = std::time::Instant::now();
                        cache_top_1m
                            .remove_order(black_box(&top1_outlier_1m))
                            .unwrap();
                        total += t0.elapsed();
                        black_box(&cache_top_1m);
                    }
                    total
                });
            },
        );
        group_top_1m.bench_function(
            "incremental_cache_first_top_cancel_after_rebuild_unreserved_1m",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let mut cold = IncrementalAccountCache::new(
                            AccountId(1),
                            FillSubsetSemantics::WorstCaseFillSubset,
                            FeeTreatment::RestingFeesIncluded,
                            tiers.clone(),
                        )
                        .unwrap();
                        cold.rebuild(&[], &asc_1m, 1);
                        let t0 = std::time::Instant::now();
                        cold.remove_order(black_box(&top1_1m)).unwrap();
                        total += t0.elapsed();
                        black_box(&cold);
                    }
                    total
                });
            },
        );
        group_top_1m.finish();
    }

    // 13) Issue #155 (R13-01): Q6 trending anchor cancel (K=100k falling churn) and Q1b
    //     anchor + B=10k falling-mark burst on both position-less (O(log D) AVL) and positioned
    //     (O(1) deferred) lines.
    {
        let k_q6 = 100_000_usize;
        let q6_anchor = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            50,
            10_000_000,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let q6_base: Vec<RestingOrderExposure> = (0..k_q6)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    50 + ((i % 64) as u128),
                    5_000_000,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();

        let mut group_q6 = c.benchmark_group("incremental_cache_trending_anchor_cancel_100kr");
        group_q6.sample_size(10);
        group_q6.warm_up_time(std::time::Duration::from_micros(50));
        group_q6.measurement_time(std::time::Duration::from_micros(50));
        for (bench_name, positioned) in [
            (
                "incremental_cache_trending_anchor_cancel_posless_100kr",
                false,
            ),
            (
                "incremental_cache_trending_anchor_cancel_positioned_100kr",
                true,
            ),
        ] {
            let mut template_q6 = IncrementalAccountCache::new(
                AccountId(1),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::RestingFeesIncluded,
                tiers.clone(),
            )
            .unwrap();
            template_q6.reserve_resting_capacity(k_q6 + k_q6 + 16);
            let mut live = q6_base.clone();
            if positioned {
                template_q6.rebuild(&single_pos, &live, 1);
            } else {
                template_q6.rebuild(&[], &live, 1);
            }
            template_q6.apply_order(&q6_anchor).unwrap();
            let mut cur_mark = 4_999_999_u128;
            for (step, slot) in live.iter_mut().enumerate() {
                template_q6.remove_order(slot).unwrap();
                let next_ord = resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    50 + ((step % 64) as u128),
                    cur_mark,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                );
                cur_mark -= 1;
                template_q6.apply_order(&next_ord).unwrap();
                *slot = next_ord;
            }
            let mut work_q6 = template_q6.clone();
            group_q6.bench_function(bench_name, |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        work_q6.clone_from(&template_q6);
                        let t0 = std::time::Instant::now();
                        work_q6.remove_order(black_box(&q6_anchor)).unwrap();
                        total += t0.elapsed();
                        black_box(&work_q6);
                    }
                    total
                });
            });
        }
        group_q6.finish();

        let b_q1b = 10_000_usize;
        let q1b_anchor = resting_order_with_fee(
            0,
            Side::Buy,
            1,
            60,
            10_000_000,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let q1b_falling: Vec<RestingOrderExposure> = (0..b_q1b)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    60,
                    9_000_000 - (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut group_q1b = c.benchmark_group("incremental_cache_q1b_anchor_falling_burst_10kr");
        group_q1b.sample_size(10);
        group_q1b.warm_up_time(std::time::Duration::from_micros(50));
        group_q1b.measurement_time(std::time::Duration::from_micros(50));
        for (bench_name, positioned) in [
            (
                "incremental_cache_q1b_anchor_falling_burst_posless_10kr",
                false,
            ),
            (
                "incremental_cache_q1b_anchor_falling_burst_positioned_10kr",
                true,
            ),
        ] {
            let mut cache_q1b = IncrementalAccountCache::new(
                AccountId(1),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::RestingFeesIncluded,
                tiers.clone(),
            )
            .unwrap();
            cache_q1b.reserve_resting_capacity(b_q1b + 16);
            let mut ver_q1b = 1_u64;
            group_q1b.bench_function(bench_name, |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        ver_q1b = ver_q1b.wrapping_add(1);
                        if positioned {
                            cache_q1b.rebuild(&single_pos, &[q1b_anchor], ver_q1b);
                        } else {
                            cache_q1b.rebuild(&[], &[q1b_anchor], ver_q1b);
                        }
                        for ord in &q1b_falling {
                            cache_q1b.apply_order(black_box(ord)).unwrap();
                        }
                        let t0 = std::time::Instant::now();
                        cache_q1b.remove_order(black_box(&q1b_anchor)).unwrap();
                        total += t0.elapsed();
                        black_box(&cache_q1b);
                    }
                    total
                });
            });
        }
        group_q1b.finish();
    }

    // 14) Issue #166 (N15-P01 M2 / R16-P02): positioned line with K=10k uniform + 10k / 100k
    //     distinct quotes followed by `on_mark_with_losses`, comparing single-line bulk reset
    //     (Tier 1) vs cold-arena multi-line zero-hash fast mark free.
    {
        let mut evict_buf = vec![0_u64; 8 * 1024 * 1024]; // 64 MiB L1/L2/SLC eviction buffer
        let mut evict_caches = || {
            let mut acc = 0_u64;
            for i in (0..evict_buf.len()).step_by(8) {
                evict_buf[i] = evict_buf[i].wrapping_add(1);
                acc ^= evict_buf[i];
            }
            black_box(acc);
        };

        let k_m2 = 10_000_usize;
        let m2_uniform: Vec<RestingOrderExposure> = (0..k_m2)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    1 + (i as u128),
                    100,
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let m2_quotes: Vec<RestingOrderExposure> = (0..k_m2)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    101 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let m2_line1_base = resting_order_with_fee(
            1,
            Side::Buy,
            1,
            90,
            200,
            FeeTreatment::RestingFeesIncluded,
            prop_fee,
        );
        let m2_line1_quotes: Vec<RestingOrderExposure> = (0..15_usize)
            .map(|i| {
                resting_order_with_fee(
                    1,
                    Side::Buy,
                    1,
                    90,
                    201 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let pos_multi = [single_pos[0], perp_pos(1, 10, 200)];

        let mut template_single = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        template_single.reserve_resting_capacity(2 * k_m2 + 16);
        template_single.rebuild(&single_pos, &m2_uniform, 1);
        for ord in &m2_quotes {
            template_single.apply_order(ord).unwrap();
        }
        let mut work_single = template_single.clone();

        let mut template_multi = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        template_multi.reserve_resting_capacity(2 * k_m2 + 32);
        let mut init_multi = m2_uniform.clone();
        init_multi.push(m2_line1_base);
        template_multi.rebuild(&pos_multi, &init_multi, 1);
        for ord in &m2_quotes {
            template_multi.apply_order(ord).unwrap();
        }
        for ord in &m2_line1_quotes {
            template_multi.apply_order(ord).unwrap();
        }
        const POOL_10K: usize = 8;
        let mut pool_multi_10k: Vec<IncrementalAccountCache> =
            (0..POOL_10K).map(|_| template_multi.clone()).collect();
        let mut pool_10k_idx = 0_usize;

        let mut group_m2 = c.benchmark_group("incremental_cache_on_mark_with_losses_10kd");
        group_m2.sample_size(20);
        group_m2.warm_up_time(std::time::Duration::from_millis(20));
        group_m2.measurement_time(std::time::Duration::from_millis(100));
        group_m2.bench_function(
            "incremental_cache_on_mark_with_losses_positioned_10kd_quotes",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        work_single.clone_from(&template_single);
                        let t0 = std::time::Instant::now();
                        work_single
                            .on_mark_with_losses(black_box(InstrumentId(0)), 100, 100, 0, 0)
                            .unwrap();
                        total += t0.elapsed();
                        black_box(&work_single);
                    }
                    total
                });
            },
        );
        group_m2.bench_function(
            "incremental_cache_on_mark_with_losses_positioned_10kd_quotes_multiline",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let slot = &mut pool_multi_10k[pool_10k_idx];
                        pool_10k_idx = (pool_10k_idx + 1) % POOL_10K;
                        slot.clone_from(&template_multi);
                        evict_caches();
                        let t0 = std::time::Instant::now();
                        slot.on_mark_with_losses(black_box(InstrumentId(0)), 100, 100, 0, 0)
                            .unwrap();
                        total += t0.elapsed();
                        black_box(slot);
                    }
                    total
                });
            },
        );
        group_m2.finish();

        // R16-P02 (c): D = 100_000 distinct quotes on positioned line 0 + 3-node mark-pair tree
        // on positioned line 1, cold arena.
        let d_m2_100k = 100_000_usize;
        let m2_quotes_100k: Vec<RestingOrderExposure> = (0..d_m2_100k)
            .map(|i| {
                resting_order_with_fee(
                    0,
                    Side::Buy,
                    1,
                    90,
                    101 + (i as u128),
                    FeeTreatment::RestingFeesIncluded,
                    prop_fee,
                )
            })
            .collect();
        let mut template_multi_100k = IncrementalAccountCache::new(
            AccountId(3),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        template_multi_100k.reserve_resting_capacity(k_m2 + d_m2_100k + 32);
        let mut init_multi_100k = m2_uniform;
        init_multi_100k.push(m2_line1_base);
        template_multi_100k.rebuild(&pos_multi, &init_multi_100k, 1);
        for ord in &m2_quotes_100k {
            template_multi_100k.apply_order(ord).unwrap();
        }
        // 3-node mark-pair tree on positioned line 1 (base @ 200 + 2 off-mark quotes @ 201, 202).
        for ord in &m2_line1_quotes[..2] {
            template_multi_100k.apply_order(ord).unwrap();
        }
        const POOL_100K: usize = 4;
        let mut pool_multi_100k: Vec<IncrementalAccountCache> = (0..POOL_100K)
            .map(|_| template_multi_100k.clone())
            .collect();
        let mut pool_100k_idx = 0_usize;

        let mut group_m2_100k = c.benchmark_group("incremental_cache_on_mark_with_losses_100kd");
        group_m2_100k.sample_size(20);
        group_m2_100k.warm_up_time(std::time::Duration::from_millis(50));
        group_m2_100k.measurement_time(std::time::Duration::from_millis(200));
        group_m2_100k.bench_function(
            "incremental_cache_on_mark_with_losses_positioned_100kd_quotes_multiline",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let slot = &mut pool_multi_100k[pool_100k_idx];
                        pool_100k_idx = (pool_100k_idx + 1) % POOL_100K;
                        slot.clone_from(&template_multi_100k);
                        evict_caches();
                        let t0 = std::time::Instant::now();
                        slot.on_mark_with_losses(black_box(InstrumentId(0)), 100, 100, 0, 0)
                            .unwrap();
                        total += t0.elapsed();
                        black_box(slot);
                    }
                    total
                });
            },
        );
        group_m2_100k.finish();
    }

    // 15) Issue #174 (R17-P01 M2X): sparse multi-line `on_mark_with_losses` on `reserve(1_000_000)`:
    //     positioned line 0 with D0 = 140_000 distinct quotes + positioned line 1 with N1 = 500_000
    //     distinct quotes, verifying Tier 3 `O(D0)` preorder unlink without bucket-sweep overhead.
    {
        let mut evict_buf = vec![0_u64; 8 * 1024 * 1024]; // 64 MiB L1/L2/SLC eviction buffer
        let mut evict_caches = || {
            let mut acc = 0_u64;
            for i in (0..evict_buf.len()).step_by(8) {
                evict_buf[i] = evict_buf[i].wrapping_add(1);
                acc ^= evict_buf[i];
            }
            black_box(acc);
        };

        let d0_sparse = 140_000_usize;
        let n1_sparse = 500_000_usize;
        let pos_sparse = [single_pos[0], perp_pos(1, 10, 200)];
        let init_sparse = [
            resting_order_with_fee(
                0,
                Side::Buy,
                1,
                90,
                100,
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            ),
            resting_order_with_fee(
                1,
                Side::Buy,
                1,
                90,
                200,
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            ),
        ];
        let mut template_sparse = IncrementalAccountCache::new(
            AccountId(4),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        template_sparse.reserve_resting_capacity(1_000_000);
        template_sparse.rebuild(&pos_sparse, &init_sparse, 1);
        for i in 1..d0_sparse {
            let ord = resting_order_with_fee(
                0,
                Side::Buy,
                1,
                90,
                100 + (i as u128),
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            );
            template_sparse.apply_order(&ord).unwrap();
        }
        for i in 1..n1_sparse {
            let ord = resting_order_with_fee(
                1,
                Side::Buy,
                1,
                90,
                200 + (i as u128),
                FeeTreatment::RestingFeesIncluded,
                prop_fee,
            );
            template_sparse.apply_order(&ord).unwrap();
        }
        const POOL_SPARSE: usize = 2;
        let mut pool_sparse: Vec<IncrementalAccountCache> =
            (0..POOL_SPARSE).map(|_| template_sparse.clone()).collect();
        let mut pool_sparse_idx = 0_usize;

        let mut group_m2_sparse =
            c.benchmark_group("incremental_cache_on_mark_with_losses_sparse_multiline");
        group_m2_sparse.sample_size(10);
        group_m2_sparse.warm_up_time(std::time::Duration::from_millis(1));
        group_m2_sparse.measurement_time(std::time::Duration::from_millis(1));
        group_m2_sparse.bench_function(
            "incremental_cache_on_mark_with_losses_positioned_140kd_500kn1_sparse_multiline",
            |b| {
                b.iter_custom(|iters| {
                    let mut total = std::time::Duration::ZERO;
                    for _ in 0..iters {
                        let slot = &mut pool_sparse[pool_sparse_idx];
                        pool_sparse_idx = (pool_sparse_idx + 1) % POOL_SPARSE;
                        slot.clone_from(&template_sparse);
                        evict_caches();
                        let t0 = std::time::Instant::now();
                        slot.on_mark_with_losses(black_box(InstrumentId(0)), 100, 100, 0, 0)
                            .unwrap();
                        total += t0.elapsed();
                        black_box(slot);
                    }
                    total
                });
            },
        );
        group_m2_sparse.finish();
    }
}
