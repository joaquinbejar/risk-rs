# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-11 refresh at `a598279` + `perf/r11-resting-index-fifo-tick-alloc-benches`) and compares measured performance against architectural design targets.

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
  - `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` and `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` exercise repeated `O(1)` per-line overlay memo hits on line `0` (`mark 101` vs `100`, `ZeroFeeModel`, `P = 100, R = 100`).
  - Realistic differing-mark overlay flows (`#45`, `#107`, `#109`, `#119`, `#120`, `#123`) with `ProportionalFeeModel` and distinct per-order limit prices (`R_line = 100` resting orders on line `0`):
    - **Flow C** (`incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r`): `evaluate_candidate_versioned` on line `0` (`mark 101` vs `100`) interleaved with `apply_order` + `remove_order` on line `1` (`P = 100, R = 10_000`), verifying unrelated-line mutations preserve line `0`'s `O(1)` per-line memo.
    - **Flow D** (`incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r`): alternating `evaluate_candidate_versioned` between lines `0` and `1` at differing marks (`101` vs `100`, `P = 100, R = 10_000`), verifying both per-line memos stay `O(1)` simultaneously.
    - **Flow E** (`incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_{100p_10000r,1000p_100000r}`): oscillating candidate mark `101 <-> 102` on untouched line `0`, forcing a per-line memo miss on every call (`O(R_line)` intrusive resting-index scan, **not** `O(1)` and **not** `O(R_total)`) at both `(P=100, R=10_000)` and `(P=1_000, R=100_000)` (`R_line = 100` in both).
    - **Flow E after `on_mark_with_losses` & live mark ticks** (`#119`, `#120`, `#123`):
      - `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_{100p_10000r,1000p_100000r}`: calls `on_mark_with_losses` on line `0` (`100 -> 101`, setting `resting_marks_dirty[line_0]`) and then oscillates candidate overlay marks `100 <-> 102` (including round-trip back to the original order mark `100`), verifying `O(R_line)` scaling independent of `R_total` via `scan_indexed_line_resting_at_mark` (without falling back to scanning `R_total`).
      - `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_{100p_10000r,1000p_100000r}`: executes a live `on_mark_with_losses` round-trip tick (`100 <-> 101`) followed by `evaluate_candidate_versioned` overlay (`100 <-> 102`) on every iteration across `(P=100, R=10_000)` and `(P=1_000, R=100_000)` (`R_line = 100`), plus setup-time `#120` assertions verifying exact agreement with fresh caches for both mirrored and unmirrored round-trip mark moves.
    - **Forwarding `FeeModel` without `schedule_identity`** (`#107`): `NoIdForwardingFeeModel(ProportionalFeeModel)` inheriting default `schedule_identity() -> None` at `P = 100, R = 10_000` (`R_line = 100`), contrasting `FeeTreatment::RestingFeesIncluded` (`incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r`, `O(R_line)` unmemoizable miss path) vs `FeeTreatment::Adr0014` (`incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r`, `O(1)` fee-free overlay memo hit).
  - **Resting-index FIFO worst-case & pre-sized `apply_order` (`#118`, `#119`, `#123`)**:
    - `incremental_cache_remove_order_fifo_{1000r,10000r}` vs `incremental_cache_remove_order_lifo_10000r`: removes the **oldest** order at the FIFO tail of a single populated line (`R_line = 1_000` or `10_000`) and immediately re-applies it at the list head (advancing a ring cursor so every removal hits the true FIFO tail), compared directly against LIFO head removal at `R_line = 10_000`.
    - `incremental_cache_on_fill_fifo_{1000r,10000r}`: executes a full `on_fill` against the **oldest** alternating `Buy`/`Sell` order at the FIFO tail (`R_line = 1_000` and `10_000`) and re-applies at the list head (keeping `q_lots` bounded in `{10, 15}`).
    - `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` & `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k`: rebuilds with `1,000` orders after `reserve_resting_capacity(10_000)`, then exercises steady-state `apply_order` + `remove_order` at `9,000` live orders and a `9,000`-order fresh `apply_order` burst pushing `resting_arena` from `1,000` to `10,000` (`resting_free_head == EMPTY_NODE`) with zero growth reallocations.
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
| `evaluate_approve_dense_1024` | 4096 | 2.50 | 2.61 | 3.06 | 5.06 | 2.48 | 402.13 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 8.40 | 9.08 | 10.43 | 18.46 | 8.52 | 117.32 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 2.15 | 2.49 | 2.91 | 4.96 | 2.19 | 455.68 M ops/s |
| `evaluate_reduce_only` | 4096 | 2.54 | 2.80 | 3.26 | 5.52 | 2.55 | 391.93 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.71 | 0.79 | 0.95 | 3.03 | 0.73 | 1356.86 M ops/s |
| `hierarchical_gate_6level` | 64 | 320.31 | 374.34 | 410.80 | 629.55 | 317.43 | 3.15 M ops/s |
| `hierarchical_gate_6level_compiled_replaced` | 64 | 77.47 | 80.08 | 97.00 | 381.52 | 76.84 | 12.95 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.71 | 3.02 | 3.54 | 4.30 | 2.77 | 359.67 M ops/s |
| `incremental_cache_evaluate` | 512 | 54.69 | 58.27 | 64.78 | 88.13 | 54.67 | 18.27 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 61.28 | 65.43 | 72.51 | 100.59 | 61.06 | 16.37 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 46.31 | 50.21 | 56.40 | 78.12 | 46.42 | 21.52 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | 512 | 55.18 | 60.71 | 69.01 | 88.22 | 55.16 | 18.11 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | 512 | 59.73 | 62.50 | 69.66 | 90.49 | 59.77 | 16.72 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | 128 | 269.53 | 302.73 | 322.27 | 404.30 | 269.17 | 3.71 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | 512 | 71.94 | 77.47 | 85.86 | 113.44 | 71.57 | 13.96 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | 64 | 2632.17 | 2723.97 | 2892.58 | 2984.38 | 2632.59 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | 64 | 2635.42 | 2778.00 | 4281.89 | 6186.19 | 2670.62 | 0.37 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | 64 | 2615.23 | 2682.30 | 2789.06 | 5445.31 | 2626.27 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | 512 | 67.71 | 69.58 | 74.46 | 105.47 | 68.06 | 14.68 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1270.17 | 1427.08 | 1607.42 | 1839.84 | 1299.98 | 0.77 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 325.84 | 335.28 | 367.52 | 548.17 | 327.27 | 3.05 M ops/s |
| `incremental_cache_remove_order_fifo_1000r` | 256 | 211.59 | 222.17 | 239.42 | 278.65 | 211.97 | 4.72 M ops/s |
| `incremental_cache_remove_order_fifo_10000r` | 256 | 219.24 | 238.93 | 262.21 | 361.49 | 219.36 | 4.56 M ops/s |
| `incremental_cache_remove_order_lifo_10000r` | 256 | 194.34 | 201.82 | 225.10 | 284.18 | 195.34 | 5.12 M ops/s |
| `incremental_cache_on_fill_fifo_1000r` | 256 | 237.47 | 249.35 | 267.90 | 479.33 | 238.30 | 4.19 M ops/s |
| `incremental_cache_on_fill_fifo_10000r` | 256 | 243.00 | 264.32 | 290.04 | 330.89 | 243.80 | 4.10 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | 64 | 2606.12 | 2735.03 | 2911.45 | 3811.84 | 2609.01 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | 64 | 2673.17 | 2812.50 | 2933.59 | 3079.42 | 2672.25 | 0.37 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | 64 | 2596.36 | 2737.62 | 2936.84 | 3034.50 | 2600.75 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | 64 | 2677.08 | 2783.20 | 2929.69 | 3016.28 | 2674.53 | 0.37 M ops/s |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | 256 | 219.24 | 240.89 | 251.14 | 406.09 | 221.15 | 4.52 M ops/s |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | 1 | 1037292.00 | 1343500.00 | 2163666.00 | 2163666.00 | 1136404.94 | 0.00 M ops/s |
| `dense_scenario_cache_s15` *(full recompute)* | 128 | 394.86 | 643.88 | 854.17 | 1131.84 | 425.39 | 2.35 M ops/s |
| `dense_scenario_cache_s15_apply_leg_delta` | 1024 | 23.07 | 30.60 | 40.36 | 61.93 | 23.83 | 41.92 M ops/s |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | 1024 | 15.62 | 15.99 | 16.60 | 29.13 | 15.71 | 63.59 M ops/s |
| `admission_reserve_commit_release` | 256 | 219.24 | 236.49 | 276.04 | 538.09 | 220.94 | 4.52 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 220.38 | 235.84 | 263.84 | 305.18 | 220.73 | 4.53 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 214.84 | 221.34 | 253.25 | 384.77 | 216.05 | 4.62 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 480.47 | 505.22 | 610.66 | 704.44 | 484.48 | 2.06 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 479.12 | 489.62 | 500.00 | 567.75 | 471.39 | 2.11 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 135.44 | 145.81 | 171.88 | 182.25 | 135.16 | 7.32 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | 16 | 234.38 | 244.81 | 304.69 | 812.50 | 239.14 | 4.16 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | 16 | 239.56 | 252.62 | 286.44 | 299.50 | 241.73 | 4.11 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | 16 | 242.19 | 250.00 | 283.88 | 406.25 | 243.19 | 4.09 M ops/s |
| `admission_reserve_rollback_16k_contexts_no_limits` | 64 | 138.02 | 149.09 | 154.95 | 218.75 | 138.34 | 7.21 M ops/s |
| `admission_reserve_rollback_16k_contexts` | 64 | 203.12 | 214.84 | 223.95 | 485.67 | 202.77 | 4.92 M ops/s |
| `admission_reserve_rollback_4k_contexts_default_cache` | 64 | 243.50 | 252.61 | 257.17 | 436.20 | 244.56 | 4.08 M ops/s |
| `admission_clone_with_cap_16k_contexts_reserve_rollback` | 64 | 231.12 | 246.09 | 267.58 | 696.61 | 230.96 | 4.32 M ops/s |
| `admission_epoch_invalidation_and_warmup_64_contexts` | 4 | 17125.00 | 19052.00 | 22427.00 | 23198.00 | 17307.64 | 0.06 M ops/s |
| `admission_reserve_rollback_hold` | 256 | 121.42 | 125.16 | 128.42 | 174.64 | 122.08 | 8.19 M ops/s |
| `admission_reserve_rollback_token` | 256 | 123.86 | 127.28 | 131.67 | 179.20 | 124.37 | 8.03 M ops/s |
| `admission_cand_mark_move_p1_r100` | 128 | 1476.23 | 1554.04 | 1862.95 | 2490.56 | 1490.78 | 0.67 M ops/s |
| `admission_cand_mark_move_versioned_p1_r100` | 128 | 1476.24 | 2292.97 | 2358.73 | 2731.45 | 1535.84 | 0.65 M ops/s |
| `admission_all_pos_marks_move_p1_r100` | 128 | 1491.86 | 1594.73 | 1917.32 | 2544.27 | 1509.02 | 0.66 M ops/s |
| `admission_all_pos_marks_move_versioned_p1_r100` | 128 | 1464.84 | 1501.62 | 1586.91 | 1621.42 | 1470.83 | 0.68 M ops/s |
| `admission_unrelated_acct_mark_move_p1_r100` | 128 | 255.21 | 262.70 | 273.44 | 379.23 | 257.00 | 3.89 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | 128 | 238.60 | 249.35 | 250.98 | 308.59 | 240.00 | 4.16 M ops/s |
| `admission_cand_mark_move_p32_r100` | 64 | 475.91 | 488.94 | 556.64 | 659.50 | 477.37 | 2.09 M ops/s |
| `admission_cand_mark_move_versioned_p32_r100` | 64 | 218.09 | 220.70 | 227.88 | 343.11 | 218.02 | 4.58 M ops/s |
| `admission_all_pos_marks_move_p32_r100` | 32 | 2588.56 | 2649.72 | 2881.50 | 3602.88 | 2595.24 | 0.39 M ops/s |
| `admission_all_pos_marks_move_versioned_p32_r100` | 32 | 2570.31 | 2735.66 | 3114.56 | 3576.81 | 2593.72 | 0.39 M ops/s |
| `admission_unrelated_acct_mark_move_p32_r100` | 64 | 501.95 | 514.33 | 542.33 | 618.48 | 503.39 | 1.98 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | 64 | 239.58 | 244.14 | 253.25 | 450.52 | 240.54 | 4.15 M ops/s |
| `admission_cand_mark_move_p100_r1000` | 32 | 1071.62 | 1169.28 | 1311.22 | 1782.53 | 1080.46 | 0.92 M ops/s |
| `admission_cand_mark_move_versioned_p100_r1000` | 32 | 295.56 | 321.62 | 368.47 | 841.12 | 297.17 | 3.36 M ops/s |
| `admission_all_pos_marks_move_p100_r1000` | 8 | 17453.12 | 18442.75 | 19744.88 | 20453.12 | 17424.88 | 0.06 M ops/s |
| `admission_all_pos_marks_move_versioned_p100_r1000` | 8 | 17369.75 | 18661.50 | 22369.88 | 29552.12 | 17492.02 | 0.06 M ops/s |
| `admission_unrelated_acct_mark_move_p100_r1000` | 32 | 1022.16 | 1057.28 | 1260.44 | 1459.62 | 1029.85 | 0.97 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | 32 | 239.59 | 248.69 | 316.41 | 459.66 | 242.49 | 4.11 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 55.66 | 60.95 | 69.82 | 92.20 | 56.04 | 17.83 M ops/s |
| `portfolio_greeks_apply_fill` | 1024 | 55.09 | 59.49 | 66.45 | 73.65 | 55.08 | 18.15 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 10667.00 | 10875.00 | 11500.00 | 13667.00 | 10706.26 | 0.09 M ops/s |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | 4 | 21885.25 | 23906.25 | 27187.50 | 28187.50 | 22114.50 | 0.05 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 33531.25 | 34895.75 | 37927.25 | 51333.25 | 33400.47 | 0.03 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 581125.00 | 610541.00 | 680959.00 | 680959.00 | 583157.48 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 3474042.00 | 3562792.00 | 3667250.00 | 3667250.00 | 3477256.68 | 0.00 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Point Estimate | Confidence Interval (95%) |
|---|---:|---|
| `evaluate_approve_dense_1024` | **2.4049 ns** | `[2.3888 ns, 2.4214 ns]` |
| `evaluate_approve_sparse_1024` | **8.4938 ns** | `[8.4397 ns, 8.5493 ns]` |
| `evaluate_reject_position_limit` | **2.2527 ns** | `[2.2438 ns, 2.2624 ns]` |
| `evaluate_reduce_only` | **2.6096 ns** | `[2.5977 ns, 2.6215 ns]` |
| `evaluate_kill_switch_halted` | **732.50 ps** | `[713.64 ps, 753.35 ps]` |
| `hierarchical_gate_6level` | **265.93 ns** | `[260.82 ns, 271.41 ns]` |
| `hierarchical_gate_6level_compiled_replaced` | **81.758 ns** | `[80.731 ns, 83.627 ns]` |
| `scaled_token_bucket_consume` | **1.8972 ns** | `[1.8672 ns, 1.9398 ns]` |
| `incremental_cache_evaluate` | **57.750 ns** | `[56.910 ns, 58.696 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **62.436 ns** | `[62.232 ns, 62.664 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **47.503 ns** | `[46.996 ns, 48.126 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | **58.306 ns** | `[57.710 ns, 58.999 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | **62.146 ns** | `[61.259 ns, 63.192 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | **266.10 ns** | `[265.35 ns, 266.95 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | **72.445 ns** | `[72.247 ns, 72.670 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | **2.6742 µs** | `[2.6531 µs, 2.7057 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | **2.6130 µs** | `[2.6091 µs, 2.6174 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | **2.5808 µs** | `[2.5763 µs, 2.5854 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | **68.090 ns** | `[67.896 ns, 68.313 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.2896 µs** | `[1.2835 µs, 1.2963 µs]` |
| `incremental_cache_incremental_cycle` | **317.33 ns** | `[316.36 ns, 318.42 ns]` |
| `incremental_cache_remove_order_fifo_1000r` | **208.04 ns** | `[206.55 ns, 209.76 ns]` |
| `incremental_cache_remove_order_fifo_10000r` | **210.93 ns** | `[210.46 ns, 211.47 ns]` |
| `incremental_cache_remove_order_lifo_10000r` | **182.40 ns** | `[181.82 ns, 183.08 ns]` |
| `incremental_cache_on_fill_fifo_1000r` | **225.50 ns** | `[224.73 ns, 226.39 ns]` |
| `incremental_cache_on_fill_fifo_10000r` | **232.03 ns** | `[231.22 ns, 232.95 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | **2.6085 µs** | `[2.6022 µs, 2.6150 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | **2.6640 µs** | `[2.6580 µs, 2.6707 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | **2.5984 µs** | `[2.5929 µs, 2.6044 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | **2.6675 µs** | `[2.6610 µs, 2.6751 µs]` |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | **218.81 ns** | `[215.08 ns, 223.23 ns]` |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | **973.78 µs** | `[967.80 µs, 980.18 µs]` |
| `dense_scenario_cache_s15` *(full recompute)* | **387.28 ns** | `[383.53 ns, 391.11 ns]` |
| `dense_scenario_cache_s15_apply_leg_delta` | **23.358 ns** | `[23.308 ns, 23.417 ns]` |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | **14.789 ns** | `[14.696 ns, 14.885 ns]` |
| `admission_reserve_commit_release` | **216.69 ns** | `[216.25 ns, 217.14 ns]` |
| `admission_reserve_commit_release_sparse_id` | **220.42 ns** | `[219.92 ns, 220.96 ns]` |
| `admission_reserve_commit_100_resting` | **210.14 ns** | `[209.49 ns, 210.86 ns]` |
| `admission_reserve_commit_32pos_0_resting` | **469.36 ns** | `[467.33 ns, 471.12 ns]` |
| `admission_reserve_commit_32pos_100_resting` | **463.48 ns** | `[461.32 ns, 465.66 ns]` |
| `reserve_4096_peak_slab_1000_unrelated` | **124.73 ns** | `[124.50 ns, 124.98 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | **224.66 ns** | `[224.08 ns, 225.32 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | **225.37 ns** | `[224.89 ns, 225.88 ns]` |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | **223.49 ns** | `[223.01 ns, 224.00 ns]` |
| `admission_reserve_rollback_16k_contexts_no_limits` | **131.42 ns** | `[125.60 ns, 141.70 ns]` |
| `admission_reserve_rollback_16k_contexts` | **200.62 ns** | `[196.35 ns, 208.15 ns]` |
| `admission_reserve_rollback_4k_contexts_default_cache` | **239.40 ns** | `[236.89 ns, 242.17 ns]` |
| `admission_clone_with_cap_16k_contexts_reserve_rollback` | **194.06 ns** | `[192.41 ns, 196.13 ns]` |
| `admission_epoch_invalidation_and_warmup_64_contexts` | **15.888 µs** | `[15.830 µs, 15.952 µs]` |
| `admission_reserve_rollback_hold` | **113.47 ns** | `[112.68 ns, 114.17 ns]` |
| `admission_reserve_rollback_token` | **113.84 ns** | `[113.53 ns, 114.20 ns]` |
| `admission_cand_mark_move_p1_r100` | **1.4298 µs** | `[1.4251 µs, 1.4353 µs]` |
| `admission_cand_mark_move_versioned_p1_r100` | **1.4232 µs** | `[1.4169 µs, 1.4303 µs]` |
| `admission_all_pos_marks_move_p1_r100` | **1.4129 µs** | `[1.4106 µs, 1.4155 µs]` |
| `admission_all_pos_marks_move_versioned_p1_r100` | **1.4296 µs** | `[1.4256 µs, 1.4342 µs]` |
| `admission_unrelated_acct_mark_move_p1_r100` | **244.81 ns** | `[243.91 ns, 245.83 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | **229.29 ns** | `[228.79 ns, 229.86 ns]` |
| `admission_cand_mark_move_p32_r100` | **460.30 ns** | `[458.81 ns, 461.88 ns]` |
| `admission_cand_mark_move_versioned_p32_r100` | **198.35 ns** | `[197.64 ns, 199.11 ns]` |
| `admission_all_pos_marks_move_p32_r100` | **2.5126 µs** | `[2.5049 µs, 2.5214 µs]` |
| `admission_all_pos_marks_move_versioned_p32_r100` | **2.5149 µs** | `[2.5070 µs, 2.5227 µs]` |
| `admission_unrelated_acct_mark_move_p32_r100` | **495.14 ns** | `[493.60 ns, 496.81 ns]` |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | **234.76 ns** | `[233.70 ns, 235.88 ns]` |
| `admission_cand_mark_move_p100_r1000` | **1.0431 µs** | `[1.0406 µs, 1.0457 µs]` |
| `admission_cand_mark_move_versioned_p100_r1000` | **279.36 ns** | `[277.99 ns, 280.91 ns]` |
| `admission_all_pos_marks_move_p100_r1000` | **17.283 µs** | `[17.229 µs, 17.341 µs]` |
| `admission_all_pos_marks_move_versioned_p100_r1000` | **17.126 µs** | `[17.091 µs, 17.165 µs]` |
| `admission_unrelated_acct_mark_move_p100_r1000` | **1.0077 µs** | `[1.0054 µs, 1.0101 µs]` |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | **231.55 ns** | `[230.69 ns, 232.47 ns]` |
| `portfolio_greeks_evaluate` | **54.862 ns** | `[54.712 ns, 55.022 ns]` |
| `portfolio_greeks_apply_fill` | **56.484 ns** | `[56.206 ns, 56.741 ns]` |
| `stress_grid_500_options_15_scenarios` | **10.354 µs** | `[10.326 µs, 10.385 µs]` |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | **21.891 µs** | `[21.818 µs, 21.978 µs]` |
| `ledoit_wolf_cov_32x32` | **33.124 µs** | `[32.943 µs, 33.312 µs]` |
| `mc_var_10k_paths_10_assets` | **539.59 µs** | `[537.60 µs, 541.74 µs]` |
| `mc_var_10k_paths_50_assets` | **3.3398 ms** | `[3.3296 ms, 3.3509 ms]` |

### Baseline vs Design Targets

| Path / Benchmark | Measured p50 (`throughput_bench`) | Criterion Estimate | Design Target | Status |
|---|---:|---:|---:|---|
| `hierarchical_gate_6level` (uncompiled `evaluate`) | 320.31 ns | 265.93 ns | `< 15 ns p50` | Above target (6-level rule compilation + `ScopeOrderLedger` lookups) |
| `hierarchical_gate_6level_compiled_replaced` | 77.47 ns | 81.758 ns | `< 15 ns p50` | Above target (`compile_rule` eliminated; 6-level `ScopeOrderLedger` lookups remain) |
| `admission_reserve_commit_100_resting` (static marks) | 214.84 ns | 210.14 ns | `< 45 ns p50` | Above target (`O(1)` in `R` with cached line reqs, but full lifecycle + `ScopeOrderLedger` + host queries exceed 45 ns) |
| `dense_scenario_cache_s15_evaluate_candidate_delta` (`O(S)`, `S = 15`) | 15.62 ns | 14.789 ns | `< 90 ns p50` | **Within target** (`evaluate_portfolio_b` full recompute is 394.86 ns) |
| `dense_scenario_cache_s15_apply_leg_delta` (`O(S)`, `S = 15`) | 23.07 ns | 23.358 ns | `< 90 ns p50` | **Within target** |
| `portfolio_greeks_apply_fill` (`500` pos., `10` underlyings) | 55.09 ns | 56.484 ns | `< 25 ns` | Above target (`BTreeMap` lookups on `(UnderlyingId, ExpiryBucket)` & `ExpiryBucket` + `Decimal` arithmetic) |
| `stress_grid_500_options_15_scenarios` | 10.67 µs | 10.354 µs | `< 15 µs p50` | **Within target** |
| `mc_var_10k_paths_50_assets` (dense cov.) | 3.474 ms | 3.3398 ms | `< 5 ms p50` | **Within target** |

## Architecture & Remaining Optimization Notes

1. **Zero-allocation fast paths (`risk-alloc-tests`)**:
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache` (`evaluate_candidate` non-fallback path and fallback path once `fallback_resting_scratch` is warm; `apply_order`, `remove_order`, `on_fill`, `on_mark_with_losses`, and differing-mark overlays when `reserve_resting_capacity` is sized) execute with **0 heap allocations** after startup registration.
   - `AdmissionGate::{reserve, reserve_with_positions_version, resize, commit, on_fill, rollback, rollback_token, release}` uses open-addressing `SlotHashTable` indices, dense `< 4_096` vectors, intrusive per-line lists, 4-way generation-stamped `RuleCache` tags/bodies, and reusable scratch buffers, executing with **0 heap allocations** across dense and sparse `OrderId`/`InstrumentId`/`ScopeKey` tuples when capacities are sized (`AdmissionGateConfig::with_capacities`, `reserve_order_capacity`, and `reserve_rule_cache_with_bodies`) and `(account, instrument)` pairs / scopes are pre-registered (`pre_register` / `pre_register_instruments` / `register_scope`).
   - First-touch orders on un-registered sparse instruments or exceeding `initial_order_capacity` (or `IncrementalAccountCache::apply_order` exceeding `resting.len().max(reserved_resting_capacity)`) still allocate when growing internal tables (`SlotHashTable`, `acct_lines`, `live_orders`, `resting_arena`/`resting_buckets`).

2. **Rule cache, epoch invalidation, clone failover, and token rollback (`AdmissionGate`)**:
   - **4-way set-associative `RuleCache` + pre-sized body pool (`#64`, `#95`)**: With `reserve_rule_cache_with_bodies(65_536, 16_384)` and `16,384` distinct per-strategy `max_gross_notional` limits across all 6 scopes, `admission_reserve_rollback_16k_contexts` runs in `203.12 ns p50` (`200.62 ns` Criterion, `4.92 M ops/s`) vs `138.02 ns p50` (`131.42 ns` Criterion) with no limits (`admission_reserve_rollback_16k_contexts_no_limits`). On the unsized default `2,048`-slot cache across `4,096` distinct 6-level contexts (`admission_reserve_rollback_4k_contexts_default_cache`), thrashing increases latency to `243.50 ns p50` (`239.40 ns` Criterion).
   - **Standby failover capacity preservation (`#108`)**: `clone` and `clone_with_cap` preserve the primary gate's rule-cache tag-table and compiled body-pool capacities, so `admission_clone_with_cap_16k_contexts_reserve_rollback` runs in `231.12 ns p50` (`194.06 ns` Criterion, `4.32 M ops/s`) across all `16,384` contexts with zero failover cache thrashing.
   - **`O(1)` lazy epoch invalidation (`#96`)**: Bumping `config_epoch` via `set_scope_limits` and immediately warming up `64` rotating contexts (`admission_epoch_invalidation_and_warmup_64_contexts`) completes in `17.13 µs p50` (`15.89 µs` Criterion, `~248–268 ns` per compiled + reserved context) without scanning previously populated rule-cache bodies.
   - **Self-locating gate-bound `HoldToken` (`#78`, `#92`, `#94`, `#110`)**: `admission_reserve_rollback_token` (`123.86 ns p50`, `113.84 ns` Criterion) matches direct `admission_reserve_rollback_hold` (`121.42 ns p50`, `113.47 ns` Criterion) via direct slot indexing + 40-bit generation verification with separated `gate_id` and replayable `raw_token`.

3. **Admission scaling & moving-mark behavior**:
   - **No gate-wide slab scan**: `reserve_4096_peak_slab_1000_unrelated` runs in `135.44 ns p50` (`124.73 ns` Criterion) and `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` runs in `242.19 ns p50` (`223.49 ns` Criterion), constant regardless of unrelated accounts or freed slab slots.
   - **Per-line intrusive lists & cross-account mark isolation**:
     - When `AccountId(2)` moves an unrelated mark (`9_000_000`) between reserves of `AccountId(1)`, `AccountId(1)`'s resting orders (`R` = 100 or 1,000) are untouched: `admission_unrelated_acct_mark_move_versioned_p{1,32,100}_r{100,100,1000}` stays flat at `229.29–234.76 ns` Criterion (`238.60–239.59 ns p50`). Without `positions_version`, `admission_unrelated_acct_mark_move_p{1,32,100}_r{100,100,1000}` scales linearly in `P` (`244.81 ns` -> `495.14 ns` -> `1.008 µs` Criterion) due to `open_positions` sweep.
     - When only the candidate's mark oscillates (`100 <-> 101`), `AdmissionGate` refreshes only the candidate instrument's intrusive order list (`O(R_line)`): `198.35 ns` Criterion at `(32, 100)` (~3 orders/line) and `279.36 ns` at `(100, 1000)` (10 orders/line) via `reserve_with_positions_version`, vs `1.423 µs` when all `100` orders sit on a single instrument (`(1, 100)`).
     - When all `P` position marks move simultaneously (`100 <-> 101`), cost scales linearly `O(P + R)` (`1.41–1.43 µs` at `(1, 100)`, `2.51 µs` at `(32, 100)`, `17.13–17.28 µs` at `(100, 1000)`) because every instrument line's resting orders must be repriced.
   - **Remaining admission gap (`< 45 ns` target)**: Even on static marks with `(P=1, R=0)`, `reserve` + `rollback` is `121.42 ns p50` (`113.47 ns` Criterion) and `reserve` + `commit` + `release` is `219.24 ns p50` (`216.69 ns` Criterion) due to host trait calls, mark recording, scope checks, and hold lifecycle bookkeeping.

4. **Caches, `MarginRsOracle`, Greeks, and Stress Grid**:
   - **`IncrementalAccountCache` (`#45`, `#107`, `#109`, `#118`, `#119`, `#120`, `#123`)**: Uses a pre-allocated slab + `InstSlotMap` hash table (`LineTable`), per-line `LineOverlayMemo` entries keyed by `(line_rev, mark, index, fee_identity)`, and an `O(1)` hash-indexed intrusive per-line multiset resting-order index (`resting_arena` + `resting_buckets` + per-line `resting_marks_dirty`). Equal-mark `evaluate_candidate_versioned` stays `O(1)` (`47.50 ns` Criterion / `46.31 ns p50` at `100p/100r`), whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.29 µs` Criterion / `1.27 µs p50`).
     - **`O(1)` FIFO worst-case `remove_order` & `on_fill` (`#119`, `#123`)**: Open-addressing bucket lookup by `shape_hash` unlinks even the oldest (FIFO tail) resting order in `O(1)` regardless of `R_line`: `incremental_cache_remove_order_fifo_1000r` (`208.04 ns` Criterion / `211.59 ns p50`) and `incremental_cache_remove_order_fifo_10000r` (`210.93 ns` Criterion / `219.24 ns p50`) match LIFO head removal (`182.40 ns` Criterion / `194.34 ns p50`), and `incremental_cache_on_fill_fifo_{1000r,10000r}` stays flat at `225.50–232.03 ns` Criterion (`237.47–243.00 ns p50`).
     - **`O(1)` pre-sized `apply_order` beyond rebuild size (`#118`, `#119`, `#123`)**: Calling `reserve_resting_capacity(10_000)` before/after a `1,000`-order `rebuild` keeps both steady-state `apply_order` + `remove_order` at `9,000` live orders (`218.81 ns` Criterion / `219.24 ns p50`) and a fresh `9,000`-order `apply_order` burst pushing `resting_arena` from `1,000` to `10,000` (`973.78 µs` Criterion / `1.037 ms p50`, `~108.2 ns/order` amortized) allocation-free and `O(1)`.
     - **`O(1)` per-line overlay memo hit**: Unchanged `(line_rev, mark, index)` when fee-free / `Adr0014` or when `FeeModel::schedule_identity()` returns `Some(id)`: repeated queries on empty line `0` (`58.31 ns` Criterion / `55.18 ns p50`), populated line `0` with `ZeroFeeModel` (`62.15 ns` Criterion / `59.73 ns p50`), Flow C interleaved with `apply_order`/`remove_order` on another instrument (`266.10 ns` Criterion / `269.53 ns p50` for the full 3-op cycle at `100p/10_000r`), Flow D alternating between two instruments (`72.45 ns` Criterion / `71.94 ns p50` at `100p/10_000r`), and `FeeTreatment::Adr0014` even with `NoIdForwardingFeeModel` returning `schedule_identity() == None` (`68.09 ns` Criterion / `67.71 ns p50`).
     - **`O(R_line)` per-line intrusive-index miss (conditional on `R_line`, independent of `R_total`)**: Occurs on candidate mark ticks (`Flow E`, `101 <-> 102`), on candidate overlays after `on_mark_with_losses` (`resting_marks_dirty[line_idx]`), on first differing-mark evaluation after a line mutation, or on every differing-mark evaluation under `FeeTreatment::RestingFeesIncluded` when a custom `FeeModel` returns `schedule_identity() == None` (`overlay_unmemoizable_misses`). This miss path is `O(R_line)` (not `O(1)` and not `O(R_total)`): Flow E (`R_line = 100`) stays flat across a 10× increase in `R_total` (`2.674 µs` Criterion at `100p/10_000r` vs `2.613 µs` at `1_000p/100_000r`), Flow E after `on_mark_with_losses` stays flat (`2.609 µs` vs `2.598 µs` Criterion), and live `on_mark_with_losses` round-trip ticks + Flow E overlay (`100 <-> 101` line tick + `100 <-> 102` overlay) stay flat (`2.664 µs` vs `2.668 µs` Criterion). `NoIdForwardingFeeModel` under `RestingFeesIncluded` (`R_line = 100`) measures `2.581 µs` Criterion (`2.615 µs p50`).
   - **`MarginRsOracle` (`#79`, `#80`)**: Precompiled tiers and `O(1)` generation-stamped `OracleSlotMap` evaluate `64` positions + `64` resting orders across `5` tiers at `18`-dp wide arithmetic (`margin_rs_oracle_wide_64p_64r_5tier_18dp`) in `21.89 µs` Criterion (`21.89 µs p50`).
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.62 ns p50`, `apply_leg_delta` `23.07 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`394.86 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `55.09 ns p50` (`56.48 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `10.67 µs p50` (`10.35 µs` Criterion), within the `< 15 µs` target.
