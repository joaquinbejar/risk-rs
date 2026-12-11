//! Criterion microbenchmarks for `risk-rs` hot paths.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risk_rs::{KillSwitchMode, OrderCheckInput, OrderLimits, PreTradeGate, Side};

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

criterion_group!(
    benches,
    bench_evaluate_approve_dense_1024,
    bench_evaluate_approve_sparse_1024,
    bench_evaluate_reject_position_limit,
    bench_evaluate_reduce_only,
    bench_evaluate_kill_switch_halted,
);
criterion_main!(benches);
