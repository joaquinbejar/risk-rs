# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-2 baseline at `11bb916` + `perf/r2-benchmarks-and-docs`) and compares measured performance against architectural design targets.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: `rustc 1.100.1 (20ddd0171 2026-11-25)` (Rust Edition 2024)
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` per-batch-mean percentile & sustained throughput suite
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Methodology

- **Timer quantization & warm-up**: On Apple Silicon, `Instant::now()` ticks at ~41.67 ns. `throughput_bench` uses `BATCH = 4_096` (~0.01 ns resolution) for sub-5 ns paths, `>= 50 ms` time-based warm-up before sampling every benchmark, and `black_box` on gates, inputs, and hosts so LLVM does not hoist state across iterations.
- **Per-batch means vs single-call latency**: Percentiles in `throughput_bench` (`Batch-Mean p50`, `p95`, `p99`, `p99.9`) are percentiles of **per-batch mean** durations (`batch_elapsed / batch`), not single-call tail latencies. Criterion point estimates and 95% confidence intervals are reported alongside them.
- **Realistic parameterization**:
  - `hierarchical_gate_6level` and `hierarchical_gate_6level_compiled_replaced` configure limits and ledger entries across all 6 scopes (`Global`, `Venue`, `100,000` `Account`s, `10,000` `Strategy`s, `1,000` `Underlying`s, `10,000` sparse `Instrument`s `>= 1_000_000`) and evaluate pseudo-random contexts.
  - `incremental_cache_evaluate_18dp_5tier` uses 18-decimal-place scale (`10^13` `contract_num`), 5 `LinearMarginTier`s, and `contract_den = 3`.
  - `incremental_cache_evaluate_versioned_100p_100r` vs `incremental_cache_evaluate_fresh_slice_100p_100r` compare the `O(1)` explicit `state_version` path against full `O(P + R)` slice hashing across alternating heap buffers (`100` positions, `100` resting orders).
  - `incremental_cache_incremental_cycle` exercises `apply_order` + `on_mark_with_losses` + `on_mark` + `on_fill` across oscillating marks (`100 <-> 101`) with `100` positions.
  - `dense_scenario_cache_s15` measures full portfolio recomputation (`evaluate_portfolio_b`, `20` legs × `20` orders, `S = 15`), while `dense_scenario_cache_s15_apply_leg_delta` and `dense_scenario_cache_s15_evaluate_candidate_delta` measure the `O(S)` incremental API (`S = 15`).
  - `admission` benches cover static-mark `reserve` + `commit` + `release`, a `4,096` peak slab with `1,000` unrelated accounts, scoped pending/freed-slab scaling, and moving-mark regimes across `(P, R) ∈ {(1, 100), (32, 100), (100, 1000)}` for:
    1. Candidate mark oscillating `100 <-> 101` every call (`reserve` and `reserve_with_positions_version` with constant version)
    2. All `P` position marks + candidate oscillating `100 <-> 101` every call (`reserve` and `reserve_with_positions_version` with bumped version)
    3. Unrelated `AccountId(2)` oscillating mark on `InstrumentId(9_000_000)` (`100 <-> 101`) between `AccountId(1)` reserves on unchanged marks (`reserve` and `reserve_with_positions_version`)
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
| `evaluate_approve_dense_1024` | 4096 | 2.39 | 3.33 | 6.52 | 20.64 | 2.87 | 347.74 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 11.43 | 17.95 | 28.64 | 45.33 | 11.27 | 88.64 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 3.15 | 3.17 | 5.26 | 26.27 | 2.93 | 340.51 M ops/s |
| `evaluate_reduce_only` | 4096 | 2.66 | 3.65 | 12.43 | 33.65 | 3.26 | 306.46 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.57 | 0.71 | 0.72 | 4.97 | 0.60 | 1645.81 M ops/s |
| `hierarchical_gate_6level` | 64 | 591.14 | 1045.56 | 1655.61 | 2758.47 | 672.86 | 1.49 M ops/s |
| `hierarchical_gate_6level_compiled_replaced` | 64 | 84.62 | 128.25 | 355.47 | 1086.59 | 109.12 | 9.13 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.71 | 2.99 | 3.78 | 5.78 | 2.60 | 384.25 M ops/s |
| `incremental_cache_evaluate` | 512 | 58.11 | 98.06 | 166.34 | 326.99 | 72.96 | 13.70 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 111.82 | 115.72 | 132.00 | 253.26 | 98.49 | 10.15 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 73.00 | 79.26 | 121.09 | 445.72 | 64.13 | 15.58 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1343.75 | 2302.09 | 2503.91 | 4766.92 | 1606.07 | 0.62 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 298.50 | 501.30 | 764.00 | 1048.18 | 358.94 | 2.78 M ops/s |
| `dense_scenario_cache_s15` *(full recompute)* | 128 | 421.55 | 710.94 | 1090.82 | 1480.14 | 513.07 | 1.95 M ops/s |
| `dense_scenario_cache_s15_apply_leg_delta` | 1024 | 23.11 | 37.15 | 65.47 | 110.80 | 27.18 | 36.76 M ops/s |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | 1024 | 15.38 | 23.19 | 39.39 | 95.01 | 17.07 | 58.46 M ops/s |
| `admission_reserve_commit_release` | 256 | 217.61 | 350.10 | 482.26 | 835.78 | 255.48 | 3.91 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 220.54 | 377.12 | 537.76 | 670.73 | 259.90 | 3.85 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 223.95 | 308.59 | 503.91 | 726.56 | 240.80 | 4.15 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 501.31 | 739.59 | 1114.59 | 1994.78 | 535.02 | 1.87 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 500.00 | 750.00 | 2354.12 | 3260.50 | 561.83 | 1.77 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 127.62 | 132.81 | 132.81 | 752.62 | 129.14 | 7.65 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | 16 | 234.38 | 320.31 | 1552.06 | 3223.94 | 266.59 | 3.73 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | 16 | 317.69 | 325.50 | 924.44 | 2294.31 | 295.69 | 3.36 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | 16 | 242.19 | 388.06 | 1255.25 | 1820.31 | 308.09 | 3.23 M ops/s |
| `admission_cand_mark_move_p1_r100` | 128 | 1756.84 | 2418.62 | 2698.90 | 2830.08 | 1863.91 | 0.54 M ops/s |
| `admission_cand_mark_move_versioned_p1_r100` | 128 | 2296.88 | 2465.82 | 2927.09 | 5092.77 | 2035.75 | 0.49 M ops/s |
| `admission_all_pos_marks_move_p1_r100` | 128 | 2309.24 | 2343.10 | 2547.85 | 3367.19 | 1970.80 | 0.51 M ops/s |
| `admission_all_pos_marks_move_versioned_p1_r100` | 128 | 1722.98 | 2356.12 | 2511.39 | 2845.38 | 1901.67 | 0.53 M ops/s |
| `admission_unrelated_acct_mark_move_p1_r100` | 128 | 241.21 | 345.38 | 413.09 | 589.52 | 262.98 | 3.80 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | 128 | 307.62 | 381.84 | 829.43 | 1177.08 | 286.77 | 3.48 M ops/s |
| `admission_cand_mark_move_p32_r100` | 64 | 744.14 | 1122.41 | 1934.89 | 3269.53 | 718.45 | 1.39 M ops/s |
| `admission_cand_mark_move_versioned_p32_r100` | 64 | 270.17 | 552.08 | 964.19 | 2347.00 | 328.69 | 3.04 M ops/s |
| `admission_all_pos_marks_move_p32_r100` | 32 | 3882.81 | 4092.44 | 6253.91 | 7636.72 | 3470.21 | 0.29 M ops/s |
| `admission_all_pos_marks_move_versioned_p32_r100` | 32 | 3093.75 | 4727.88 | 6479.16 | 10569.03 | 3353.89 | 0.30 M ops/s |
| `admission_unrelated_acct_mark_move_p32_r100` | 64 | 509.77 | 888.67 | 1671.88 | 2376.95 | 605.28 | 1.65 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | 64 | 225.91 | 318.36 | 469.41 | 853.52 | 241.26 | 4.14 M ops/s |
| `admission_cand_mark_move_p100_r1000` | 32 | 1372.41 | 2390.62 | 3842.44 | 5470.06 | 1772.82 | 0.56 M ops/s |
| `admission_cand_mark_move_versioned_p100_r1000` | 32 | 631.50 | 649.75 | 893.22 | 1256.50 | 603.97 | 1.65 M ops/s |
| `admission_all_pos_marks_move_p100_r1000` | 8 | 27848.88 | 34604.12 | 40151.12 | 52364.50 | 25067.77 | 0.04 M ops/s |
| `admission_all_pos_marks_move_versioned_p100_r1000` | 8 | 27833.25 | 30328.12 | 38546.88 | 52515.62 | 25291.48 | 0.04 M ops/s |
| `admission_unrelated_acct_mark_move_p100_r1000` | 32 | 1122.41 | 1921.88 | 2214.84 | 3665.34 | 1379.42 | 0.72 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | 32 | 227.88 | 316.41 | 635.41 | 664.06 | 247.63 | 4.03 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 71.53 | 92.12 | 185.96 | 395.83 | 69.42 | 14.39 M ops/s |
| `portfolio_greeks_apply_fill` | 1024 | 67.63 | 97.29 | 170.49 | 318.81 | 67.89 | 14.72 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 11459.00 | 37583.00 | 118250.00 | 188500.00 | 17268.87 | 0.06 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 40604.00 | 50698.00 | 69489.50 | 78718.75 | 40392.00 | 0.02 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 732750.00 | 805000.00 | 957500.00 | 957500.00 | 699771.25 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 4234000.00 | 4620541.00 | 4679292.00 | 4679292.00 | 4189994.24 | 0.00 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Point Estimate | Confidence Interval (95%) |
|---|---:|---|
| `evaluate_approve_dense_1024` | **3.0596 ns** | `[3.0190 ns, 3.0981 ns]` |
| `evaluate_approve_sparse_1024` | **8.9531 ns** | `[8.8309 ns, 9.0804 ns]` |
| `evaluate_reject_position_limit` | **2.6230 ns** | `[2.5847 ns, 2.6646 ns]` |
| `evaluate_reduce_only` | **3.2999 ns** | `[3.2223 ns, 3.3719 ns]` |
| `evaluate_kill_switch_halted` | **853.76 ps** | `[838.24 ps, 868.85 ps]` |
| `hierarchical_gate_6level` | **483.40 ns** | `[474.12 ns, 493.22 ns]` |
| `hierarchical_gate_6level_compiled_replaced` | **92.577 ns** | `[91.824 ns, 93.342 ns]` |
| `scaled_token_bucket_consume` | **1.9789 ns** | `[1.9675 ns, 1.9921 ns]` |
| `incremental_cache_evaluate` | **63.503 ns** | `[62.992 ns, 64.040 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **74.580 ns** | `[74.158 ns, 75.101 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **47.685 ns** | `[47.548 ns, 47.849 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.6575 µs** | `[1.5795 µs, 1.7344 µs]` |
| `incremental_cache_incremental_cycle` | **285.35 ns** | `[284.63 ns, 286.16 ns]` |
| `dense_scenario_cache_s15` *(full recompute)* | **407.55 ns** | `[404.16 ns, 411.45 ns]` |
| `dense_scenario_cache_s15_apply_leg_delta` | **25.977 ns** | `[25.473 ns, 26.516 ns]` |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | **16.001 ns** | `[15.751 ns, 16.255 ns]` |
| `admission_reserve_commit_release` | **243.48 ns** | `[224.56 ns, 265.61 ns]` |
| `admission_reserve_commit_release_sparse_id` | **242.30 ns** | `[232.65 ns, 251.57 ns]` |
| `admission_reserve_commit_100_resting` | **261.44 ns** | `[254.16 ns, 268.85 ns]` |
| `admission_reserve_commit_32pos_0_resting` | **564.66 ns** | `[548.97 ns, 579.41 ns]` |
| `admission_reserve_commit_32pos_100_resting` | **497.48 ns** | `[496.10 ns, 498.99 ns]` |
| `reserve_4096_peak_slab_1000_unrelated` | **126.33 ns** | `[126.15 ns, 126.51 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | **233.15 ns** | `[231.34 ns, 235.37 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | **237.53 ns** | `[235.76 ns, 239.80 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | **230.78 ns** | `[230.53 ns, 231.04 ns]` |
| `admission_cand_mark_move_p1_r100` | **1.5557 µs** | `[1.5304 µs, 1.5808 µs]` |
| `admission_cand_mark_move_versioned_p1_r100` | **1.5535 µs** | `[1.5380 µs, 1.5733 µs]` |
| `admission_all_pos_marks_move_p1_r100` | **1.4974 µs** | `[1.4948 µs, 1.5005 µs]` |
| `admission_all_pos_marks_move_versioned_p1_r100` | **1.4995 µs** | `[1.4974 µs, 1.5018 µs]` |
| `admission_unrelated_acct_mark_move_p1_r100` | **238.91 ns** | `[238.41 ns, 239.52 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | **222.06 ns** | `[221.65 ns, 222.55 ns]` |
| `admission_cand_mark_move_p32_r100` | **522.68 ns** | `[521.92 ns, 523.52 ns]` |
| `admission_cand_mark_move_versioned_p32_r100` | **312.15 ns** | `[302.55 ns, 320.89 ns]` |
| `admission_all_pos_marks_move_p32_r100` | **3.2478 µs** | `[3.1530 µs, 3.3529 µs]` |
| `admission_all_pos_marks_move_versioned_p32_r100` | **3.0023 µs** | `[2.9635 µs, 3.0453 µs]` |
| `admission_unrelated_acct_mark_move_p32_r100` | **572.35 ns** | `[563.57 ns, 581.66 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | **390.53 ns** | `[347.81 ns, 432.81 ns]` |
| `admission_cand_mark_move_p100_r1000` | **1.7463 µs** | `[1.7063 µs, 1.7881 µs]` |
| `admission_cand_mark_move_versioned_p100_r1000` | **525.24 ns** | `[519.35 ns, 530.95 ns]` |
| `admission_all_pos_marks_move_p100_r1000` | **21.268 µs** | `[20.911 µs, 21.681 µs]` |
| `admission_all_pos_marks_move_versioned_p100_r1000` | **20.097 µs** | `[19.954 µs, 20.247 µs]` |
| `admission_unrelated_acct_mark_move_p100_r1000` | **1.2908 µs** | `[1.2747 µs, 1.3079 µs]` |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | **241.55 ns** | `[235.64 ns, 248.15 ns]` |
| `portfolio_greeks_evaluate` | **56.844 ns** | `[56.715 ns, 56.989 ns]` |
| `portfolio_greeks_apply_fill` | **63.356 ns** | `[61.224 ns, 67.042 ns]` |
| `stress_grid_500_options_15_scenarios` | **14.281 µs** | `[13.759 µs, 14.788 µs]` |
| `ledoit_wolf_cov_32x32` | **38.081 µs** | `[37.680 µs, 38.564 µs]` |
| `mc_var_10k_paths_10_assets` | **645.19 µs** | `[639.60 µs, 650.71 µs]` |
| `mc_var_10k_paths_50_assets` | **4.1343 ms** | `[4.0760 ms, 4.2126 ms]` |

### Baseline vs Design Targets

| Path / Benchmark | Measured p50 (`throughput_bench`) | Criterion Estimate | Design Target | Status |
|---|---:|---:|---:|---|
| `hierarchical_gate_6level` (uncompiled `evaluate`) | 591.14 ns | 483.40 ns | `< 15 ns p50` | Above target (6-level rule compilation + `ScopeOrderLedger` lookups) |
| `hierarchical_gate_6level_compiled_replaced` | 84.62 ns | 92.577 ns | `< 15 ns p50` | Above target (`compile_rule` eliminated; 6-level `ScopeOrderLedger` lookups remain) |
| `admission_reserve_commit_100_resting` (static marks) | 223.95 ns | 261.44 ns | `< 45 ns p50` | Above target (`O(1)` in `R` with cached line reqs, but full lifecycle + `compile_rule` + host queries exceed 45 ns) |
| `dense_scenario_cache_s15_evaluate_candidate_delta` (`O(S)`, `S = 15`) | 15.38 ns | 16.001 ns | `< 90 ns p50` | **Within target** (`evaluate_portfolio_b` full recompute is 421.55 ns) |
| `dense_scenario_cache_s15_apply_leg_delta` (`O(S)`, `S = 15`) | 23.11 ns | 25.977 ns | `< 90 ns p50` | **Within target** |
| `portfolio_greeks_apply_fill` (`500` pos., `10` underlyings) | 67.63 ns | 63.356 ns | `< 25 ns` | Above target (`BTreeMap` lookups on `(UnderlyingId, ExpiryBucket)` & `ExpiryBucket` + `Decimal` arithmetic) |
| `stress_grid_500_options_15_scenarios` | 11.46 µs | 14.281 µs | `< 15 µs p50` | **Within target** |
| `mc_var_10k_paths_50_assets` (dense cov.) | 4.234 ms | 4.134 ms | `< 5 ms p50` | **Within target** |

## Architecture & Remaining Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache::evaluate_candidate` (non-fallback path, and fallback path once `fallback_resting_scratch` is warm) execute with **0 heap allocations** after startup registration.
   - `AdmissionGate::{reserve, reserve_with_positions_version, resize, commit, on_fill, rollback, release}` uses open-addressing `SlotHashTable` indices, dense `< 4_096` vectors, intrusive per-line lists, and reusable scratch buffers, executing with **0 heap allocations** across dense and sparse `OrderId`/`InstrumentId`/`ScopeKey` tuples when capacities are sized (`AdmissionGateConfig::with_capacities` + `reserve_order_capacity`) and `(account, instrument)` pairs / scopes are pre-registered (`pre_register` / `pre_register_instruments`).
   - First-touch orders on un-registered sparse instruments or exceeding `initial_order_capacity` still allocate when growing internal tables (`SlotHashTable`, `acct_lines`, `live_orders`).

2. **Admission scaling & moving-mark behavior**:
   - **No gate-wide slab scan**: `reserve_4096_peak_slab_1000_unrelated` runs in `127.62 ns p50` (`126.33 ns` Criterion) and `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` runs in `242.19 ns p50` (`230.78 ns` Criterion), constant regardless of unrelated accounts or freed slab slots.
   - **Per-line intrusive lists & cross-account mark isolation**:
     - When `AccountId(2)` moves an unrelated mark (`9_000_000`) between reserves of `AccountId(1)`, `AccountId(1)`'s resting orders (`R` = 100 or 1,000) are untouched: `admission_unrelated_acct_mark_move_versioned_p{1,32,100}_r{100,100,1000}` stays flat at `222–248 ns` Criterion (`225–308 ns p50`). Without `positions_version`, `admission_unrelated_acct_mark_move_p{1,32,100}_r{100,100,1000}` scales linearly in `P` (`238.91 ns` -> `572.35 ns` -> `1.29 µs`) due to `open_positions` sweep.
     - When only the candidate's mark oscillates (`100 <-> 101`), `AdmissionGate` refreshes only the candidate instrument's intrusive order list (`O(R_line)`): `312 ns` Criterion at `(32, 100)` (~3 orders/line) and `525 ns` at `(100, 1000)` (10 orders/line) via `reserve_with_positions_version`, vs `1.55 µs` when all `100` orders sit on a single instrument (`(1, 100)`).
     - When all `P` position marks move simultaneously (`100 <-> 101`), cost scales linearly `O(P + R)` (`1.50 µs` at `(1, 100)`, `3.00–3.25 µs` at `(32, 100)`, `20.10–21.27 µs` at `(100, 1000)`) because every instrument line's resting orders must be repriced.
   - **Remaining admission gap (`< 45 ns` target)**: Even on static marks with `(P=1, R=0)`, `reserve` + `commit` + `release` is `217.61 ns p50` (`243.48 ns` Criterion) due to host trait calls, mark recording, scope checks, and hold lifecycle bookkeeping.

3. **Caches, Greeks, and Stress Grid**:
   - **`IncrementalAccountCache`**: Uses a pre-allocated slab + `InstSlotMap` hash table (`LineTable`), avoiding `BTreeMap` node churn. `evaluate_candidate_versioned` stays `O(1)` (`47.69 ns` Criterion / `73.00 ns p50`) even at `100` positions + `100` resting orders, whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.66 µs` Criterion / `1.34 µs p50`). Single-line candidate mark moves on lines without resting orders update in-place in `O(1)`.
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.38 ns p50`, `apply_leg_delta` `23.11 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`421.55 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `67.63 ns p50` (`63.36 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `11.46 µs p50` (`14.28 µs` Criterion), within the `< 15 µs` target.
