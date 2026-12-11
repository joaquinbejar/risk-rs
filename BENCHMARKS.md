# Benchmarks (`risk-rs`)

This document tracks latency and throughput baselines for `risk-rs` and records identified hot-path optimizations.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: Rust Edition 2024
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` percentile & sustained throughput suite
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Reproduction

```sh
cargo bench --all-features --bench throughput_bench
cargo bench --all-features --bench core_bench
```

## Results (`v0.4.0`, `--all-features`)

### Percentile Latency & Sustained Throughput (`throughput_bench`)

| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|
| `evaluate_approve_dense_1024` | 2.6 | 2.6 | 2.6 | 4.6 | 2.3 | 372.27 M ops/s |
| `evaluate_approve_sparse_1024` | 8.5 | 9.8 | 13.7 | 24.7 | 8.4 | 114.64 M ops/s |
| `evaluate_reject_position_limit` | 2.0 | 2.6 | 2.6 | 3.9 | 2.1 | 416.50 M ops/s |
| `evaluate_reduce_only` | 2.0 | 2.0 | 2.6 | 3.9 | 2.0 | 425.76 M ops/s |
| `evaluate_kill_switch_halted` | 0.6 | 0.7 | 0.7 | 0.7 | 0.5 | 1203.10 M ops/s |
| `hierarchical_gate_6level` | 36.4 | 39.1 | 45.6 | 106.8 | 36.7 | 26.76 M ops/s |
| `scaled_token_bucket_consume` | 2.6 | 3.2 | 3.3 | 4.6 | 2.7 | 327.47 M ops/s |
| `incremental_cache_evaluate` | 83.3 | 87.2 | 89.8 | 113.3 | 84.2 | 11.77 M ops/s |
| `admission_reserve_commit_release` | 192.8 | 198.0 | 208.4 | 250.0 | 196.9 | 5.01 M ops/s |
| `ledoit_wolf_cov_32x32` | 49125.0 | 57250.0 | 80875.0 | 87167.0 | 50248.1 | 0.02 M ops/s |
| `mc_var_10k_paths_10_assets` | 668958.0 | 736334.0 | 758375.0 | 758375.0 | 680935.8 | 0.00 M ops/s |

### Baseline Criterion (`v0.1.0`)

| Benchmark | Median Estimate | Confidence Interval |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.10 ns** | `[2.0822 ns, 2.1168 ns]` |
| `evaluate_approve_sparse_1024` | **8.12 ns** | `[8.0786 ns, 8.1667 ns]` |
| `evaluate_reject_position_limit` | **2.06 ns** | `[2.0425 ns, 2.0699 ns]` |
| `evaluate_reduce_only` | **2.12 ns** | `[2.1028 ns, 2.1336 ns]` |
| `evaluate_kill_switch_halted` | **667 ps** | `[644.82 ps, 688.89 ps]` |

## Bottlenecks Found & Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, `IncrementalAccountCache::evaluate_candidate`, and `AdmissionGate::{reserve, commit, on_fill, release}` execute with **0 heap allocations** after startup registration (`dense_order_slot`, pre-reserved `resting_scratch`, and stack `ScopeThresholdList`).
2. **Contiguous dense indexing & single-lookup composition**:
   - Instrument IDs `< 4_096` resolve in `O(1)` dense indexing (~`2.6 ns` on `PreTradeGate`, ~`36.4 ns` across full 6-level `HierarchicalGate` composition).
3. **`ABS < 2^126` incremental guard**:
   - Single-account incremental admission answers in **~83.3 ns** (`11.77 M ops/s`) while transparently falling back to `MarginOracle` only when overflow or uncertified tariffs arise.
