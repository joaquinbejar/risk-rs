//! Percentile latency (`p50`, `p95`, `p99`, `p99.9`) and sustained throughput
//! (`ops/sec`) benchmark suite for `risk-rs`.
//!
//! Run with:
//! `cargo bench --bench throughput_bench`

#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::Instant;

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

const WARMUP_ITERS: usize = 10_000;
const SAMPLES: usize = 20_000;
const BATCH: usize = 64;

struct BenchStats {
    name: &'static str,
    p50_ns: f64,
    p95_ns: f64,
    p99_ns: f64,
    p999_ns: f64,
    mean_ns: f64,
    ops_per_sec: f64,
}

fn measure<F: FnMut()>(name: &'static str, f: F) -> BenchStats {
    measure_custom(name, BATCH, SAMPLES, f)
}

fn measure_custom<F: FnMut()>(
    name: &'static str,
    batch: usize,
    samples: usize,
    mut f: F,
) -> BenchStats {
    for _ in 0..WARMUP_ITERS.min(samples) {
        f();
    }

    let mut samples_ns = Vec::with_capacity(samples);
    let total_start = Instant::now();
    for _ in 0..samples {
        let t0 = Instant::now();
        for _ in 0..batch {
            f();
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64 / (batch as f64);
        samples_ns.push(elapsed_ns);
    }
    let total_secs = total_start.elapsed().as_secs_f64();

    samples_ns.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> f64 {
        let idx = ((samples_ns.len() as f64) * p) as usize;
        samples_ns[idx.min(samples_ns.len() - 1)]
    };
    let mean_ns = samples_ns.iter().sum::<f64>() / (samples_ns.len() as f64);
    let total_ops = (samples * batch) as f64;

    BenchStats {
        name,
        p50_ns: pct(0.50),
        p95_ns: pct(0.95),
        p99_ns: pct(0.99),
        p999_ns: pct(0.999),
        mean_ns,
        ops_per_sec: total_ops / total_secs,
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

fn main() {
    let dense_gate = build_gate(0, 1_024);
    let mut dense_idx = 0_u64;
    let s1 = measure("evaluate_approve_dense_1024", || {
        dense_idx = (dense_idx + 1) & 1_023;
        let input = OrderCheckInput {
            instrument_id: dense_idx,
            side: Side::Buy,
            qty: 25,
            current_position: 500,
            open_orders: 4,
            resting_reducing: 0,
        };
        let _ = black_box(dense_gate.evaluate(black_box(&input)));
    });

    let sparse_base = 1_000_000_u64;
    let sparse_gate = build_gate(sparse_base, 1_024);
    let mut sparse_idx = 0_u64;
    let s2 = measure("evaluate_approve_sparse_1024", || {
        sparse_idx = (sparse_idx + 1) & 1_023;
        let input = OrderCheckInput {
            instrument_id: sparse_base + sparse_idx,
            side: Side::Buy,
            qty: 25,
            current_position: 500,
            open_orders: 4,
            resting_reducing: 0,
        };
        let _ = black_box(sparse_gate.evaluate(black_box(&input)));
    });

    let reject_gate = build_gate(0, 64);
    let reject_input = OrderCheckInput {
        instrument_id: 7,
        side: Side::Buy,
        qty: 500,
        current_position: 49_800,
        open_orders: 2,
        resting_reducing: 0,
    };
    let s3 = measure("evaluate_reject_position_limit", || {
        let _ = black_box(reject_gate.evaluate(black_box(&reject_input)));
    });

    let mut ro_gate = build_gate(0, 64);
    ro_gate.set_global_mode(KillSwitchMode::ReduceOnly);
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
    let s4 = measure("evaluate_reduce_only", || {
        toggle = !toggle;
        let input = if toggle { &reducing } else { &increasing };
        let _ = black_box(ro_gate.evaluate(black_box(input)));
    });

    let mut halt_gate = build_gate(0, 64);
    halt_gate.set_global_mode(KillSwitchMode::Halted);
    let halt_input = OrderCheckInput {
        instrument_id: 7,
        side: Side::Buy,
        qty: 25,
        current_position: 500,
        open_orders: 4,
        resting_reducing: 0,
    };
    let s5 = measure("evaluate_kill_switch_halted", || {
        let _ = black_box(halt_gate.evaluate(black_box(&halt_input)));
    });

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
    let ord = OrderCheckInput {
        instrument_id: 1,
        side: Side::Buy,
        qty: 5,
        current_position: 10,
        open_orders: 0,
        resting_reducing: 0,
    };
    let _ = ord;
    let new_ord = NewOrderInput {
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

    let s6 = measure_custom("hierarchical_gate_6level", 32, 10_000, || {
        let _ = black_box(h_gate.evaluate(
            black_box(&ctx),
            black_box(&new_ord),
            10,
            0,
            &host,
            &ledger,
            None,
            TimestampNs(10),
        ));
    });

    let mut tb = ScaledTokenBucket::new(1_000_000, 100_000, TimestampNs(0), true).unwrap();
    let mut ts = 1_u64;
    let s7 = measure_custom("scaled_token_bucket_consume", 64, 10_000, || {
        ts += 1_000;
        if !tb.try_consume(TimestampNs(ts), 1, false).unwrap() {
            tb = ScaledTokenBucket::new(1_000_000, 100_000, TimestampNs(ts), true).unwrap();
        }
        let _ = black_box(tb.scaled_tokens());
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
    let s8 = measure_custom("incremental_cache_evaluate", 32, 10_000, || {
        let _ = black_box(
            cache
                .evaluate_candidate(
                    1_000_000,
                    &host.pos,
                    &[],
                    black_box(&new_ord),
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
        );
    });

    let (mut adm, _) = AdmissionGate::new(AdmissionGateConfig::default(), tiers).unwrap();
    adm.pre_register(AccountId(1), &ctx.scope_chain());
    let s9 = measure_custom("admission_reserve_commit_release", 8, 5_000, || {
        let hold = adm
            .reserve(
                &ctx,
                black_box(&new_ord),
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

    #[allow(unused_mut)]
    let mut rows = vec![s1, s2, s3, s4, s5, s6, s7, s8, s9];

    #[cfg(feature = "analytics")]
    {
        let t_obs = 64_usize;
        let n = 32_usize;
        let returns: Vec<f64> = (0..(t_obs * n))
            .map(|k| (((k % 17) as f64) - 8.0) * 0.002)
            .collect();
        let s10 = measure_custom("ledoit_wolf_cov_32x32", 1, 200, || {
            let _ = black_box(ledoit_wolf_scaled_identity(black_box(&returns), t_obs, n).unwrap());
        });

        let mut data = vec![0.0_f64; 10 * 10];
        for i in 0..10 {
            data[i * 10 + i] = 0.04;
        }
        let cov = CovarianceMatrix::from_flat(10, data).unwrap();
        let mu = vec![0.0_f64; 10];
        let w = vec![0.1_f64; 10];
        let s11 = measure_custom("mc_var_10k_paths_10_assets", 1, 50, || {
            let _ = black_box(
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
            );
        });
        rows.push(s10);
        rows.push(s11);
    }

    println!(
        "| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for s in rows {
        println!(
            "| {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.2} M ops/s |",
            s.name,
            s.p50_ns,
            s.p95_ns,
            s.p99_ns,
            s.p999_ns,
            s.mean_ns,
            s.ops_per_sec / 1_000_000.0
        );
    }
}
