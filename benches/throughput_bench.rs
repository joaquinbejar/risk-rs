//! Percentile latency (`p50`, `p95`, `p99`, `p99.9`) and sustained throughput
//! (`ops/sec`) benchmark suite for `risk-rs`.
//!
//! Run with:
//! `cargo bench --bench throughput_bench`

#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::Instant;

use risk_rs::{KillSwitchMode, OrderCheckInput, OrderLimits, PreTradeGate, Side};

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

fn measure<F: FnMut()>(name: &'static str, mut f: F) -> BenchStats {
    for _ in 0..WARMUP_ITERS {
        f();
    }

    let mut samples_ns = Vec::with_capacity(SAMPLES);
    let total_start = Instant::now();
    for _ in 0..SAMPLES {
        let t0 = Instant::now();
        for _ in 0..BATCH {
            f();
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64 / (BATCH as f64);
        samples_ns.push(elapsed_ns);
    }
    let total_secs = total_start.elapsed().as_secs_f64();

    samples_ns.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> f64 {
        let idx = ((samples_ns.len() as f64) * p) as usize;
        samples_ns[idx.min(samples_ns.len() - 1)]
    };
    let mean_ns = samples_ns.iter().sum::<f64>() / (samples_ns.len() as f64);
    let total_ops = (SAMPLES * BATCH) as f64;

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

    println!(
        "| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for s in [s1, s2, s3, s4, s5] {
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
