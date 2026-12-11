//! Criterion microbenchmarks for `risk-rs` hot paths.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risk_rs::{
    AccountExposureView, AccountId, AdmissionEngine, AdmissionGate, AdmissionGateConfig,
    FeeTreatment, FillSubsetSemantics, HierarchicalGate, IncrementalAccountCache, InstrumentId,
    InstrumentKind, KillSwitchMode, LinearTierTable, NewOrderInput, OrderCheckInput, OrderId,
    OrderLimits, PositionEntry, PreTradeGate, RiskContext, RiskError, ScaledTokenBucket,
    ScopeAggregateThresholds, ScopeExposureView, ScopeKey, ScopeLimits, ScopeOrderLedger, Side,
    StrategyId, TimestampNs, UnderlyingId, VenueId, ZeroFeeModel,
};

#[cfg(feature = "analytics")]
use risk_rs::analytics::{CovarianceMatrix, ledoit_wolf_scaled_identity, monte_carlo_var_es};

struct BenchHost {
    pos: [PositionEntry; 1],
}

impl AccountExposureView for BenchHost {
    fn cash_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn collateral_quanta(&self, _: AccountId) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn base_quanta(&self, _: AccountId, _: u64) -> Result<i128, RiskError> {
        Ok(1_000_000)
    }
    fn position_lots(&self, _: AccountId, _: InstrumentId) -> Result<i64, RiskError> {
        Ok(10)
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
        Ok(Some(1_000_000))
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
            black_box(gate.evaluate(black_box(&input)))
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
            black_box(gate.evaluate(black_box(&input)))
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
        b.iter(|| black_box(gate.evaluate(black_box(&input))));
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
            black_box(gate.evaluate(black_box(input)))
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
        b.iter(|| black_box(gate.evaluate(black_box(&input))));
    });
}

fn bench_v02_hot_paths(c: &mut Criterion) {
    let mut h_gate = HierarchicalGate::new();
    h_gate
        .set_scope_limits(
            ScopeKey::Account(AccountId(1)),
            ScopeLimits {
                max_order_qty: Some(100),
                aggregates: ScopeAggregateThresholds {
                    max_open_orders: Some(32),
                    ..ScopeAggregateThresholds::default()
                },
                ..ScopeLimits::default()
            },
        )
        .unwrap();
    let ctx = RiskContext {
        venue: VenueId(1),
        account: AccountId(1),
        strategy: StrategyId(1),
        underlying: UnderlyingId(1),
        instrument: InstrumentId(1),
    };
    let ord = NewOrderInput {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 5,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        is_cancel: false,
    };
    let host = BenchHost {
        pos: [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 10,
            basis_quanta: 1_000,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }],
    };
    let mut ledger = ScopeOrderLedger::new();
    for s in ctx.scope_chain() {
        ledger.register_scope(s);
    }

    c.bench_function("hierarchical_gate_6level", |b| {
        b.iter(|| {
            black_box(h_gate.evaluate(
                black_box(&ctx),
                black_box(&ord),
                10,
                0,
                &host,
                &ledger,
                None,
                TimestampNs(10),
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

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache.rebuild(&host.pos, &[], 0);
    c.bench_function("incremental_cache_evaluate", |b| {
        b.iter(|| {
            black_box(
                cache
                    .evaluate_candidate(
                        1_000_000,
                        &host.pos,
                        &[],
                        black_box(&ord),
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap(),
            )
        });
    });

    let (mut adm, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    adm.pre_register(AccountId(1), &ctx.scope_chain());
    c.bench_function("admission_reserve_commit_release", |b| {
        b.iter(|| {
            let hold = adm
                .reserve(
                    &ctx,
                    black_box(&ord),
                    &host,
                    &host,
                    &ZeroFeeModel,
                    None,
                    None,
                    TimestampNs(1),
                )
                .unwrap();
            adm.commit(hold, OrderId(1));
            adm.release(OrderId(1));
        });
    });

    #[cfg(feature = "analytics")]
    bench_analytics(c);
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

    let mut data = vec![0.0_f64; 10 * 10];
    for i in 0..10 {
        data[i * 10 + i] = 0.04;
    }
    let cov = CovarianceMatrix::from_flat(10, data).unwrap();
    let mu = vec![0.0_f64; 10];
    let w = vec![0.1_f64; 10];
    c.bench_function("mc_var_10k_paths_10_assets", |b| {
        b.iter(|| {
            black_box(
                monte_carlo_var_es(
                    black_box(&mu),
                    black_box(&cov),
                    black_box(&w),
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
