# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-8 refresh at `5323a68` + `perf/r8-benches-and-benchmarks-md`) and compares measured performance against architectural design targets.

## Environment & Profile

- **Hardware**: Apple M5 Max (`arm64`)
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
  - `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` and `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` exercise `evaluate_candidate_versioned` where candidate `mark_price_ticks` differs from the cache's stored mark on line `0` (`101` vs `100`), covering both empty-resting and populated-resting-orders cases under `#45` overlay memoization.
  - `incremental_cache_incremental_cycle` exercises `apply_order` + `on_mark_with_losses` + `on_mark` + `on_fill` across oscillating marks (`100 <-> 101`) with `100` positions.
  - `dense_scenario_cache_s15` measures full portfolio recomputation (`evaluate_portfolio_b`, `20` legs × `20` orders, `S = 15`), while `dense_scenario_cache_s15_apply_leg_delta` and `dense_scenario_cache_s15_evaluate_candidate_delta` measure the `O(S)` incremental API (`S = 15`).
  - `admission` benches cover:
    - Static-mark `reserve` + `commit` + `release`, a `4,096` peak slab with `1,000` unrelated accounts, and scoped pending/freed-slab scaling.
    - Rule-cache scaling (`#64`, `#95`, `#96`): `admission_reserve_rollback_16k_contexts_no_limits` (`65,536` tag slots), `admission_reserve_rollback_16k_contexts` (`reserve_rule_cache_with_bodies(65_536, 16_384)` with 6-level limits and `16,384` distinct per-strategy `max_gross_notional` thresholds), `admission_reserve_rollback_4k_contexts_default_cache` (unsized default `512 × 4 = 2,048`-slot cache across `4,096` 6-level contexts), and `admission_epoch_invalidation_and_warmup_64_contexts` (`set_scope_limits` epoch bump followed by `64` rotating reserves across `16,384` pre-sized contexts).
    - Pending-hold rollback paths (`#78`, `#92`, `#94`): `admission_reserve_rollback_hold` vs `admission_reserve_rollback_token`.
    - Moving-mark regimes across `(P, R) ∈ {(1, 100), (32, 100), (100, 1000)}` for:
      1. Candidate mark oscillating `100 <-> 101` every call (`reserve` and `reserve_with_positions_version` with constant version)
      2. All `P` position marks + candidate oscillating `100 <-> 101` every call (`reserve` and `reserve_with_positions_version` with bumped version)
      3. Unrelated `AccountId(2)` oscillating mark on `InstrumentId(9_000_000)` (`100 <-> 101`) between `AccountId(1)` reserves on unchanged marks (`reserve` and `reserve_with_positions_version`)
  - `margin_rs_oracle_wide_64p_64r_5tier_18dp` (`feature = "margin"`) evaluates `MarginRsOracle::evaluate_margin` across `64` positions and `64` resting orders (`OracleSlotMap` path `> 16` items) on the `U768` wide-arithmetic path (`10^11` lots, `mark = 6_500_000`, `10^19` `contract_num`, `contract_den = 3`, `18`-dp `5`-tier table).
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
| `evaluate_approve_dense_1024` | 4096 | 2.31 | 2.62 | 3.16 | 9.32 | 2.39 | 417.09 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 8.64 | 10.74 | 17.15 | 28.97 | 8.98 | 111.32 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 2.39 | 2.68 | 2.71 | 7.11 | 2.43 | 410.23 M ops/s |
| `evaluate_reduce_only` | 4096 | 2.60 | 2.68 | 2.79 | 7.56 | 2.63 | 379.67 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.48 | 0.72 | 0.74 | 2.60 | 0.55 | 1805.22 M ops/s |
| `hierarchical_gate_6level` | 64 | 380.20 | 434.91 | 548.83 | 979.81 | 388.09 | 2.57 M ops/s |
| `hierarchical_gate_6level_compiled_replaced` | 64 | 82.03 | 95.70 | 135.41 | 267.58 | 86.53 | 11.51 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.85 | 2.89 | 3.02 | 6.55 | 2.77 | 360.06 M ops/s |
| `incremental_cache_evaluate` | 512 | 54.28 | 55.34 | 65.67 | 142.58 | 54.76 | 18.25 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 61.36 | 62.42 | 65.10 | 115.32 | 61.63 | 16.21 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 45.00 | 45.90 | 48.66 | 96.68 | 45.07 | 22.16 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | 512 | 54.69 | 56.56 | 58.51 | 186.69 | 55.39 | 18.04 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | 512 | 60.30 | 62.09 | 65.51 | 123.05 | 60.78 | 16.44 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1327.48 | 1350.91 | 1395.84 | 1533.20 | 1331.73 | 0.75 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 292.64 | 303.06 | 309.24 | 374.35 | 294.99 | 3.39 M ops/s |
| `dense_scenario_cache_s15` *(full recompute)* | 128 | 417.31 | 433.27 | 471.03 | 1484.70 | 418.59 | 2.39 M ops/s |
| `dense_scenario_cache_s15_apply_leg_delta` | 1024 | 22.62 | 23.23 | 24.01 | 35.03 | 22.76 | 43.89 M ops/s |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | 1024 | 15.18 | 15.38 | 15.99 | 19.98 | 15.25 | 65.47 M ops/s |
| `admission_reserve_commit_release` | 256 | 245.61 | 331.38 | 372.56 | 479.00 | 275.53 | 3.63 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 238.61 | 248.21 | 259.77 | 348.63 | 239.90 | 4.17 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 246.09 | 627.59 | 1156.91 | 5227.22 | 323.68 | 3.09 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 496.09 | 518.22 | 528.62 | 1799.50 | 499.96 | 2.00 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 500.00 | 515.62 | 593.75 | 1744.75 | 503.70 | 1.97 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 130.19 | 132.81 | 135.44 | 169.25 | 129.65 | 7.62 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | 16 | 234.38 | 237.00 | 239.62 | 276.00 | 234.07 | 4.24 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | 16 | 229.19 | 236.94 | 239.62 | 273.44 | 229.75 | 4.32 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | 16 | 226.56 | 234.38 | 239.62 | 244.81 | 227.97 | 4.36 M ops/s |
| `admission_reserve_rollback_16k_contexts_no_limits` | 64 | 134.11 | 143.88 | 149.73 | 371.75 | 134.33 | 7.42 M ops/s |
| `admission_reserve_rollback_16k_contexts` | 64 | 200.52 | 211.59 | 218.11 | 268.23 | 199.82 | 4.99 M ops/s |
| `admission_reserve_rollback_4k_contexts_default_cache` | 64 | 242.19 | 254.55 | 263.02 | 487.62 | 243.95 | 4.09 M ops/s |
| `admission_epoch_invalidation_and_warmup_64_contexts` | 4 | 17979.00 | 18968.75 | 20052.25 | 27479.25 | 17802.37 | 0.06 M ops/s |
| `admission_reserve_rollback_hold` | 256 | 116.38 | 119.63 | 121.58 | 157.23 | 116.85 | 8.55 M ops/s |
| `admission_reserve_rollback_token` | 256 | 115.89 | 118.65 | 124.02 | 174.80 | 116.59 | 8.57 M ops/s |
| `admission_cand_mark_move_p1_r100` | 128 | 1447.92 | 1464.52 | 1478.84 | 1586.59 | 1449.54 | 0.69 M ops/s |
| `admission_cand_mark_move_versioned_p1_r100` | 128 | 1445.64 | 1482.42 | 1560.55 | 1941.09 | 1452.70 | 0.69 M ops/s |
| `admission_all_pos_marks_move_p1_r100` | 128 | 1453.77 | 1481.45 | 1495.45 | 1547.20 | 1457.41 | 0.69 M ops/s |
| `admission_all_pos_marks_move_versioned_p1_r100` | 128 | 1455.73 | 1489.26 | 1574.87 | 1820.31 | 1462.92 | 0.68 M ops/s |
| `admission_unrelated_acct_mark_move_p1_r100` | 128 | 256.51 | 262.70 | 271.80 | 515.62 | 257.91 | 3.87 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | 128 | 238.28 | 244.14 | 258.79 | 323.89 | 239.11 | 4.18 M ops/s |
| `admission_cand_mark_move_p32_r100` | 64 | 456.38 | 468.75 | 481.12 | 642.58 | 458.21 | 2.18 M ops/s |
| `admission_cand_mark_move_versioned_p32_r100` | 64 | 205.72 | 207.69 | 218.11 | 365.89 | 206.21 | 4.84 M ops/s |
| `admission_all_pos_marks_move_p32_r100` | 32 | 2544.28 | 2615.91 | 2838.53 | 5256.53 | 2562.01 | 0.39 M ops/s |
| `admission_all_pos_marks_move_versioned_p32_r100` | 32 | 2554.69 | 2609.38 | 3639.31 | 5721.34 | 2586.48 | 0.39 M ops/s |
| `admission_unrelated_acct_mark_move_p32_r100` | 64 | 498.05 | 505.86 | 516.28 | 647.12 | 499.46 | 2.00 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | 64 | 240.89 | 244.80 | 253.91 | 1085.28 | 245.02 | 4.07 M ops/s |
| `admission_cand_mark_move_p100_r1000` | 32 | 1078.12 | 1095.06 | 1113.28 | 1355.47 | 1081.39 | 0.92 M ops/s |
| `admission_cand_mark_move_versioned_p100_r1000` | 32 | 286.47 | 291.66 | 300.78 | 475.28 | 287.88 | 3.46 M ops/s |
| `admission_all_pos_marks_move_p100_r1000` | 8 | 17958.38 | 27843.75 | 31687.50 | 56520.88 | 21798.83 | 0.05 M ops/s |
| `admission_all_pos_marks_move_versioned_p100_r1000` | 8 | 17848.88 | 27323.00 | 28651.12 | 34286.38 | 20076.45 | 0.05 M ops/s |
| `admission_unrelated_acct_mark_move_p100_r1000` | 32 | 1078.12 | 1792.97 | 2061.19 | 2441.41 | 1144.17 | 0.87 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | 32 | 240.91 | 329.41 | 677.06 | 934.88 | 260.34 | 3.83 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 56.72 | 58.35 | 83.74 | 137.94 | 57.36 | 17.42 M ops/s |
| `portfolio_greeks_apply_fill` | 1024 | 56.27 | 67.06 | 81.42 | 127.44 | 57.80 | 17.29 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 10666.00 | 16416.00 | 21417.00 | 26500.00 | 11044.16 | 0.09 M ops/s |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | 4 | 23198.00 | 23791.75 | 29458.25 | 41823.00 | 23357.52 | 0.04 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 34385.50 | 35895.75 | 48166.75 | 86635.25 | 34826.62 | 0.03 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 722583.00 | 922667.00 | 979042.00 | 979042.00 | 734120.82 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 3680167.00 | 4522792.00 | 4532667.00 | 4532667.00 | 3871455.88 | 0.00 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Point Estimate | Confidence Interval (95%) |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.3880 ns** | `[2.3767 ns, 2.4003 ns]` |
| `evaluate_approve_sparse_1024` | **8.5792 ns** | `[8.5352 ns, 8.6296 ns]` |
| `evaluate_reject_position_limit` | **2.3522 ns** | `[2.3308 ns, 2.3766 ns]` |
| `evaluate_reduce_only` | **2.5813 ns** | `[2.5719 ns, 2.5925 ns]` |
| `evaluate_kill_switch_halted` | **846.18 ps** | `[830.20 ps, 862.05 ps]` |
| `hierarchical_gate_6level` | **320.83 ns** | `[307.39 ns, 335.30 ns]` |
| `hierarchical_gate_6level_compiled_replaced` | **80.536 ns** | `[80.205 ns, 80.989 ns]` |
| `scaled_token_bucket_consume` | **1.7741 ns** | `[1.7644 ns, 1.7852 ns]` |
| `incremental_cache_evaluate` | **53.833 ns** | `[53.641 ns, 54.024 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **60.359 ns** | `[60.152 ns, 60.597 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **46.045 ns** | `[45.806 ns, 46.301 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | **54.527 ns** | `[54.105 ns, 55.257 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | **62.805 ns** | `[62.038 ns, 63.772 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.2828 µs** | `[1.2723 µs, 1.2971 µs]` |
| `incremental_cache_incremental_cycle` | **284.90 ns** | `[282.96 ns, 287.41 ns]` |
| `dense_scenario_cache_s15` *(full recompute)* | **394.39 ns** | `[392.08 ns, 397.49 ns]` |
| `dense_scenario_cache_s15_apply_leg_delta` | **23.550 ns** | `[23.426 ns, 23.710 ns]` |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | **15.304 ns** | `[15.234 ns, 15.416 ns]` |
| `admission_reserve_commit_release` | **239.50 ns** | `[235.63 ns, 244.34 ns]` |
| `admission_reserve_commit_release_sparse_id` | **249.69 ns** | `[246.33 ns, 253.96 ns]` |
| `admission_reserve_commit_100_resting` | **236.72 ns** | `[235.00 ns, 238.92 ns]` |
| `admission_reserve_commit_32pos_0_resting` | **496.75 ns** | `[493.45 ns, 501.59 ns]` |
| `admission_reserve_commit_32pos_100_resting` | **488.42 ns** | `[486.20 ns, 491.33 ns]` |
| `reserve_4096_peak_slab_1000_unrelated` | **130.06 ns** | `[129.84 ns, 130.32 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | **228.80 ns** | `[228.14 ns, 229.66 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | **229.32 ns** | `[228.67 ns, 230.08 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | **228.82 ns** | `[227.88 ns, 230.09 ns]` |
| `admission_reserve_rollback_16k_contexts_no_limits` | **127.53 ns** | `[127.15 ns, 128.00 ns]` |
| `admission_reserve_rollback_16k_contexts` | **202.70 ns** | `[201.09 ns, 204.89 ns]` |
| `admission_reserve_rollback_4k_contexts_default_cache` | **239.76 ns** | `[238.68 ns, 241.16 ns]` |
| `admission_epoch_invalidation_and_warmup_64_contexts` | **16.624 µs** | `[16.470 µs, 16.821 µs]` |
| `admission_reserve_rollback_hold` | **115.69 ns** | `[115.60 ns, 115.80 ns]` |
| `admission_reserve_rollback_token` | **115.96 ns** | `[115.79 ns, 116.14 ns]` |
| `admission_cand_mark_move_p1_r100` | **1.4583 µs** | `[1.4544 µs, 1.4634 µs]` |
| `admission_cand_mark_move_versioned_p1_r100` | **1.4560 µs** | `[1.4530 µs, 1.4594 µs]` |
| `admission_all_pos_marks_move_p1_r100` | **1.4573 µs** | `[1.4551 µs, 1.4598 µs]` |
| `admission_all_pos_marks_move_versioned_p1_r100` | **1.4540 µs** | `[1.4530 µs, 1.4552 µs]` |
| `admission_unrelated_acct_mark_move_p1_r100` | **253.37 ns** | `[253.18 ns, 253.60 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | **238.12 ns** | `[237.83 ns, 238.47 ns]` |
| `admission_cand_mark_move_p32_r100` | **457.39 ns** | `[456.68 ns, 458.11 ns]` |
| `admission_cand_mark_move_versioned_p32_r100` | **208.12 ns** | `[205.29 ns, 212.13 ns]` |
| `admission_all_pos_marks_move_p32_r100` | **2.5509 µs** | `[2.5487 µs, 2.5533 µs]` |
| `admission_all_pos_marks_move_versioned_p32_r100` | **2.5539 µs** | `[2.5441 µs, 2.5693 µs]` |
| `admission_unrelated_acct_mark_move_p32_r100` | **494.37 ns** | `[493.70 ns, 495.22 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | **240.18 ns** | `[239.68 ns, 240.85 ns]` |
| `admission_cand_mark_move_p100_r1000` | **1.0737 µs** | `[1.0713 µs, 1.0768 µs]` |
| `admission_cand_mark_move_versioned_p100_r1000` | **285.84 ns** | `[285.10 ns, 287.11 ns]` |
| `admission_all_pos_marks_move_p100_r1000` | **17.681 µs** | `[17.636 µs, 17.738 µs]` |
| `admission_all_pos_marks_move_versioned_p100_r1000` | **17.633 µs** | `[17.598 µs, 17.678 µs]` |
| `admission_unrelated_acct_mark_move_p100_r1000` | **1.0298 µs** | `[1.0288 µs, 1.0310 µs]` |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | **240.10 ns** | `[239.81 ns, 240.43 ns]` |
| `portfolio_greeks_evaluate` | **56.467 ns** | `[56.336 ns, 56.593 ns]` |
| `portfolio_greeks_apply_fill` | **57.134 ns** | `[56.948 ns, 57.352 ns]` |
| `stress_grid_500_options_15_scenarios` | **10.632 µs** | `[10.606 µs, 10.662 µs]` |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | **22.634 µs** | `[22.597 µs, 22.677 µs]` |
| `ledoit_wolf_cov_32x32` | **33.919 µs** | `[33.875 µs, 33.972 µs]` |
| `mc_var_10k_paths_10_assets` | **537.97 µs** | `[535.50 µs, 540.82 µs]` |
| `mc_var_10k_paths_50_assets` | **3.3435 ms** | `[3.3298 ms, 3.3583 ms]` |

### Baseline vs Design Targets

| Path / Benchmark | Measured p50 (`throughput_bench`) | Criterion Estimate | Design Target | Status |
|---|---:|---:|---:|---|
| `hierarchical_gate_6level` (uncompiled `evaluate`) | 380.20 ns | 320.83 ns | `< 15 ns p50` | Above target (6-level rule compilation + `ScopeOrderLedger` lookups) |
| `hierarchical_gate_6level_compiled_replaced` | 82.03 ns | 80.536 ns | `< 15 ns p50` | Above target (`compile_rule` eliminated; 6-level `ScopeOrderLedger` lookups remain) |
| `admission_reserve_commit_100_resting` (static marks) | 246.09 ns | 236.72 ns | `< 45 ns p50` | Above target (`O(1)` in `R` with cached line reqs, but full lifecycle + `ScopeOrderLedger` + host queries exceed 45 ns) |
| `dense_scenario_cache_s15_evaluate_candidate_delta` (`O(S)`, `S = 15`) | 15.18 ns | 15.304 ns | `< 90 ns p50` | **Within target** (`evaluate_portfolio_b` full recompute is 417.31 ns) |
| `dense_scenario_cache_s15_apply_leg_delta` (`O(S)`, `S = 15`) | 22.62 ns | 23.550 ns | `< 90 ns p50` | **Within target** |
| `portfolio_greeks_apply_fill` (`500` pos., `10` underlyings) | 56.27 ns | 57.134 ns | `< 25 ns` | Above target (`BTreeMap` lookups on `(UnderlyingId, ExpiryBucket)` & `ExpiryBucket` + `Decimal` arithmetic) |
| `stress_grid_500_options_15_scenarios` | 10.67 µs | 10.632 µs | `< 15 µs p50` | **Within target** |
| `mc_var_10k_paths_50_assets` (dense cov.) | 3.680 ms | 3.344 ms | `< 5 ms p50` | **Within target** |

## Architecture & Remaining Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache::evaluate_candidate` (non-fallback path, and fallback path once `fallback_resting_scratch` is warm) execute with **0 heap allocations** after startup registration.
   - `AdmissionGate::{reserve, reserve_with_positions_version, resize, commit, on_fill, rollback, rollback_token, release}` uses open-addressing `SlotHashTable` indices, dense `< 4_096` vectors, intrusive per-line lists, 4-way generation-stamped `RuleCache` tags/bodies, and reusable scratch buffers, executing with **0 heap allocations** across dense and sparse `OrderId`/`InstrumentId`/`ScopeKey` tuples when capacities are sized (`AdmissionGateConfig::with_capacities`, `reserve_order_capacity`, and `reserve_rule_cache_with_bodies`) and `(account, instrument)` pairs / scopes are pre-registered (`pre_register` / `pre_register_instruments` / `register_scope`).
   - First-touch orders on un-registered sparse instruments or exceeding `initial_order_capacity` still allocate when growing internal tables (`SlotHashTable`, `acct_lines`, `live_orders`).

2. **Rule cache, epoch invalidation, and token rollback (`AdmissionGate`)**:
   - **4-way set-associative `RuleCache` + pre-sized body pool (`#64`, `#95`)**: With `reserve_rule_cache_with_bodies(65_536, 16_384)` and `16,384` distinct per-strategy `max_gross_notional` limits across all 6 scopes, `admission_reserve_rollback_16k_contexts` runs in `200.52 ns p50` (`202.70 ns` Criterion, `4.99 M ops/s`) vs `134.11 ns p50` (`127.53 ns` Criterion) with no limits (`admission_reserve_rollback_16k_contexts_no_limits`). On the unsized default `2,048`-slot cache across `4,096` distinct 6-level contexts (`admission_reserve_rollback_4k_contexts_default_cache`), thrashing increases latency to `242.19 ns p50` (`239.76 ns` Criterion).
   - **`O(1)` lazy epoch invalidation (`#96`)**: Bumping `config_epoch` via `set_scope_limits` and immediately warming up `64` rotating contexts (`admission_epoch_invalidation_and_warmup_64_contexts`) completes in `17.98 µs p50` (`16.62 µs` Criterion, `~260–281 ns` per compiled + reserved context) without scanning previously populated rule-cache bodies.
   - **Self-locating gate-bound `rollback_token` (`#78`, `#92`, `#94`)**: `admission_reserve_rollback_token` (`115.89 ns p50`, `115.96 ns` Criterion) matches direct `admission_reserve_rollback_hold` (`116.38 ns p50`, `115.69 ns` Criterion) via direct slot indexing + 40-bit generation verification.

3. **Admission scaling & moving-mark behavior**:
   - **No gate-wide slab scan**: `reserve_4096_peak_slab_1000_unrelated` runs in `130.19 ns p50` (`130.06 ns` Criterion) and `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` runs in `226.56 ns p50` (`228.82 ns` Criterion), constant regardless of unrelated accounts or freed slab slots.
   - **Per-line intrusive lists & cross-account mark isolation**:
     - When `AccountId(2)` moves an unrelated mark (`9_000_000`) between reserves of `AccountId(1)`, `AccountId(1)`'s resting orders (`R` = 100 or 1,000) are untouched: `admission_unrelated_acct_mark_move_versioned_p{1,32,100}_r{100,100,1000}` stays flat at `238.12–240.18 ns` Criterion (`238.28–240.91 ns p50`). Without `positions_version`, `admission_unrelated_acct_mark_move_p{1,32,100}_r{100,100,1000}` scales linearly in `P` (`253.37 ns` -> `494.37 ns` -> `1.03 µs`) due to `open_positions` sweep.
     - When only the candidate's mark oscillates (`100 <-> 101`), `AdmissionGate` refreshes only the candidate instrument's intrusive order list (`O(R_line)`): `208.12 ns` Criterion at `(32, 100)` (~3 orders/line) and `285.84 ns` at `(100, 1000)` (10 orders/line) via `reserve_with_positions_version`, vs `1.456 µs` when all `100` orders sit on a single instrument (`(1, 100)`).
     - When all `P` position marks move simultaneously (`100 <-> 101`), cost scales linearly `O(P + R)` (`1.45 µs` at `(1, 100)`, `2.55 µs` at `(32, 100)`, `17.63–17.68 µs` at `(100, 1000)`) because every instrument line's resting orders must be repriced.
   - **Remaining admission gap (`< 45 ns` target)**: Even on static marks with `(P=1, R=0)`, `reserve` + `rollback` is `116.38 ns p50` (`115.69 ns` Criterion) and `reserve` + `commit` + `release` is `245.61 ns p50` (`239.50 ns` Criterion) due to host trait calls, mark recording, scope checks, and hold lifecycle bookkeeping.

4. **Caches, `MarginRsOracle`, Greeks, and Stress Grid**:
   - **`IncrementalAccountCache`**: Uses a pre-allocated slab + `InstSlotMap` hash table (`LineTable`), avoiding `BTreeMap` node churn. `evaluate_candidate_versioned` stays `O(1)` (`46.05 ns` Criterion / `45.00 ns p50` equal mark; `54.53 ns` Criterion / `54.69 ns p50` differing mark with empty line `0`; `62.81 ns` Criterion / `60.30 ns p50` differing mark with populated line `0` via `#45` overlay memoization) even at `100` positions + `100` resting orders, whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.28 µs` Criterion / `1.33 µs p50`).
   - **`MarginRsOracle` (`#79`, `#80`)**: Precompiled tiers and `O(1)` generation-stamped `OracleSlotMap` evaluate `64` positions + `64` resting orders across `5` tiers at `18`-dp wide arithmetic (`margin_rs_oracle_wide_64p_64r_5tier_18dp`) in `23.20 µs p50` (`22.63 µs` Criterion).
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.18 ns p50`, `apply_leg_delta` `22.62 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`417.31 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `56.27 ns p50` (`57.13 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `10.67 µs p50` (`10.63 µs` Criterion), within the `< 15 µs` target.
