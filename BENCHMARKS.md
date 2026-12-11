# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`) and compares measured `main` performance against architectural design targets.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: Rust Edition 2024 (`rustc` >= 1.85)
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` per-batch-mean percentile & sustained throughput suite
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Methodology

- **Timer quantization & warm-up**: On Apple Silicon, `Instant::now()` ticks at ~41 ns (~41.67 ns). Previously, `BATCH = 64` gave ~0.64 ns resolution, quantizing sub-5 ns rows into discrete tick multiples. `throughput_bench` now uses `BATCH = 4_096` (~0.01 ns resolution) for sub-5 ns paths, `>= 50 ms` time-based warm-up before sampling every benchmark, and `black_box(&gate)` on read-only gates so LLVM does not hoist state across iterations.
- **Per-batch means vs single-call latency**: Percentiles in `throughput_bench` (`Batch-Mean p50`, `p95`, `p99`, `p99.9`) are percentiles of **per-batch mean** durations (`batch_elapsed / batch`), not single-call tail latencies. Criterion estimates are reported alongside them for all nanosecond and microsecond paths.
- **Realistic parameterization**:
  - `hierarchical_gate_6level` configures limits and ledger entries across all 6 scopes (`Global`, `Venue`, `100,000` `Account`s, `10,000` `Strategy`s, `1,000` `Underlying`s, `10,000` sparse `Instrument`s `>= 1_000_000`) and evaluates pseudo-random contexts.
  - `incremental_cache_evaluate_18dp_5tier` uses 18-decimal-place scale (`10^13` `contract_num`), 5 `LinearMarginTier`s, and `contract_den = 3`.
  - `admission` benches are parameterized by resting orders (`0`, `100`), positions (`1`, `32`), sparse `OrderId >= 1_000_000`, and a `4,096` peak slab with `1,000` unrelated accounts (`3,096` freed slots).
  - `mc_var_10k_paths_50_assets` uses 50 assets, 10,000 paths, and a dense non-diagonal covariance matrix (`0.04` diagonal, `0.01` off-diagonal).

## Reproduction

```sh
cargo bench --all-features --bench throughput_bench
cargo bench --all-features --bench core_bench
make alloc-test
```

## Results (`v0.4.0`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

| Benchmark | Batch | Batch-Mean p50 (ns) | Batch-Mean p95 (ns) | Batch-Mean p99 (ns) | Batch-Mean p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `evaluate_approve_dense_1024` | 4096 | 2.11 | 2.40 | 2.95 | 4.97 | 2.17 | 458.82 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 11.26 | 12.58 | 15.43 | 31.76 | 11.47 | 87.17 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 1.99 | 2.20 | 2.42 | 3.91 | 2.03 | 491.74 M ops/s |
| `evaluate_reduce_only` | 4096 | 2.12 | 2.47 | 3.21 | 4.55 | 2.19 | 455.62 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.67 | 0.80 | 0.84 | 0.91 | 0.68 | 1460.02 M ops/s |
| `hierarchical_gate_6level` | 64 | 987.62 | 1076.83 | 1120.44 | 1679.03 | 989.52 | 1.01 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.67 | 3.00 | 3.57 | 5.26 | 2.71 | 367.89 M ops/s |
| `incremental_cache_evaluate` | 512 | 82.44 | 84.96 | 94.89 | 180.01 | 83.00 | 12.04 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 128.82 | 136.07 | 152.67 | 243.90 | 129.86 | 7.70 M ops/s |
| `dense_scenario_cache_s15` | 128 | 388.67 | 439.45 | 469.73 | 615.56 | 395.30 | 2.53 M ops/s |
| `admission_reserve_commit_release` | 256 | 190.75 | 206.21 | 223.80 | 266.60 | 192.45 | 5.19 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 197.91 | 213.70 | 237.63 | 279.30 | 200.06 | 5.00 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 684.23 | 755.22 | 837.89 | 1071.62 | 694.68 | 1.44 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 1348.97 | 1493.47 | 1644.53 | 1828.12 | 1368.18 | 0.73 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 3203.12 | 3573.00 | 4166.62 | 4994.75 | 3250.92 | 0.31 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 2067.69 | 2236.94 | 2460.94 | 2903.62 | 2091.84 | 0.48 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 67.63 | 72.18 | 79.67 | 93.75 | 68.32 | 14.63 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 239250.00 | 255875.00 | 266042.00 | 298625.00 | 240177.25 | 0.00 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 49208.25 | 51687.50 | 55010.50 | 57458.25 | 49505.52 | 0.02 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 675083.00 | 728167.00 | 750625.00 | 750625.00 | 679775.41 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 3550375.00 | 3654167.00 | 3681459.00 | 3681459.00 | 3554949.10 | 0.00 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Point Estimate | Confidence Interval (95%) |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.7892 ns** | `[2.7133 ns, 2.8633 ns]` |
| `evaluate_approve_sparse_1024` | **9.8424 ns** | `[9.5172 ns, 10.262 ns]` |
| `evaluate_reject_position_limit` | **2.3836 ns** | `[2.3280 ns, 2.4462 ns]` |
| `evaluate_reduce_only` | **3.1313 ns** | `[2.9779 ns, 3.3278 ns]` |
| `evaluate_kill_switch_halted` | **918.88 ps** | `[904.99 ps, 932.45 ps]` |
| `hierarchical_gate_6level` | **1.4171 µs** | `[1.3609 µs, 1.4730 µs]` |
| `scaled_token_bucket_consume` | **1.8802 ns** | `[1.8714 ns, 1.8889 ns]` |
| `incremental_cache_evaluate` | **91.952 ns** | `[89.316 ns, 94.902 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **132.38 ns** | `[131.15 ns, 133.81 ns]` |
| `dense_scenario_cache_s15` | **413.57 ns** | `[410.39 ns, 416.76 ns]` |
| `admission_reserve_commit_release` | **194.17 ns** | `[193.07 ns, 195.43 ns]` |
| `admission_reserve_commit_release_sparse_id` | **197.64 ns** | `[197.05 ns, 198.30 ns]` |
| `admission_reserve_commit_100_resting` | **698.93 ns** | `[695.90 ns, 702.44 ns]` |
| `admission_reserve_commit_32pos_0_resting` | **1.3595 µs** | `[1.3547 µs, 1.3644 µs]` |
| `admission_reserve_commit_32pos_100_resting` | **3.2396 µs** | `[3.2196 µs, 3.2602 µs]` |
| `reserve_4096_peak_slab_1000_unrelated` | **2.2433 µs** | `[2.1896 µs, 2.3089 µs]` |
| `portfolio_greeks_evaluate` | **71.237 ns** | `[70.390 ns, 72.220 ns]` |
| `stress_grid_500_options_15_scenarios` | **303.61 µs** | `[284.11 µs, 324.57 µs]` |
| `ledoit_wolf_cov_32x32` | **55.857 µs** | `[54.417 µs, 57.645 µs]` |
| `mc_var_10k_paths_10_assets` | **709.67 µs** | `[701.79 µs, 717.54 µs]` |
| `mc_var_10k_paths_50_assets` | **3.8492 ms** | `[3.7955 ms, 3.9054 ms]` |

### Baseline vs Design Targets (`v0.4.0` `main`)

| Path / Benchmark | Measured p50 (`throughput_bench`) | Criterion Estimate | Design Target | Status on `main` |
|---|---:|---:|---:|---|
| `hierarchical_gate_6level` (6 levels, realistic pop.) | 987.62 ns | 1.4171 µs | `< 15 ns p50` | Above target (per-call rule compile + B-tree lookups) |
| `admission_reserve_commit_100_resting` | 684.23 ns | 698.93 ns | `< 45 ns p50` | Above target (`O(S + P × R)` scan + full line recompute) |
| `dense_scenario_cache_s15` (20 legs, 20 orders) | 388.67 ns | 413.57 ns | `< 90 ns p50` | Above target (full portfolio re-sum per call) |
| `portfolio_greeks_evaluate` (500 pos.) | 67.63 ns | 71.237 ns | `< 25 ns` (`on_fill` target) | Gate eval measured; incremental `on_fill` API pending |
| `stress_grid_500_options_15_scenarios` | 239.25 µs | 303.61 µs | `< 15 µs p50` | Above target (per-pair validation, B-tree lookups, `BTreeMap` allocs) |
| `mc_var_10k_paths_50_assets` (dense cov.) | 3.550 ms | 3.849 ms | `< 5 ms p50` | Within target |

## Bottlenecks Found & Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache::evaluate_candidate` (non-fallback path) execute with **0 heap allocations** after startup registration.
   - On `v0.4.0` `main`, `AdmissionGate::{reserve, commit, on_fill, release}` is 0-alloc only when `OrderId < 4_096` (`dense_order_slot`) and live orders stay within `initial_order_capacity` (`256`); sparse `OrderId >= 4_096` goes through `sparse_order_slot: BTreeMap<u64, usize>`.
2. **Admission & hierarchical scaling on `main`**:
   - `AdmissionGate::reserve` scans the gate-wide `live_orders` slab (`2.07 µs` at `4,096` peak slab with `1,000` unrelated accounts) and re-evaluates `O(P × R)` (`3.20 µs` at 32 positions × 100 resting orders).
   - `HierarchicalGate::evaluate` rebuilds a `CompiledScopeRule` on every call across B-tree maps (`987.62 ns` across 6 populated levels).
3. **Full recomputation in portfolio caches & stress grid**:
   - `DenseScenarioCache::evaluate_portfolio_b`, `StressEngine::evaluate`, and `IncrementalAccountCache::rebuild` recompute across full vectors per call rather than updating incrementally.
