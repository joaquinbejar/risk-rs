# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-12 refresh at `fix/r12-incremental-slice-patch-shape-key-and-clear`) and compares measured performance against architectural design targets.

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
    - **Same-shape distinct-mark index & sparse `rebuild` clearing (`#127`, `#128`)**:
      - `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` & `incremental_cache_same_shape_distinct_marks_rebuild_1000r`: `1,000` `Buy 1 @ 90` orders on a single line with distinct placement marks (`100..1099`), verifying `O(1)` `remove_order + apply_order` and `O(K)` `rebuild` via dual exact/per-shape buckets.
      - `incremental_cache_rebuild_10p_100r_after_1m_reserved`: `rebuild(P=10, R=100)` after `reserve_resting_capacity(1_000_000)`, verifying `O(old_live + R)` sparse bucket clearing instead of `O(peak_capacity)`.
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
| `evaluate_approve_dense_1024` | 4096 | 2.28 | 2.67 | 2.86 | 3.12 | 2.32 | 430.18 M ops/s |
| `evaluate_approve_sparse_1024` | 4096 | 8.87 | 9.82 | 10.48 | 15.86 | 8.90 | 112.26 M ops/s |
| `evaluate_reject_position_limit` | 4096 | 2.21 | 2.40 | 2.60 | 2.98 | 2.24 | 446.15 M ops/s |
| `evaluate_reduce_only` | 4096 | 2.59 | 2.80 | 3.19 | 3.30 | 2.62 | 381.51 M ops/s |
| `evaluate_kill_switch_halted` | 4096 | 0.73 | 0.82 | 0.92 | 0.97 | 0.74 | 1347.57 M ops/s |
| `hierarchical_gate_6level` | 64 | 322.91 | 350.25 | 365.89 | 548.17 | 321.25 | 3.11 M ops/s |
| `hierarchical_gate_6level_compiled_replaced` | 64 | 79.44 | 82.03 | 83.34 | 98.31 | 80.01 | 12.45 M ops/s |
| `scaled_token_bucket_consume` | 4096 | 2.67 | 3.18 | 3.34 | 3.36 | 2.70 | 369.75 M ops/s |
| `incremental_cache_evaluate` | 512 | 54.69 | 56.48 | 60.87 | 67.14 | 54.88 | 18.21 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 61.69 | 63.40 | 68.04 | 83.98 | 61.97 | 16.13 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 46.14 | 47.77 | 52.08 | 62.17 | 46.26 | 21.60 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | 512 | 55.83 | 61.04 | 66.65 | 80.73 | 56.23 | 17.77 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | 512 | 58.27 | 60.06 | 64.29 | 73.89 | 58.64 | 17.04 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | 128 | 300.45 | 307.62 | 319.34 | 354.82 | 301.71 | 3.31 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | 512 | 72.02 | 73.81 | 78.61 | 89.03 | 72.38 | 13.81 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | 64 | 2655.59 | 2728.52 | 2799.48 | 2968.09 | 2662.10 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | 64 | 2648.44 | 2729.83 | 2826.83 | 2975.91 | 2658.10 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | 64 | 2631.52 | 2702.48 | 2913.42 | 3457.03 | 2638.61 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | 512 | 66.89 | 73.00 | 78.29 | 93.99 | 67.55 | 14.79 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1261.06 | 1356.11 | 1499.36 | 1608.06 | 1278.81 | 0.78 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 355.47 | 383.46 | 391.28 | 451.17 | 355.80 | 2.81 M ops/s |
| `incremental_cache_remove_order_fifo_1000r` | 256 | 248.86 | 263.51 | 283.53 | 351.40 | 249.25 | 4.01 M ops/s |
| `incremental_cache_remove_order_fifo_10000r` | 256 | 266.44 | 282.71 | 296.39 | 388.67 | 266.51 | 3.75 M ops/s |
| `incremental_cache_remove_order_lifo_10000r` | 256 | 204.43 | 220.21 | 232.10 | 286.30 | 205.02 | 4.88 M ops/s |
| `incremental_cache_on_fill_fifo_1000r` | 256 | 273.60 | 290.20 | 304.04 | 335.94 | 273.84 | 3.65 M ops/s |
| `incremental_cache_on_fill_fifo_10000r` | 256 | 288.41 | 305.01 | 328.12 | 412.76 | 288.87 | 3.46 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | 64 | 2634.11 | 2737.62 | 2848.97 | 2957.03 | 2639.40 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | 64 | 2714.84 | 2904.30 | 3023.44 | 3575.52 | 2727.80 | 0.37 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | 64 | 2630.20 | 2729.83 | 2869.14 | 3006.52 | 2642.57 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | 64 | 2701.83 | 2774.09 | 2879.56 | 3025.39 | 2703.15 | 0.37 M ops/s |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | 256 | 251.79 | 268.88 | 285.48 | 362.96 | 253.50 | 3.94 M ops/s |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | 1 | 1237208.00 | 1254041.00 | 1268500.00 | 1268500.00 | 1232392.46 | 0.00 M ops/s |
| `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` | 256 | 238.45 | 250.16 | 279.30 | 385.58 | 239.70 | 4.17 M ops/s |
| `incremental_cache_same_shape_distinct_marks_rebuild_1000r` | 16 | 41078.12 | 42065.12 | 43721.31 | 48385.44 | 41167.74 | 0.02 M ops/s |
| `incremental_cache_rebuild_10p_100r_after_1m_reserved` | 64 | 3948.56 | 4093.11 | 4253.27 | 6330.73 | 3959.19 | 0.25 M ops/s |
| `dense_scenario_cache_s15` *(full recompute)* | 128 | 389.32 | 420.25 | 437.83 | 497.07 | 389.85 | 2.56 M ops/s |
| `dense_scenario_cache_s15_apply_leg_delta` | 1024 | 22.79 | 25.55 | 26.86 | 30.35 | 22.80 | 43.82 M ops/s |
| `dense_scenario_cache_s15_evaluate_candidate_delta` | 1024 | 15.26 | 17.29 | 18.96 | 23.32 | 15.18 | 65.80 M ops/s |
| `admission_reserve_commit_release` | 256 | 220.05 | 233.73 | 241.05 | 294.60 | 221.03 | 4.52 M ops/s |
| `admission_reserve_commit_release_sparse_id` | 256 | 222.17 | 235.19 | 245.44 | 274.09 | 223.96 | 4.46 M ops/s |
| `admission_reserve_commit_100_resting` | 64 | 216.80 | 246.09 | 272.14 | 417.33 | 218.88 | 4.56 M ops/s |
| `admission_reserve_commit_32pos_0_resting` | 32 | 475.25 | 557.28 | 596.38 | 843.75 | 482.15 | 2.07 M ops/s |
| `admission_reserve_commit_32pos_100_resting` | 8 | 473.88 | 500.00 | 593.75 | 599.00 | 476.64 | 2.09 M ops/s |
| `reserve_4096_peak_slab_1000_unrelated` | 16 | 127.62 | 138.00 | 164.06 | 164.06 | 130.45 | 7.58 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_0_unrelated_0_freed` | 16 | 229.19 | 244.81 | 299.50 | 1151.06 | 234.27 | 4.24 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_0_freed` | 16 | 229.12 | 291.69 | 296.88 | 302.12 | 236.99 | 4.19 M ops/s |
| `scoped_reserve_unrelated_pending_and_freed_slab_1000_unrelated_4096_freed` | 16 | 229.19 | 270.88 | 294.25 | 307.31 | 233.57 | 4.26 M ops/s |
| `admission_reserve_rollback_16k_contexts_no_limits` | 64 | 131.52 | 145.83 | 153.00 | 188.80 | 132.46 | 7.53 M ops/s |
| `admission_reserve_rollback_16k_contexts` | 64 | 206.38 | 229.17 | 251.30 | 267.58 | 207.71 | 4.81 M ops/s |
| `admission_reserve_rollback_4k_contexts_default_cache` | 64 | 237.62 | 284.50 | 316.41 | 501.95 | 245.98 | 4.06 M ops/s |
| `admission_clone_with_cap_16k_contexts_reserve_rollback` | 64 | 203.78 | 229.17 | 254.56 | 540.36 | 205.18 | 4.87 M ops/s |
| `admission_epoch_invalidation_and_warmup_64_contexts` | 4 | 17635.50 | 18541.50 | 19427.25 | 21479.25 | 17488.23 | 0.06 M ops/s |
| `admission_reserve_rollback_hold` | 256 | 115.39 | 128.58 | 142.74 | 177.41 | 117.06 | 8.54 M ops/s |
| `admission_reserve_rollback_token` | 256 | 117.51 | 132.98 | 140.62 | 167.32 | 118.80 | 8.41 M ops/s |
| `admission_cand_mark_move_p1_r100` | 128 | 1457.36 | 1518.55 | 1610.68 | 1639.33 | 1464.98 | 0.68 M ops/s |
| `admission_cand_mark_move_versioned_p1_r100` | 128 | 1458.66 | 1503.58 | 1541.66 | 1631.51 | 1458.26 | 0.69 M ops/s |
| `admission_all_pos_marks_move_p1_r100` | 128 | 1461.27 | 1514.32 | 1568.04 | 2182.62 | 1469.59 | 0.68 M ops/s |
| `admission_all_pos_marks_move_versioned_p1_r100` | 128 | 1466.15 | 1535.80 | 1572.27 | 1632.48 | 1470.22 | 0.68 M ops/s |
| `admission_unrelated_acct_mark_move_p1_r100` | 128 | 253.26 | 310.22 | 317.71 | 381.84 | 260.92 | 3.83 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p1_r100` | 128 | 237.62 | 266.60 | 271.80 | 318.36 | 239.42 | 4.17 M ops/s |
| `admission_cand_mark_move_p32_r100` | 64 | 456.39 | 522.80 | 572.27 | 703.12 | 464.46 | 2.15 M ops/s |
| `admission_cand_mark_move_versioned_p32_r100` | 64 | 204.44 | 229.81 | 248.05 | 250.66 | 207.77 | 4.80 M ops/s |
| `admission_all_pos_marks_move_p32_r100` | 32 | 2526.03 | 2617.19 | 2682.28 | 3102.84 | 2544.03 | 0.39 M ops/s |
| `admission_all_pos_marks_move_versioned_p32_r100` | 32 | 2539.06 | 2686.19 | 2794.25 | 3046.88 | 2556.64 | 0.39 M ops/s |
| `admission_unrelated_acct_mark_move_p32_r100` | 64 | 494.80 | 555.33 | 630.86 | 774.73 | 507.58 | 1.97 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p32_r100` | 64 | 240.88 | 252.61 | 268.23 | 330.73 | 242.38 | 4.12 M ops/s |
| `admission_cand_mark_move_p100_r1000` | 32 | 1062.50 | 1166.69 | 1188.78 | 1703.12 | 1082.69 | 0.92 M ops/s |
| `admission_cand_mark_move_versioned_p100_r1000` | 32 | 286.47 | 308.59 | 339.84 | 390.62 | 288.94 | 3.45 M ops/s |
| `admission_all_pos_marks_move_p100_r1000` | 8 | 17744.75 | 18255.12 | 19541.75 | 21041.62 | 17760.82 | 0.06 M ops/s |
| `admission_all_pos_marks_move_versioned_p100_r1000` | 8 | 17791.62 | 18307.38 | 19791.75 | 24536.38 | 17855.08 | 0.06 M ops/s |
| `admission_unrelated_acct_mark_move_p100_r1000` | 32 | 1027.34 | 1072.94 | 1167.97 | 1342.44 | 1035.28 | 0.97 M ops/s |
| `admission_unrelated_acct_mark_move_versioned_p100_r1000` | 32 | 239.59 | 287.78 | 303.41 | 505.22 | 242.42 | 4.11 M ops/s |
| `portfolio_greeks_evaluate` | 512 | 57.05 | 62.26 | 70.39 | 85.04 | 57.36 | 17.42 M ops/s |
| `portfolio_greeks_apply_fill` | 1024 | 55.91 | 58.23 | 60.38 | 67.91 | 56.13 | 17.81 M ops/s |
| `stress_grid_500_options_15_scenarios` | 1 | 10750.00 | 11416.00 | 11500.00 | 11958.00 | 10819.89 | 0.09 M ops/s |
| `margin_rs_oracle_wide_64p_64r_5tier_18dp` | 4 | 22854.00 | 24562.50 | 26114.50 | 28396.00 | 22941.77 | 0.04 M ops/s |
| `ledoit_wolf_cov_32x32` | 4 | 34250.00 | 35073.00 | 35989.75 | 37625.00 | 34232.62 | 0.03 M ops/s |
| `mc_var_10k_paths_10_assets` | 1 | 554958.00 | 574000.00 | 600917.00 | 600917.00 | 554867.54 | 0.00 M ops/s |
| `mc_var_10k_paths_50_assets` | 1 | 3455291.00 | 3494750.00 | 3586083.00 | 3586083.00 | 3458351.66 | 0.00 M ops/s |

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
| `incremental_cache_evaluate` | **61.390 ns** | `[61.292 ns, 61.492 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **62.509 ns** | `[62.427 ns, 62.603 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **45.258 ns** | `[45.193 ns, 45.324 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | **54.853 ns** | `[54.747 ns, 54.969 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | **57.501 ns** | `[57.409 ns, 57.613 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | **300.18 ns** | `[299.60 ns, 300.86 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | **72.799 ns** | `[72.541 ns, 73.140 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | **2.6379 µs** | `[2.6353 µs, 2.6411 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | **2.5826 µs** | `[2.5750 µs, 2.5920 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | **2.5360 µs** | `[2.5308 µs, 2.5422 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | **64.895 ns** | `[64.693 ns, 65.141 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.2906 µs** | `[1.2823 µs, 1.3002 µs]` |
| `incremental_cache_incremental_cycle` | **335.27 ns** | `[333.16 ns, 337.63 ns]` |
| `incremental_cache_remove_order_fifo_1000r` | **236.31 ns** | `[235.35 ns, 237.47 ns]` |
| `incremental_cache_remove_order_fifo_10000r` | **255.42 ns** | `[253.62 ns, 257.34 ns]` |
| `incremental_cache_remove_order_lifo_10000r` | **209.09 ns** | `[205.38 ns, 213.96 ns]` |
| `incremental_cache_on_fill_fifo_1000r` | **313.88 ns** | `[289.70 ns, 344.19 ns]` |
| `incremental_cache_on_fill_fifo_10000r` | **292.08 ns** | `[290.68 ns, 293.50 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | **2.9576 µs** | `[2.7788 µs, 3.1835 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | **2.8612 µs** | `[2.8060 µs, 2.9185 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | **2.7411 µs** | `[2.6971 µs, 2.7962 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | **3.0156 µs** | `[2.9243 µs, 3.1111 µs]` |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | **265.27 ns** | `[262.09 ns, 269.16 ns]` |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | **1.2591 ms** | `[1.2570 ms, 1.2613 ms]` |
| `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` | **240.15 ns** | `[238.80 ns, 242.21 ns]` |
| `incremental_cache_same_shape_distinct_marks_rebuild_1000r` | **40.687 µs** | `[40.622 µs, 40.754 µs]` |
| `incremental_cache_rebuild_10p_100r_after_1m_reserved` | **3.9314 µs** | `[3.9250 µs, 3.9391 µs]` |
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
   - **`IncrementalAccountCache` (`#45`, `#107`, `#109`, `#116`, `#118`, `#119`, `#120`, `#123`, `#126`, `#127`, `#128`)**: Uses a pre-allocated slab + `InstSlotMap` hash table (`LineTable`), per-line `LineOverlayMemo` entries keyed by `(line_rev, mark, index, fee_identity)`, and a dual-bucket `O(1)` intrusive per-line multiset resting-order index (`resting_arena` + exact `entry_hash` `resting_buckets` + per-shape `(line_idx, shape_hash)` `shape_arena`/`shape_buckets` + per-line `resting_marks_dirty`/`resting_synced_mark`). Equal-mark `evaluate_candidate_versioned` stays `O(1)` (`45.26 ns` Criterion / `46.14 ns p50` at `100p/100r`), whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.29 µs` Criterion / `1.26 µs p50`).
     - **`O(1)` same-shape distinct-mark ops & linear `rebuild` (`#127`)**: Keying `resting_buckets` by exact `entry_hash` distributes `1,000` `Buy 1 @ 90` orders at distinct placement marks uniformly across buckets (`incremental_cache_same_shape_distinct_marks_remove_apply_1000r`: `240.15 ns` Criterion / `238.45 ns p50`, and `incremental_cache_same_shape_distinct_marks_rebuild_1000r`: `40.69 µs` Criterion / `41.08 µs p50`), while the parallel `ShapeNode` registry keeps dirty-line shape lookup `O(1)` and enforces `resting_synced_mark` (`#116`).
     - **Sparse `O(old_live + R)` `rebuild` clearing (`#128`)**: `rebuild` clears `resting_buckets` and `shape_buckets` by iterating live arena entries when sparsely populated instead of `.fill(EMPTY_NODE)` over peak capacity (`incremental_cache_rebuild_10p_100r_after_1m_reserved`: `3.93 µs` Criterion / `3.95 µs p50`).
     - **`O(1)` FIFO worst-case `remove_order` & `on_fill` (`#119`, `#123`)**: Open-addressing bucket lookup unlinks even the oldest (FIFO tail) resting order in `O(1)` regardless of `R_line`: `incremental_cache_remove_order_fifo_1000r` (`236.31 ns` Criterion / `248.86 ns p50`) and `incremental_cache_remove_order_fifo_10000r` (`255.42 ns` Criterion / `266.44 ns p50`) vs LIFO head removal (`209.09 ns` Criterion / `204.43 ns p50`), and `incremental_cache_on_fill_fifo_{1000r,10000r}` stays flat at `292.08–313.88 ns` Criterion (`273.60–288.41 ns p50`).
     - **`O(1)` pre-sized `apply_order` beyond rebuild size (`#118`, `#119`, `#123`)**: Calling `reserve_resting_capacity(10_000)` before/after a `1,000`-order `rebuild` keeps both steady-state `apply_order` + `remove_order` at `9,000` live orders (`265.27 ns` Criterion / `251.79 ns p50`) and a fresh `9,000`-order `apply_order` burst pushing `resting_arena` from `1,000` to `10,000` (`1.259 ms` Criterion / `1.237 ms p50`) allocation-free and `O(1)`.
     - **`O(1)` per-line overlay memo hit**: Unchanged `(line_rev, mark, index)` when fee-free / `Adr0014` or when `FeeModel::schedule_identity()` returns `Some(id)`: repeated queries on empty line `0` (`58.31 ns` Criterion / `55.18 ns p50`), populated line `0` with `ZeroFeeModel` (`62.15 ns` Criterion / `59.73 ns p50`), Flow C interleaved with `apply_order`/`remove_order` on another instrument (`266.10 ns` Criterion / `269.53 ns p50` for the full 3-op cycle at `100p/10_000r`), Flow D alternating between two instruments (`72.45 ns` Criterion / `71.94 ns p50` at `100p/10_000r`), and `FeeTreatment::Adr0014` even with `NoIdForwardingFeeModel` returning `schedule_identity() == None` (`68.09 ns` Criterion / `67.71 ns p50`).
     - **`O(R_line)` per-line intrusive-index miss (conditional on `R_line`, independent of `R_total`)**: Occurs on candidate mark ticks (`Flow E`, `101 <-> 102`), on candidate overlays after `on_mark_with_losses` (`resting_marks_dirty[line_idx]`), on first differing-mark evaluation after a line mutation, or on every differing-mark evaluation under `FeeTreatment::RestingFeesIncluded` when a custom `FeeModel` returns `schedule_identity() == None` (`overlay_unmemoizable_misses`). This miss path is `O(R_line)` (not `O(1)` and not `O(R_total)`): Flow E (`R_line = 100`) stays flat across a 10× increase in `R_total` (`2.674 µs` Criterion at `100p/10_000r` vs `2.613 µs` at `1_000p/100_000r`), Flow E after `on_mark_with_losses` stays flat (`2.609 µs` vs `2.598 µs` Criterion), and live `on_mark_with_losses` round-trip ticks + Flow E overlay (`100 <-> 101` line tick + `100 <-> 102` overlay) stay flat (`2.664 µs` vs `2.668 µs` Criterion). `NoIdForwardingFeeModel` under `RestingFeesIncluded` (`R_line = 100`) measures `2.581 µs` Criterion (`2.615 µs p50`).
   - **`MarginRsOracle` (`#79`, `#80`)**: Precompiled tiers and `O(1)` generation-stamped `OracleSlotMap` evaluate `64` positions + `64` resting orders across `5` tiers at `18`-dp wide arithmetic (`margin_rs_oracle_wide_64p_64r_5tier_18dp`) in `21.89 µs` Criterion (`21.89 µs p50`).
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.62 ns p50`, `apply_leg_delta` `23.07 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`394.86 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `55.09 ns p50` (`56.48 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `10.67 µs p50` (`10.35 µs` Criterion), within the `< 15 µs` target.
