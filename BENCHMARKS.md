# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-10 refresh at `a5d769c` + `perf/r10-overlay-flows-benches-and-benchmarks-md`) and compares measured performance against architectural design targets.

## Environment & Profile

- **Hardware**: Apple M5 Max (`arm64`)
- **Compiler**: `rustc 1.99.1 (58cf8f9c3 2026-10-13)` (Rust Edition 2024)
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
  - `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` and `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` exercise repeated `O(1)` per-line overlay memo hits on line `0` (`mark 101` vs `100`, `ZeroFeeModel`, `P = 100, R = 100`).
  - Realistic differing-mark overlay flows (`#45`, `#107`, `#109`) with `ProportionalFeeModel` and distinct per-order limit prices (`R_line = 100` resting orders on line `0`):
    - **Flow C** (`incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r`): `evaluate_candidate_versioned` on line `0` (`mark 101` vs `100`) interleaved with `apply_order` + `remove_order` on line `1` (`P = 100, R = 10_000`), verifying unrelated-line mutations preserve line `0`'s `O(1)` per-line memo.
    - **Flow D** (`incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r`): alternating `evaluate_candidate_versioned` between lines `0` and `1` at differing marks (`101` vs `100`, `P = 100, R = 10_000`), verifying both per-line memos stay `O(1)` simultaneously.
    - **Flow E** (`incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_{100p_10000r,1000p_100000r}`): oscillating candidate mark `101 <-> 102` on line `0`, forcing a per-line memo miss on every call (`O(R_line)` intrusive resting-index scan) at both `(P=100, R=10_000)` and `(P=1_000, R=100_000)` (`R_line = 100` in both) to demonstrate `O(R_line)` scaling independent of `R_total`.
    - **Forwarding `FeeModel` without `schedule_identity`** (`#107`): `NoIdForwardingFeeModel(ProportionalFeeModel)` inheriting default `schedule_identity() -> None` at `P = 100, R = 10_000` (`R_line = 100`), contrasting `FeeTreatment::RestingFeesIncluded` (`incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r`, `O(R_line)` unmemoizable miss path) vs `FeeTreatment::Adr0014` (`incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r`, `O(1)` fee-free overlay memo hit).
  - `incremental_cache_incremental_cycle` exercises `apply_order` + `on_mark_with_losses` + `on_mark` + `on_fill` across oscillating marks (`100 <-> 101`) with `100` positions.
  - `dense_scenario_cache_s15` measures full portfolio recomputation (`evaluate_portfolio_b`, `20` legs × `20` orders, `S = 15`), while `dense_scenario_cache_s15_apply_leg_delta` and `dense_scenario_cache_s15_evaluate_candidate_delta` measure the `O(S)` incremental API (`S = 15`).
  - `admission` benches cover:
    - Static-mark `reserve` + `commit` + `release`, a `4,096` peak slab with `1,000` unrelated accounts, and scoped pending/freed-slab scaling.
    - Rule-cache scaling (`#64`, `#95`, `#96`, `#108`): `admission_reserve_rollback_16k_contexts_no_limits` (`65,536` tag slots), `admission_reserve_rollback_16k_contexts` (`reserve_rule_cache_with_bodies(65_536, 16_384)` with 6-level limits and `16,384` distinct per-strategy `max_gross_notional` thresholds), `admission_reserve_rollback_4k_contexts_default_cache` (unsized default `512 × 4 = 2,048`-slot cache across `4,096` 6-level contexts), `admission_clone_with_cap_16k_contexts_reserve_rollback` (standby gate via `clone_with_cap` preserving pre-sized rule-cache/body-pool capacities across `16,384` contexts), and `admission_epoch_invalidation_and_warmup_64_contexts` (`set_scope_limits` epoch bump followed by `64` rotating reserves across `16,384` pre-sized contexts).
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
| `evaluate_approve_dense_1024` | 4096 | 2.42 | 2.48 | 2.63 | 3.04 | 2.43 | 410.19 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 8.54 | 8.88 | 9.38 | 18.81 | 8.53 | 117.10 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 2.21 | 2.61 | 2.70 | 9.04 | 2.30 | 433.20 M ops/s |
| `evaluate_reduce_only` | 4096 | 3.52 | 3.58 | 11.57 | 126.71 | 3.71 | 268.77 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.57 | 0.59 | 0.59 | 0.65 | 0.59 | 1685.61 M ops/s |
| `hierarchical_gate_6level` | 64 | 512.38 | 705.73 | 742.84 | 1011.08 | 552.39 | 1.81 M ops/s |
| `hierarchical_gate_6level_compiled_replaced` | 64 | 82.03 | 121.09 | 356.77 | 544.27 | 99.33 | 10.03 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.76 | 2.99 | 3.01 | 6.11 | 2.74 | 364.44 M ops/s |
| `incremental_cache_evaluate` | 512 | 55.83 | 82.85 | 83.90 | 106.04 | 66.07 | 15.12 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 63.15 | 100.26 | 103.60 | 147.79 | 73.25 | 13.64 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 70.07 | 71.04 | 83.25 | 494.87 | 65.24 | 15.32 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | 512 | 88.05 | 90.66 | 94.56 | 279.95 | 77.63 | 12.87 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | 512 | 58.92 | 60.87 | 61.28 | 124.51 | 59.22 | 16.87 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | 128 | 253.58 | 373.70 | 406.25 | 723.30 | 271.38 | 3.68 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | 512 | 73.97 | 111.90 | 119.87 | 263.67 | 83.98 | 11.90 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | 64 | 2585.30 | 4024.09 | 4194.02 | 4841.16 | 2708.53 | 0.37 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | 64 | 2583.98 | 2666.02 | 2965.50 | 4037.11 | 2602.41 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | 64 | 2536.45 | 2566.41 | 2632.17 | 2822.92 | 2538.18 | 0.39 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | 512 | 69.50 | 69.99 | 71.12 | 78.37 | 69.39 | 14.40 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1343.09 | 1345.70 | 1378.91 | 1886.72 | 1339.85 | 0.75 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 305.99 | 429.04 | 433.59 | 559.57 | 317.00 | 3.15 M ops/s |
| `dense_scenario_cache_s15` *(full recompute)* | 128 | 417.64 | 631.18 | 640.95 | 718.42 | 430.26 | 2.32 M ops/s |
| `dense_scenario_cache_s15_apply_leg_delta` | 1024 | 22.75 | 23.11 | 23.68 | 31.25 | 22.80 | 43.82 M ops/s |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | 1024 | 15.34 | 15.54 | 16.11 | 19.17 | 15.38 | 64.92 M ops/s |
| `admission_reserve_commit_release` | 256 | 221.68 | 239.09 | 319.17 | 418.46 | 225.40 | 4.43 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 222.82 | 227.05 | 231.45 | 266.60 | 223.47 | 4.47 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 222.00 | 239.59 | 242.19 | 363.28 | 224.80 | 4.44 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 483.09 | 492.19 | 510.44 | 791.66 | 485.03 | 2.06 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 479.25 | 494.88 | 505.25 | 520.75 | 482.60 | 2.06 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 130.19 | 135.44 | 140.62 | 210.94 | 130.69 | 7.57 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | 16 | 231.81 | 237.00 | 239.62 | 242.19 | 232.99 | 4.26 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | 16 | 231.75 | 237.00 | 250.00 | 500.00 | 232.32 | 4.28 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | 16 | 231.75 | 239.62 | 255.19 | 273.44 | 232.29 | 4.28 M ops/s |
| `admission_reserve_rollback_16k_contexts_no_limits` | 64 | 136.06 | 146.48 | 152.34 | 207.69 | 135.94 | 7.34 M ops/s |
| `admission_reserve_rollback_16k_contexts` | 64 | 227.86 | 308.59 | 346.36 | 598.95 | 233.95 | 4.27 M ops/s |
| `admission_reserve_rollback_4k_contexts_default_cache` | 64 | 236.33 | 247.41 | 251.30 | 304.69 | 237.46 | 4.20 M ops/s |
| `admission_clone_with_cap_16k_contexts_reserve_rollback` | 64 | 199.22 | 208.98 | 215.50 | 274.73 | 197.88 | 5.04 M ops/s |
| `admission_epoch_invalidation_and_warmup_64_contexts` | 4 | 16479.25 | 17145.75 | 17323.00 | 20073.00 | 16385.90 | 0.06 M ops/s |
| `admission_reserve_rollback_hold` | 256 | 115.89 | 119.14 | 121.75 | 165.86 | 116.66 | 8.57 M ops/s |
| `admission_reserve_rollback_token` | 256 | 117.51 | 119.63 | 121.91 | 158.20 | 117.69 | 8.49 M ops/s |
| `admission_cand_mark_move_p1_r100` | 128 | 1459.31 | 1488.28 | 1541.34 | 1588.22 | 1460.89 | 0.68 M ops/s |
| `admission_cand_mark_move_versioned_p1_r100` | 128 | 1437.17 | 1466.47 | 1527.34 | 1555.02 | 1442.68 | 0.69 M ops/s |
| `admission_all_pos_marks_move_p1_r100` | 128 | 1443.69 | 1467.77 | 1528.32 | 1544.60 | 1448.56 | 0.69 M ops/s |
| `admission_all_pos_marks_move_versioned_p1_r100` | 128 | 1450.20 | 1476.56 | 1519.53 | 1554.03 | 1454.86 | 0.69 M ops/s |
| `admission_unrelated_acct_mark_move_p1_r100` | 128 | 251.95 | 254.23 | 260.74 | 268.23 | 252.38 | 3.96 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | 128 | 237.63 | 242.19 | 246.75 | 327.15 | 238.69 | 4.19 M ops/s |
| `admission_cand_mark_move_p32_r100` | 64 | 454.44 | 457.67 | 472.02 | 613.28 | 455.44 | 2.19 M ops/s |
| `admission_cand_mark_move_versioned_p32_r100` | 64 | 204.42 | 206.38 | 208.34 | 225.91 | 204.37 | 4.88 M ops/s |
| `admission_all_pos_marks_move_p32_r100` | 32 | 2509.12 | 2545.59 | 2574.22 | 2630.19 | 2513.97 | 0.40 M ops/s |
| `admission_all_pos_marks_move_versioned_p32_r100` | 32 | 2509.12 | 2546.88 | 2575.53 | 2630.22 | 2514.15 | 0.40 M ops/s |
| `admission_unrelated_acct_mark_move_p32_r100` | 64 | 491.53 | 496.73 | 507.81 | 511.06 | 492.16 | 2.03 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | 64 | 239.58 | 241.55 | 250.00 | 271.48 | 239.68 | 4.17 M ops/s |
| `admission_cand_mark_move_p100_r1000` | 32 | 1079.44 | 1087.25 | 1115.88 | 3192.72 | 1084.96 | 0.92 M ops/s |
| `admission_cand_mark_move_versioned_p100_r1000` | 32 | 282.56 | 286.47 | 296.88 | 316.41 | 283.42 | 3.52 M ops/s |
| `admission_all_pos_marks_move_p100_r1000` | 8 | 17406.25 | 17619.88 | 18901.12 | 18979.25 | 17434.85 | 0.06 M ops/s |
| `admission_all_pos_marks_move_versioned_p100_r1000` | 8 | 17380.25 | 17661.50 | 18885.38 | 19260.38 | 17422.40 | 0.06 M ops/s |
| `admission_unrelated_acct_mark_move_p100_r1000` | 32 | 1024.75 | 1035.16 | 1059.88 | 1420.56 | 1028.01 | 0.97 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | 32 | 238.28 | 242.19 | 251.31 | 264.31 | 238.98 | 4.17 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 55.01 | 56.31 | 57.94 | 73.24 | 54.95 | 18.18 M ops/s |
| `portfolio_greeks_apply_fill` | 1024 | 55.95 | 57.09 | 58.27 | 67.63 | 56.05 | 17.84 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 10709.00 | 11042.00 | 11541.00 | 12042.00 | 10760.55 | 0.09 M ops/s |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | 4 | 22802.00 | 23104.00 | 23968.75 | 25812.50 | 22844.42 | 0.04 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 33927.00 | 34427.00 | 36489.50 | 37072.75 | 34000.98 | 0.03 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 555041.00 | 569375.00 | 581958.00 | 581958.00 | 556285.01 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 3429750.00 | 3490167.00 | 3510125.00 | 3510125.00 | 3427739.18 | 0.00 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Point Estimate | Confidence Interval (95%) |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.6226 ns** | `[2.5782 ns, 2.6776 ns]` |
| `evaluate_approve_sparse_1024` | **9.4920 ns** | `[9.2714 ns, 9.7357 ns]` |
| `evaluate_reject_position_limit` | **2.5900 ns** | `[2.5751 ns, 2.6023 ns]` |
| `evaluate_reduce_only` | **2.7029 ns** | `[2.6871 ns, 2.7195 ns]` |
| `evaluate_kill_switch_halted` | **990.29 ps** | `[940.52 ps, 1.0495 ns]` |
| `hierarchical_gate_6level` | **321.37 ns** | `[310.96 ns, 333.09 ns]` |
| `hierarchical_gate_6level_compiled_replaced` | **81.136 ns** | `[80.906 ns, 81.413 ns]` |
| `scaled_token_bucket_consume` | **1.9313 ns** | `[1.8988 ns, 1.9728 ns]` |
| `incremental_cache_evaluate` | **59.602 ns** | `[58.344 ns, 60.987 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **76.242 ns** | `[73.027 ns, 79.957 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **46.333 ns** | `[46.224 ns, 46.455 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | **57.649 ns** | `[57.567 ns, 57.743 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | **60.498 ns** | `[60.427 ns, 60.576 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | **254.56 ns** | `[253.77 ns, 255.67 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | **73.358 ns** | `[73.041 ns, 73.949 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | **2.5890 µs** | `[2.5806 µs, 2.6026 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | **2.5781 µs** | `[2.5750 µs, 2.5818 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | **2.5453 µs** | `[2.5398 µs, 2.5530 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | **70.819 ns** | `[70.727 ns, 70.925 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.3286 µs** | `[1.3249 µs, 1.3352 µs]` |
| `incremental_cache_incremental_cycle` | **299.91 ns** | `[299.56 ns, 300.33 ns]` |
| `dense_scenario_cache_s15` *(full recompute)* | **403.14 ns** | `[401.75 ns, 404.59 ns]` |
| `dense_scenario_cache_s15_apply_leg_delta` | **24.275 ns** | `[24.242 ns, 24.308 ns]` |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | **15.251 ns** | `[15.230 ns, 15.272 ns]` |
| `admission_reserve_commit_release` | **229.92 ns** | `[229.69 ns, 230.16 ns]` |
| `admission_reserve_commit_release_sparse_id` | **232.22 ns** | `[231.93 ns, 232.50 ns]` |
| `admission_reserve_commit_100_resting` | **222.13 ns** | `[221.28 ns, 223.03 ns]` |
| `admission_reserve_commit_32pos_0_resting` | **480.81 ns** | `[480.33 ns, 481.38 ns]` |
| `admission_reserve_commit_32pos_100_resting` | **474.37 ns** | `[473.76 ns, 475.02 ns]` |
| `reserve_4096_peak_slab_1000_unrelated` | **129.94 ns** | `[129.24 ns, 131.02 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | **229.75 ns** | `[229.44 ns, 230.09 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | **230.43 ns** | `[230.06 ns, 230.82 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | **230.79 ns** | `[230.42 ns, 231.18 ns]` |
| `admission_reserve_rollback_16k_contexts_no_limits` | **128.15 ns** | `[127.44 ns, 128.95 ns]` |
| `admission_reserve_rollback_16k_contexts` | **198.94 ns** | `[197.24 ns, 200.95 ns]` |
| `admission_reserve_rollback_4k_contexts_default_cache` | **241.28 ns** | `[240.13 ns, 242.41 ns]` |
| `admission_clone_with_cap_16k_contexts_reserve_rollback` | **205.38 ns** | `[202.81 ns, 208.18 ns]` |
| `admission_epoch_invalidation_and_warmup_64_contexts` | **17.026 µs** | `[16.851 µs, 17.222 µs]` |
| `admission_reserve_rollback_hold` | **115.70 ns** | `[115.46 ns, 116.00 ns]` |
| `admission_reserve_rollback_token` | **117.98 ns** | `[117.79 ns, 118.18 ns]` |
| `admission_cand_mark_move_p1_r100` | **1.4509 µs** | `[1.4464 µs, 1.4569 µs]` |
| `admission_cand_mark_move_versioned_p1_r100` | **1.4328 µs** | `[1.4285 µs, 1.4370 µs]` |
| `admission_all_pos_marks_move_p1_r100` | **1.4749 µs** | `[1.4699 µs, 1.4804 µs]` |
| `admission_all_pos_marks_move_versioned_p1_r100` | **1.4847 µs** | `[1.4773 µs, 1.4961 µs]` |
| `admission_unrelated_acct_mark_move_p1_r100` | **260.20 ns** | `[257.32 ns, 263.59 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | **241.30 ns** | `[239.14 ns, 244.51 ns]` |
| `admission_cand_mark_move_p32_r100` | **460.51 ns** | `[458.76 ns, 463.40 ns]` |
| `admission_cand_mark_move_versioned_p32_r100` | **217.03 ns** | `[211.41 ns, 223.19 ns]` |
| `admission_all_pos_marks_move_p32_r100` | **2.5803 µs** | `[2.5738 µs, 2.5884 µs]` |
| `admission_all_pos_marks_move_versioned_p32_r100` | **3.0425 µs** | `[2.8235 µs, 3.2833 µs]` |
| `admission_unrelated_acct_mark_move_p32_r100` | **499.84 ns** | `[499.30 ns, 500.52 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | **245.85 ns** | `[243.29 ns, 248.72 ns]` |
| `admission_cand_mark_move_p100_r1000` | **1.0936 µs** | `[1.0875 µs, 1.1024 µs]` |
| `admission_cand_mark_move_versioned_p100_r1000` | **296.65 ns** | `[289.52 ns, 305.28 ns]` |
| `admission_all_pos_marks_move_p100_r1000` | **17.838 µs** | `[17.790 µs, 17.900 µs]` |
| `admission_all_pos_marks_move_versioned_p100_r1000` | **18.113 µs** | `[17.977 µs, 18.285 µs]` |
| `admission_unrelated_acct_mark_move_p100_r1000` | **1.7301 µs** | `[1.6486 µs, 1.8196 µs]` |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | **249.93 ns** | `[247.30 ns, 252.63 ns]` |
| `portfolio_greeks_evaluate` | **61.856 ns** | `[60.904 ns, 62.985 ns]` |
| `portfolio_greeks_apply_fill` | **58.252 ns** | `[57.893 ns, 58.734 ns]` |
| `stress_grid_500_options_15_scenarios` | **10.661 µs** | `[10.603 µs, 10.732 µs]` |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | **23.747 µs** | `[23.374 µs, 24.180 µs]` |
| `ledoit_wolf_cov_32x32` | **34.178 µs** | `[34.114 µs, 34.269 µs]` |
| `mc_var_10k_paths_10_assets` | **607.85 µs** | `[596.40 µs, 619.90 µs]` |
| `mc_var_10k_paths_50_assets` | **3.5331 ms** | `[3.5047 ms, 3.5641 ms]` |

### Baseline vs Design Targets

| Path / Benchmark | Measured p50 (`throughput_bench`) | Criterion Estimate | Design Target | Status |
|---|---:|---:|---:|---|
| `hierarchical_gate_6level` (uncompiled `evaluate`) | 512.38 ns | 321.37 ns | `< 15 ns p50` | Above target (6-level rule compilation + `ScopeOrderLedger` lookups) |
| `hierarchical_gate_6level_compiled_replaced` | 82.03 ns | 81.136 ns | `< 15 ns p50` | Above target (`compile_rule` eliminated; 6-level `ScopeOrderLedger` lookups remain) |
| `admission_reserve_commit_100_resting` (static marks) | 222.00 ns | 222.13 ns | `< 45 ns p50` | Above target (`O(1)` in `R` with cached line reqs, but full lifecycle + `ScopeOrderLedger` + host queries exceed 45 ns) |
| `dense_scenario_cache_s15_evaluate_candidate_delta` (`O(S)`, `S = 15`) | 15.34 ns | 15.251 ns | `< 90 ns p50` | **Within target** (`evaluate_portfolio_b` full recompute is 417.64 ns) |
| `dense_scenario_cache_s15_apply_leg_delta` (`O(S)`, `S = 15`) | 22.75 ns | 24.275 ns | `< 90 ns p50` | **Within target** |
| `portfolio_greeks_apply_fill` (`500` pos., `10` underlyings) | 55.95 ns | 58.252 ns | `< 25 ns` | Above target (`BTreeMap` lookups on `(UnderlyingId, ExpiryBucket)` & `ExpiryBucket` + `Decimal` arithmetic) |
| `stress_grid_500_options_15_scenarios` | 10.71 µs | 10.661 µs | `< 15 µs p50` | **Within target** |
| `mc_var_10k_paths_50_assets` (dense cov.) | 3.430 ms | 3.533 ms | `< 5 ms p50` | **Within target** |

## Architecture & Remaining Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache::evaluate_candidate` (non-fallback path, and fallback path once `fallback_resting_scratch` is warm) execute with **0 heap allocations** after startup registration.
   - `AdmissionGate::{reserve, reserve_with_positions_version, resize, commit, on_fill, rollback, rollback_token, release}` uses open-addressing `SlotHashTable` indices, dense `< 4_096` vectors, intrusive per-line lists, 4-way generation-stamped `RuleCache` tags/bodies, and reusable scratch buffers, executing with **0 heap allocations** across dense and sparse `OrderId`/`InstrumentId`/`ScopeKey` tuples when capacities are sized (`AdmissionGateConfig::with_capacities`, `reserve_order_capacity`, and `reserve_rule_cache_with_bodies`) and `(account, instrument)` pairs / scopes are pre-registered (`pre_register` / `pre_register_instruments` / `register_scope`).
   - First-touch orders on un-registered sparse instruments or exceeding `initial_order_capacity` still allocate when growing internal tables (`SlotHashTable`, `acct_lines`, `live_orders`).

2. **Rule cache, epoch invalidation, clone failover, and token rollback (`AdmissionGate`)**:
   - **4-way set-associative `RuleCache` + pre-sized body pool (`#64`, `#95`)**: With `reserve_rule_cache_with_bodies(65_536, 16_384)` and `16,384` distinct per-strategy `max_gross_notional` limits across all 6 scopes, `admission_reserve_rollback_16k_contexts` runs in `227.86 ns p50` (`198.94 ns` Criterion, `4.27 M ops/s`) vs `136.06 ns p50` (`128.15 ns` Criterion) with no limits (`admission_reserve_rollback_16k_contexts_no_limits`). On the unsized default `2,048`-slot cache across `4,096` distinct 6-level contexts (`admission_reserve_rollback_4k_contexts_default_cache`), thrashing increases latency to `236.33 ns p50` (`241.28 ns` Criterion).
   - **Standby failover capacity preservation (`#108`)**: `clone` and `clone_with_cap` preserve the primary gate's rule-cache tag-table and compiled body-pool capacities, so `admission_clone_with_cap_16k_contexts_reserve_rollback` runs in `199.22 ns p50` (`205.38 ns` Criterion, `5.04 M ops/s`) across all `16,384` contexts with zero failover cache thrashing.
   - **`O(1)` lazy epoch invalidation (`#96`)**: Bumping `config_epoch` via `set_scope_limits` and immediately warming up `64` rotating contexts (`admission_epoch_invalidation_and_warmup_64_contexts`) completes in `16.48 µs p50` (`17.03 µs` Criterion, `~257–266 ns` per compiled + reserved context) without scanning previously populated rule-cache bodies.
   - **Self-locating gate-bound `HoldToken` (`#78`, `#92`, `#94`, `#110`)**: `admission_reserve_rollback_token` (`117.51 ns p50`, `117.98 ns` Criterion) matches direct `admission_reserve_rollback_hold` (`115.89 ns p50`, `115.70 ns` Criterion) via direct slot indexing + 40-bit generation verification with separated `gate_id` and replayable `raw_token`.

3. **Admission scaling & moving-mark behavior**:
   - **No gate-wide slab scan**: `reserve_4096_peak_slab_1000_unrelated` runs in `130.19 ns p50` (`129.94 ns` Criterion) and `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` runs in `231.75 ns p50` (`230.79 ns` Criterion), constant regardless of unrelated accounts or freed slab slots.
   - **Per-line intrusive lists & cross-account mark isolation**:
     - When `AccountId(2)` moves an unrelated mark (`9_000_000`) between reserves of `AccountId(1)`, `AccountId(1)`'s resting orders (`R` = 100 or 1,000) are untouched: `admission_unrelated_acct_mark_move_versioned_p{1,32,100}_r{100,100,1000}` stays flat at `241.30–249.93 ns` Criterion (`237.63–239.58 ns p50`). Without `positions_version`, `admission_unrelated_acct_mark_move_p{1,32,100}_r{100,100,1000}` scales linearly in `P` (`260.20 ns` -> `499.84 ns` -> `1.73 µs` Criterion) due to `open_positions` sweep.
     - When only the candidate's mark oscillates (`100 <-> 101`), `AdmissionGate` refreshes only the candidate instrument's intrusive order list (`O(R_line)`): `217.03 ns` Criterion at `(32, 100)` (~3 orders/line) and `296.65 ns` at `(100, 1000)` (10 orders/line) via `reserve_with_positions_version`, vs `1.433 µs` when all `100` orders sit on a single instrument (`(1, 100)`).
     - When all `P` position marks move simultaneously (`100 <-> 101`), cost scales linearly `O(P + R)` (`1.47–1.48 µs` at `(1, 100)`, `2.58–3.04 µs` at `(32, 100)`, `17.84–18.11 µs` at `(100, 1000)`) because every instrument line's resting orders must be repriced.
   - **Remaining admission gap (`< 45 ns` target)**: Even on static marks with `(P=1, R=0)`, `reserve` + `rollback` is `115.89 ns p50` (`115.70 ns` Criterion) and `reserve` + `commit` + `release` is `221.68 ns p50` (`229.92 ns` Criterion) due to host trait calls, mark recording, scope checks, and hold lifecycle bookkeeping.

4. **Caches, `MarginRsOracle`, Greeks, and Stress Grid**:
   - **`IncrementalAccountCache` (`#45`, `#107`, `#109`)**: Uses a pre-allocated slab + `InstSlotMap` hash table (`LineTable`), per-line `LineOverlayMemo` entries keyed by `(line_rev, mark, index, fee_identity)`, and an intrusive per-line resting-order index. Equal-mark `evaluate_candidate_versioned` stays `O(1)` (`46.33 ns` Criterion / `70.07 ns p50` at `100p/100r`), whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.33 µs` Criterion / `1.34 µs p50`). On differing candidate marks, complexity depends on memoizability and mark churn:
     - **`O(1)` per-line memo hit** (unchanged `(line_rev, mark, index)` when fee-free / `Adr0014` or when `FeeModel::schedule_identity()` returns `Some(id)`): repeated queries on empty line `0` (`57.65 ns` Criterion / `88.05 ns p50`), populated line `0` with `ZeroFeeModel` (`60.50 ns` Criterion / `58.92 ns p50`), Flow C interleaved with `apply_order`/`remove_order` on another instrument (`254.56 ns` Criterion / `253.58 ns p50` for the full 3-op cycle at `100p/10_000r`), Flow D alternating between two instruments (`73.36 ns` Criterion / `73.97 ns p50` at `100p/10_000r`), and `FeeTreatment::Adr0014` even with `NoIdForwardingFeeModel` returning `schedule_identity() == None` (`70.82 ns` Criterion / `69.50 ns p50`).
     - **`O(R_line)` per-line intrusive-index miss** (not `O(1)` and not `O(R_total)`): occurs on candidate mark ticks (`Flow E`, `101 <-> 102`), on first differing-mark evaluation after a line mutation, or on every evaluation under `FeeTreatment::RestingFeesIncluded` when a custom `FeeModel` returns `schedule_identity() == None` (`overlay_unmemoizable_misses`). Flow E (`R_line = 100`) stays constant across a 10× increase in `R_total`: **`2.589 µs` Criterion (`2.585 µs p50`)** at `(P=100, R=10_000)` and **`2.578 µs` Criterion (`2.584 µs p50`)** at `(P=1_000, R=100_000)`. `NoIdForwardingFeeModel` under `RestingFeesIncluded` (`R_line = 100`) measures **`2.545 µs` Criterion (`2.536 µs p50`)**.
   - **`MarginRsOracle` (`#79`, `#80`)**: Precompiled tiers and `O(1)` generation-stamped `OracleSlotMap` evaluate `64` positions + `64` resting orders across `5` tiers at `18`-dp wide arithmetic (`margin_rs_oracle_wide_64p_64r_5tier_18dp`) in `22.80 µs p50` (`23.75 µs` Criterion).
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.34 ns p50`, `apply_leg_delta` `22.75 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`417.64 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `55.95 ns p50` (`58.25 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `10.71 µs p50` (`10.66 µs` Criterion), within the `< 15 µs` target.
