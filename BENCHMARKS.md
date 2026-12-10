# Benchmarks (`risk-rs`)

This document tracks latency and throughput baselines for `risk-rs` and records identified hot-path bottlenecks.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`, macOS `27.2.1`)
- **Compiler**: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` percentile & sustained throughput suite (20,000 samples × 64 ops after 10,000 warmup iterations)
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Reproduction

```sh
make throughput   # cargo bench --bench throughput_bench
make bench        # cargo bench --bench core_bench
```

## Baseline Results (`v0.1.0` + dense/sparse optimization)

### Percentile Latency & Sustained Throughput (`throughput_bench`)

| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|
| `evaluate_approve_dense_1024` | 2.0 | 2.6 | 3.3 | 4.6 | 2.3 | 379.79 M ops/s |
| `evaluate_approve_sparse_1024` | 8.5 | 9.8 | 14.3 | 26.0 | 8.4 | 113.80 M ops/s |
| `evaluate_reject_position_limit` | 2.0 | 2.6 | 2.6 | 3.9 | 2.1 | 418.15 M ops/s |
| `evaluate_reduce_only` | 2.0 | 2.6 | 2.6 | 3.9 | 2.0 | 422.81 M ops/s |
| `evaluate_kill_switch_halted` | 0.6 | 0.7 | 0.7 | 2.0 | 0.5 | 1216.97 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Median Estimate | Confidence Interval |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.10 ns** | `[2.0822 ns, 2.1168 ns]` |
| `evaluate_approve_sparse_1024` | **8.12 ns** | `[8.0786 ns, 8.1667 ns]` |
| `evaluate_reject_position_limit` | **2.06 ns** | `[2.0425 ns, 2.0699 ns]` |
| `evaluate_reduce_only` | **2.12 ns** | `[2.1028 ns, 2.1336 ns]` |
| `evaluate_kill_switch_halted` | **667 ps** | `[644.82 ps, 688.89 ps]` |

## Bottlenecks Found & Design Notes

1. **Dual `BTreeMap` lookup eliminated (`v0.1.0` → dense + sparse layout)**:
   - Initially `PreTradeGate::evaluate` performed two separate `BTreeMap::get` lookups (`instrument_modes` and `limits`).
   - Merging per-instrument state into a `Copy` `InstrumentState` and backing IDs `< 4_096` with a contiguous `Vec<InstrumentState>` reduces hot-path evaluation across 1,024 instruments from **8.12 ns** (sparse `BTreeMap`) to **2.10 ns** (dense `O(1)` slice indexing) — a **~3.9× speedup**, with zero heap allocations on `evaluate`.
2. **Early global halt fast-path**:
   - Checking `global_mode == KillSwitchMode::Halted` before any instrument lookup drops halted rejection latency to **~667 ps** (>1.2 B ops/s).
3. **Future scaling**:
   - As multi-account, rate-limiting, and incremental margin aggregates are added, keep per-account/per-instrument lookups contiguous (`Vec` / generational slab) and benchmark every new gate path against this baseline.
