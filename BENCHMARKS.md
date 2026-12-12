# Benchmarks (`risk-rs`)

This document tracks latency, throughput, and allocation baselines for `risk-rs` (`v0.4.0`, Round-16 refresh at `fix/r16-incremental-2node-promote-binomial-materialize-dirty-sync-and-reserve-knob`) and compares measured performance against architectural design targets.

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
    - **Same-shape distinct-mark index, lazy shape chains, split multiplicity, lazy intrusive pairing heap, & compact `active_lines` (`#127`, `#128`, `#134`, `#135`, `#138`, `#139`, `#140`, `#141`, `#145`, `#146`, `#148`, `#149`, `#150`, `#152`)**:
      - `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` & `incremental_cache_same_shape_distinct_marks_rebuild_1000r`: `1,000` `Buy 1 @ 90` orders on a single line with distinct placement marks (`100..1099`) and an open position (`single_pos`) setting the line mark (`#135`: clean position-less lines deterministically take the lexicographic maximum `(mark_price_ticks, index_price_ticks)`), verifying `O(1)` `remove_order + apply_order` and `O(K)` `rebuild` without building `ShapeNode`s on clean lines (`#134`).
      - `incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_{1000r,10000r}` (`#138`): `2N` warmup ticks of `on_mark_with_losses + ack_state_version + remove_order + apply_order` of identical records (`N = 1_000` and `10_000`), verifying `RestingNode.(cur_mult, stale_mult, sync_epoch: u32)` keeps a single `RestingNode` and `O(1)` per-tick latency.
      - `incremental_cache_positionless_top_mark_cancel_replace_{1000r,10000r}` & `incremental_cache_positionless_higher_mark_on_fill_{1000r,10000r}` (`#139`, `#149`): `K = 1_000` and `10_000` distinct-mark position-less orders, measuring `remove_order + apply_order` of the unique max-mark order (`O(log D)` intrusive `64 B` pairing max-heap) and `apply_order + on_fill + remove_order` across `K` distinct-mark Spot records.
      - `incremental_cache_uniform_book_high_quote_{posless,positioned}_10000r`, `incremental_cache_flow_e_early_quote_positioned_10000r`, `incremental_cache_uniform_book_quote_close_position_p2_10000r`, `incremental_cache_uniform_book_fill_roundtrip_p3_10000r`, `incremental_cache_z1_quote_while_positioned_closing_fill_10000r`, & `incremental_cache_z3_quote_while_positioned_remove_position_10000r` (`#139` `R12-01`, `#158` `N14-01`, `#160` `R14-03`): `10,000` distinct-limit orders at mark `100` (`K = 10_000` `RestingNode`s) plus `apply_order` + `remove_order` of a higher-mark quote (`mark = 101`) on both position-less and positioned lines, a Flow-E tick (`on_mark_with_losses(100) + ack + apply(q@101) + remove(q@101)`), a positioned quote + `remove_position` + cancel quote + restore position cycle (`P2`), a `pos_count == 0` fill round-trip (`on_fill(buy@101)` -> `apply_order(sell@101)` -> `on_fill(sell@101)` -> `apply_order(buy@101)`, `P3`), an isolated `Z1` closing fill (`on_fill` taking `q: +1 -> 0` while the off-mark quote placed during `q != 0` remains resting), and an isolated `Z3` `remove_position` after placing an off-mark quote while positioned, verifying `O(1)` 2-node AVL promotion and clean collapse without `O(R_line)` line scans on position close.
      - `incremental_cache_first_and_second_top_cancel_after_rebuild_100kr`, `incremental_cache_first_and_second_top_cancel_unreserved_100kr`, `incremental_cache_first_top_cancel_scrambled_reserved_100kr`, & `incremental_cache_first_top_cancel_after_rebuild_{reserved,scrambled_reserved,random_wide_reserved,outlier_reserved,unreserved}_1m` (`#152` `N12-01`, `#159` `N14-02`, `N15-01`, `R16-01`, `#168` `R16-02`, `#175`, `#177`, `#180`, `#181`, `#183`, `#184`, `#187`): fresh `rebuild` of `100,000` or `1,000,000` distinct-mark orders (ascending/descending monotonic, pairwise-disjoint block concatenation, or zero-waste `2..=65`-way streaming run-merge directly into balanced AVL for `<= 4` interleaved runs or `<= 1` long run with `<= 256` short-run keys, dense scrambled with `max_mark - min_mark <= 4 * n` shift-bucket fast path, 40-bit sparse `random_wide`, or `2^43 + i` scrambled + outlier at `mark = 1` via cache-owned heap-scratch per-cache salted smooth power-of-2 (`8..=256`) Eytzinger sample sort with top-8-bit MSD shift-bucket skew fallback + 16-lane intrusive gather + L2-local `16 B` `(u64, u32)` LSB-radix/top-64-bit shifted leaf sort (`<= 8,192` pairs)) on a position-less line followed by the first top-mark `remove_order` (iterative one-off bottom-up balanced AVL build in `materialize_line_mark_heap`, `0` rotations, `<= 16 KiB` caller stack in release builds and `<= 48 KiB` in debug builds, `<= 32 KiB` leaf-only) and optional second top-mark `remove_order` (worst-case `O(log D)`), comparing pre-reserved vs cold unreserved caches.
      - `incremental_cache_trending_anchor_cancel_{posless,positioned}_100kr` (`#155` `R13-01` `Q6`, `#160` `R14-03`): `100,000`-order book with an older anchor order on top after `100,000` falling-mark churn ops (`remove_order` + `apply_order`), cloned/reset outside the timer so ONLY the first `remove_order(&anchor)` is measured on both position-less and positioned lines (`O(log D)` AVL).
      - `incremental_cache_q1b_anchor_falling_burst_{posless,positioned}_10kr` (`#155` `R13-01` `Q1b`, `#160` `R14-03`): `rebuild` with a top anchor order followed by a fresh `B = 10,000` falling-distinct-mark `apply_order` burst outside the timer, measuring ONLY the single `remove_order(&anchor)` on both position-less and positioned lines (`O(log D)` AVL).
      - `incremental_cache_on_mark_with_losses_positioned_10kd_quotes`, `incremental_cache_on_mark_with_losses_positioned_10kd_quotes_multiline`, `incremental_cache_on_mark_with_losses_positioned_100kd_quotes_multiline`, & `incremental_cache_on_mark_with_losses_positioned_140kd_500kn1_sparse_multiline` (`#166` `N15-P01` `M2`, `R16-P02`, `#174` `R17-P01` `M2X`): positioned line (`K = 10,000` uniform orders at mark `100` plus `D = 10,000` or `D = 100,000` distinct-mark quotes, or sparse multi-line `reserve_resting_capacity(1_000_000)` with `D0 = 140,000` quotes on line `0` and `N1 = 500,000` quotes on line `1`) followed by `on_mark_with_losses(0, 100, 100, 0, 0)`, comparing the single-line bulk `memset` reset tier (`posless_heap_nodes[line] == mark_pair_distinct_len`) against the cold-arena multi-line zero-hash fast mark-free tiers (Tier 2.5a dense arena scan and Tier 3 `O(D_line)` preorder unlink via `BUCKET_HEAD_TAG` without bucket-sweep regression).
      - `incremental_cache_positionless_remove_position_10000r` & `incremental_cache_positionless_fill_through_flat_10000r` (`#146`): `K = 10_000` distinct-mark resting orders, verifying `O(1)` `on_position_entry + remove_position` and `O(1)` `on_fill` crossing `q_lots: 0 -> -1 -> 0` on a `pos_count == 0` line via the lazy order-mark tracker.
      - `incremental_cache_rebuild_positionless_distinct_marks_{100k,1m}` (`#149`): warm `rebuild` of `100,000` and `1,000,000` distinct-mark position-less records across `1,000` lines in lazy mode (`0 B` `mark_pair_arena` / `shape_arena`).
      - `incremental_cache_dirty_same_shape_pre_sync_removals_2k_2k` (`#141`, `#150`): removes all `2,000` pre-sync same-shape orders on a `Known` dirty line while `2,000` post-sync same-shape orders remain on the same `ShapeNode`; the first dirty-line shape-fallback lookup per line per rebuild pays a one-off `O(R_line)` chain build, and all subsequent removals/fills on that line run in `O(1)`.
      - `incremental_cache_rebuild_10p_100r_after_1m_reserved`, `incremental_cache_rebuild_10p_100r_after_100k_cancelled_to_100`, & `incremental_cache_rebuild_posless_100r_after_10k_lines_cancelled` (`#128`, `#140`): sparse `rebuild` clearing via `lines.active_lines` in strict `O(old_live_nodes + live_lines + R)` time even after mass-cancelling `L_peak = 10,000` position-less lines.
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
| `incremental_cache_evaluate` | 512 | 54.77 | 82.60 | 99.61 | 1366.21 | 63.74 | 15.68 M ops/s |
| `incremental_cache_evaluate_18dp_5tier` | 512 | 100.18 | 104.49 | 165.69 | 271.97 | 90.50 | 11.04 M ops/s |
| `incremental_cache_evaluate_versioned_100p_100r` | 512 | 45.90 | 79.43 | 112.47 | 199.79 | 52.53 | 19.02 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | 512 | 55.74 | 85.61 | 99.45 | 139.89 | 58.73 | 17.01 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | 512 | 60.06 | 70.31 | 104.98 | 159.02 | 61.77 | 16.18 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | 128 | 299.48 | 304.69 | 395.51 | 773.76 | 301.99 | 3.31 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | 512 | 73.41 | 85.37 | 116.94 | 180.66 | 75.43 | 13.25 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | 64 | 2690.75 | 4232.42 | 4315.11 | 5084.62 | 3063.72 | 0.33 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | 64 | 2688.80 | 4235.03 | 4312.50 | 4843.75 | 2998.16 | 0.33 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | 64 | 2617.84 | 4195.97 | 4274.09 | 8393.23 | 2909.23 | 0.34 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | 512 | 69.58 | 70.88 | 72.75 | 90.33 | 69.30 | 14.42 M ops/s |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | 64 | 1332.03 | 1353.52 | 1417.31 | 3442.70 | 1341.49 | 0.75 M ops/s |
| `incremental_cache_incremental_cycle` | 128 | 351.56 | 501.30 | 600.59 | 1712.56 | 393.01 | 2.54 M ops/s |
| `incremental_cache_remove_order_fifo_1000r` | 256 | 213.87 | 218.43 | 229.66 | 299.32 | 212.87 | 4.70 M ops/s |
| `incremental_cache_remove_order_fifo_10000r` | 256 | 220.70 | 231.12 | 247.39 | 336.59 | 220.62 | 4.53 M ops/s |
| `incremental_cache_remove_order_lifo_10000r` | 256 | 194.98 | 198.24 | 208.98 | 275.72 | 194.18 | 5.15 M ops/s |
| `incremental_cache_on_fill_fifo_1000r` | 256 | 237.63 | 245.93 | 257.98 | 284.34 | 238.37 | 4.19 M ops/s |
| `incremental_cache_on_fill_fifo_10000r` | 256 | 248.21 | 255.70 | 262.21 | 282.71 | 247.99 | 4.03 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | 64 | 2656.91 | 2714.19 | 2781.25 | 2992.84 | 2660.98 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | 64 | 2732.42 | 2778.66 | 2865.23 | 3005.20 | 2733.57 | 0.37 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | 64 | 2656.89 | 2698.56 | 2748.05 | 2863.28 | 2660.62 | 0.38 M ops/s |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | 64 | 2759.77 | 2794.92 | 2835.94 | 3104.17 | 2760.76 | 0.36 M ops/s |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | 256 | 223.14 | 226.40 | 236.33 | 318.20 | 224.00 | 4.46 M ops/s |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | 1 | 963666.00 | 972208.00 | 989667.00 | 989667.00 | 961499.57 | 0.00 M ops/s |
| `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` | 256 | 213.38 | 223.79 | 254.23 | 279.95 | 215.33 | 4.64 M ops/s |
| `incremental_cache_same_shape_distinct_marks_rebuild_1000r` | 16 | 26526.00 | 27177.12 | 28565.12 | 29809.94 | 26548.43 | 0.04 M ops/s |
| `incremental_cache_rebuild_10p_100r_after_1m_reserved` | 64 | 2873.69 | 2919.27 | 2958.33 | 3164.06 | 2863.55 | 0.35 M ops/s |
| `incremental_cache_rebuild_10p_100r_after_100k_cancelled_to_100` | 1 | 4042.00 | 4834.00 | 5458.00 | 5458.00 | 4125.04 | 0.24 M ops/s |
| `incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_1000r` | 128 | 270.18 | 273.44 | 296.55 | 321.61 | 270.81 | 3.69 M ops/s |
| `incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_10000r` | 128 | 274.73 | 277.34 | 304.37 | 379.88 | 273.16 | 3.66 M ops/s |
| `incremental_cache_positionless_top_mark_cancel_replace_1000r` | 128 | 222.01 | 244.14 | 286.13 | 370.77 | 226.19 | 4.42 M ops/s |
| `incremental_cache_positionless_higher_mark_on_fill_1000r` | 128 | 332.35 | 349.94 | 400.72 | 487.30 | 331.39 | 3.02 M ops/s |
| `incremental_cache_positionless_top_mark_cancel_replace_10000r` | 128 | 219.40 | 243.82 | 272.46 | 406.25 | 222.17 | 4.50 M ops/s |
| `incremental_cache_positionless_higher_mark_on_fill_10000r` | 128 | 338.87 | 364.26 | 415.36 | 525.06 | 342.22 | 2.92 M ops/s |
| `incremental_cache_positionless_remove_position_10000r` | 128 | 120.44 | 124.02 | 170.90 | 572.59 | 122.70 | 8.14 M ops/s |
| `incremental_cache_positionless_fill_through_flat_10000r` | 128 | 392.91 | 425.45 | 450.52 | 528.00 | 392.52 | 2.55 M ops/s |
| `incremental_cache_rebuild_positionless_distinct_marks_100k` | 1 | 3242458.00 | 3466375.00 | 3466375.00 | 3466375.00 | 3251690.00 | 0.00 M ops/s |
| `incremental_cache_rebuild_positionless_distinct_marks_1m` | 1 | 40026458.00 | 44651333.00 | 44651333.00 | 44651333.00 | 40012609.50 | 0.00 M ops/s |
| `incremental_cache_rebuild_posless_100r_after_10k_lines_cancelled` | 1 | 3125.00 | 3416.00 | 3416.00 | 3416.00 | 3112.12 | 0.32 M ops/s |
| `incremental_cache_dirty_same_shape_pre_sync_removals_2k_2k` | 1 | 271334.00 | 290000.00 | 290000.00 | 290000.00 | 267836.06 | 0.00 M ops/s |
| `incremental_cache_uniform_book_high_quote_posless_10000r` | 128 | 228.84 | 269.85 | 299.48 | 336.26 | 234.40 | 4.26 M ops/s |
| `incremental_cache_uniform_book_high_quote_positioned_10000r` | 128 | 208.66 | 222.98 | 252.93 | 389.98 | 214.06 | 4.67 M ops/s |
| `incremental_cache_flow_e_early_quote_positioned_10000r` | 128 | 287.11 | 331.05 | 366.54 | 440.43 | 292.56 | 3.42 M ops/s |
| `incremental_cache_uniform_book_quote_close_position_p2_10000r` | 128 | 351.56 | 393.88 | 460.61 | 522.46 | 358.25 | 2.79 M ops/s |
| `incremental_cache_uniform_book_fill_roundtrip_p3_10000r` | 128 | 444.01 | 492.84 | 540.36 | 613.28 | 452.06 | 2.21 M ops/s |
| `incremental_cache_z1_quote_while_positioned_closing_fill_10000r` | 1 | 167.00 | 209.00 | 250.00 | 375.00 | 178.21 | 5.61 M ops/s |
| `incremental_cache_z3_quote_while_positioned_remove_position_10000r` | 1 | 42.00 | 84.00 | 84.00 | 84.00 | 52.31 | 19.12 M ops/s |
| `incremental_cache_first_and_second_top_cancel_after_rebuild_100kr` | 1 | 1532125.00 | 1563000.00 | 1563000.00 | 1563000.00 | 1516057.25 | 0.00 M ops/s |
| `incremental_cache_first_and_second_top_cancel_unreserved_100kr` | 1 | 4407292.00 | 4517750.00 | 4517750.00 | 4517750.00 | 4361890.88 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_scrambled_reserved_100kr` | 1 | 2202500.00 | 2233833.00 | 2233833.00 | 2233833.00 | 2192500.00 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_after_rebuild_reserved_1m` | 1 | 40758667.00 | 48243167.00 | 48243167.00 | 48243167.00 | 41124717.00 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_after_rebuild_scrambled_reserved_1m` | 1 | 50037875.00 | 60103292.00 | 60103292.00 | 60103292.00 | 52034150.00 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_after_rebuild_random_wide_reserved_1m` | 1 | 54220375.00 | 54483916.00 | 54483916.00 | 54483916.00 | 54156800.00 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_after_rebuild_outlier_reserved_1m` | 1 | 52795125.00 | 59241875.00 | 59241875.00 | 59241875.00 | 53976966.60 | 0.00 M ops/s |
| `incremental_cache_first_top_cancel_after_rebuild_unreserved_1m` | 1 | 82118417.00 | 87271708.00 | 87271708.00 | 87271708.00 | 79606483.20 | 0.00 M ops/s |
| `incremental_cache_trending_anchor_cancel_posless_100kr` | 1 | 709.00 | 875.00 | 1125.00 | 1125.00 | 739.55 | 1.35 M ops/s |
| `incremental_cache_trending_anchor_cancel_positioned_100kr` | 1 | 750.00 | 917.00 | 1167.00 | 1167.00 | 749.94 | 1.33 M ops/s |
| `incremental_cache_q1b_anchor_falling_burst_posless_10kr` | 1 | 250.00 | 625.00 | 667.00 | 667.00 | 313.78 | 3.19 M ops/s |
| `incremental_cache_q1b_anchor_falling_burst_positioned_10kr` | 1 | 209.00 | 250.00 | 292.00 | 292.00 | 216.34 | 4.62 M ops/s |
| `incremental_cache_on_mark_with_losses_positioned_10kd_quotes` | 1 | 1042.00 | 1167.00 | 1209.00 | 1209.00 | 1056.58 | 0.95 M ops/s |
| `incremental_cache_on_mark_with_losses_positioned_10kd_quotes_multiline` *(cold arena)* | 1 | 40792.00 | 41917.00 | 42583.00 | 42583.00 | 40728.56 | 0.02 M ops/s |
| `incremental_cache_on_mark_with_losses_positioned_100kd_quotes_multiline` *(cold arena)* | 1 | 397083.00 | 414875.00 | 424167.00 | 424167.00 | 398543.61 | 0.00 M ops/s |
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
| `incremental_cache_evaluate` | **57.805 ns** | `[56.942 ns, 58.775 ns]` |
| `incremental_cache_evaluate_18dp_5tier` | **66.272 ns** | `[65.393 ns, 67.343 ns]` |
| `incremental_cache_evaluate_versioned_100p_100r` | **46.502 ns** | `[46.353 ns, 46.691 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_empty_line0_100p_100r` | **57.227 ns** | `[56.880 ns, 57.709 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_populated_line0_100p_100r` | **59.614 ns** | `[59.261 ns, 60.204 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_c_other_inst_mut_100p_10000r` | **298.59 ns** | `[298.14 ns, 299.19 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_d_alt_insts_100p_10000r` | **75.222 ns** | `[75.000 ns, 75.492 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_100p_10000r` | **2.6563 µs** | `[2.6354 µs, 2.6809 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_mark_tick_1000p_100000r` | **2.6711 µs** | `[2.6509 µs, 2.6980 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_resting_fees_100p_10000r` | **2.5976 µs** | `[2.5840 µs, 2.6194 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_noid_adr0014_100p_10000r` | **67.593 ns** | `[67.240 ns, 68.052 ns]` |
| `incremental_cache_evaluate_fresh_slice_100p_100r` | **1.2720 µs** | `[1.2673 µs, 1.2775 µs]` |
| `incremental_cache_incremental_cycle` | **337.06 ns** | `[335.91 ns, 338.37 ns]` |
| `incremental_cache_remove_order_fifo_1000r` | **203.92 ns** | `[202.89 ns, 205.03 ns]` |
| `incremental_cache_remove_order_fifo_10000r` | **213.61 ns** | `[211.81 ns, 216.12 ns]` |
| `incremental_cache_remove_order_lifo_10000r` | **190.24 ns** | `[189.42 ns, 191.05 ns]` |
| `incremental_cache_on_fill_fifo_1000r` | **231.96 ns** | `[230.71 ns, 233.55 ns]` |
| `incremental_cache_on_fill_fifo_10000r` | **240.03 ns** | `[238.14 ns, 242.22 ns]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_100p_10000r` | **2.6318 µs** | `[2.6189 µs, 2.6493 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_100p_10000r` | **2.6693 µs** | `[2.6614 µs, 2.6790 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_after_on_mark_1000p_100000r` | **2.5979 µs** | `[2.5919 µs, 2.6062 µs]` |
| `incremental_cache_evaluate_versioned_diff_mark_flow_e_live_on_mark_1000p_100000r` | **2.7052 µs** | `[2.6965 µs, 2.7130 µs]` |
| `incremental_cache_apply_remove_order_presized_beyond_rebuild_1k_to_9k` | **234.04 ns** | `[233.39 ns, 234.79 ns]` |
| `incremental_cache_apply_order_burst_9k_presized_beyond_rebuild_1k` | **1.0134 ms** | `[1.0103 ms, 1.0170 ms]` |
| `incremental_cache_same_shape_distinct_marks_remove_apply_1000r` | **205.11 ns** | `[204.29 ns, 206.03 ns]` |
| `incremental_cache_same_shape_distinct_marks_rebuild_1000r` | **25.582 µs** | `[25.330 µs, 25.861 µs]` |
| `incremental_cache_rebuild_10p_100r_after_1m_reserved` | **2.7262 µs** | `[2.7180 µs, 2.7357 µs]` |
| `incremental_cache_mass_cancel/incremental_cache_rebuild_10p_100r_after_100k_cancelled_to_100` | **4.7293 µs** | `[4.2876 µs, 5.2002 µs]` |
| `incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_1000r` | **253.81 ns** | `[252.65 ns, 255.13 ns]` |
| `incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_10000r` | **264.04 ns** | `[261.23 ns, 267.07 ns]` |
| `incremental_cache_positionless_top_mark_cancel_replace_1000r` | **233.43 ns** | `[232.35 ns, 234.71 ns]` |
| `incremental_cache_positionless_higher_mark_on_fill_1000r` | **346.30 ns** | `[344.73 ns, 348.01 ns]` |
| `incremental_cache_positionless_top_mark_cancel_replace_10000r` | **235.07 ns** | `[233.79 ns, 236.45 ns]` |
| `incremental_cache_positionless_higher_mark_on_fill_10000r` | **349.33 ns** | `[347.87 ns, 351.07 ns]` |
| `incremental_cache_positionless_remove_position_10000r` | **115.22 ns** | `[113.66 ns, 116.75 ns]` |
| `incremental_cache_positionless_fill_through_flat_10000r` | **386.31 ns** | `[385.32 ns, 387.48 ns]` |
| `incremental_cache_posless_distinct_rebuild_100k/incremental_cache_rebuild_positionless_distinct_marks_100k` | **2.9480 ms** | `[2.9114 ms, 3.0031 ms]` |
| `incremental_cache_posless_distinct_rebuild_1m/incremental_cache_rebuild_positionless_distinct_marks_1m` | **40.677 ms** | `[39.787 ms, 41.548 ms]` |
| `incremental_cache_posless_mass_cancel/incremental_cache_rebuild_posless_100r_after_10k_lines_cancelled` | **3.4124 µs** | `[3.3165 µs, 3.5165 µs]` |
| `incremental_cache_dirty_shape_removals/incremental_cache_dirty_same_shape_pre_sync_removals_2k_2k` | **243.87 µs** | `[242.18 µs, 245.94 µs]` |
| `incremental_cache_uniform_book_high_quote_posless_10000r` | **235.45 ns** | `[234.37 ns, 236.64 ns]` |
| `incremental_cache_uniform_book_high_quote_positioned_10000r` | **220.59 ns** | `[218.90 ns, 222.49 ns]` |
| `incremental_cache_flow_e_early_quote_positioned_10000r` | **292.07 ns** | `[290.55 ns, 293.76 ns]` |
| `incremental_cache_uniform_book_quote_close_position_p2_10000r` | **359.18 ns** | `[357.68 ns, 361.05 ns]` |
| `incremental_cache_uniform_book_fill_roundtrip_p3_10000r` | **448.80 ns** | `[447.19 ns, 450.60 ns]` |
| `incremental_cache_z1_z3_position_close_10000r/incremental_cache_z1_quote_while_positioned_closing_fill_10000r` | **163.97 ns** | `[162.47 ns, 165.64 ns]` |
| `incremental_cache_z1_z3_position_close_10000r/incremental_cache_z3_quote_while_positioned_remove_position_10000r` | **48.041 ns** | `[47.795 ns, 48.283 ns]` |
| `incremental_cache_first_and_second_top_cancel_100kr/incremental_cache_first_and_second_top_cancel_after_rebuild_100kr` | **1.5489 ms** | `[1.5217 ms, 1.5826 ms]` |
| `incremental_cache_first_and_second_top_cancel_100kr/incremental_cache_first_and_second_top_cancel_unreserved_100kr` | **4.4812 ms** | `[4.4150 ms, 4.5487 ms]` |
| `incremental_cache_first_top_cancel_scrambled_reserved_100kr` | **2.1758 ms** | `[2.0692 ms, 2.3058 ms]` |
| `incremental_cache_first_top_cancel_1m/incremental_cache_first_top_cancel_after_rebuild_reserved_1m` | **39.728 ms** | `[37.595 ms, 42.234 ms]` |
| `incremental_cache_first_top_cancel_1m/incremental_cache_first_top_cancel_after_rebuild_scrambled_reserved_1m` | **51.721 ms** | `[49.742 ms, 53.792 ms]` |
| `incremental_cache_first_top_cancel_1m/incremental_cache_first_top_cancel_after_rebuild_random_wide_reserved_1m` | **53.704 ms** | `[52.878 ms, 54.868 ms]` |
| `incremental_cache_first_top_cancel_1m/incremental_cache_first_top_cancel_after_rebuild_outlier_reserved_1m` | **53.429 ms** | `[51.966 ms, 55.084 ms]` |
| `incremental_cache_first_top_cancel_1m/incremental_cache_first_top_cancel_after_rebuild_unreserved_1m` | **69.949 ms** | `[69.143 ms, 70.801 ms]` |
| `incremental_cache_trending_anchor_cancel_100kr/incremental_cache_trending_anchor_cancel_posless_100kr` | **487.70 ns** | `[337.80 ns, 695.90 ns]` |
| `incremental_cache_trending_anchor_cancel_100kr/incremental_cache_trending_anchor_cancel_positioned_100kr` | **420.70 ns** | `[287.40 ns, 658.20 ns]` |
| `incremental_cache_q1b_anchor_falling_burst_10kr/incremental_cache_q1b_anchor_falling_burst_posless_10kr` | **274.90 ns** | `[216.40 ns, 345.80 ns]` |
| `incremental_cache_q1b_anchor_falling_burst_10kr/incremental_cache_q1b_anchor_falling_burst_positioned_10kr` | **229.30 ns** | `[195.70 ns, 267.10 ns]` |
| `incremental_cache_on_mark_with_losses_10kd/incremental_cache_on_mark_with_losses_positioned_10kd_quotes` | **995.43 ns** | `[989.33 ns, 1.0060 µs]` |
| `incremental_cache_on_mark_with_losses_10kd/incremental_cache_on_mark_with_losses_positioned_10kd_quotes_multiline` *(cold arena)* | **40.060 µs** | `[39.572 µs, 40.557 µs]` |
| `incremental_cache_on_mark_with_losses_100kd/incremental_cache_on_mark_with_losses_positioned_100kd_quotes_multiline` *(cold arena)* | **382.55 µs** | `[376.80 µs, 390.36 µs]` |
| `incremental_cache_on_mark_with_losses_sparse_multiline/incremental_cache_on_mark_with_losses_positioned_140kd_500kn1_sparse_multiline` *(cold arena)* | **781.06 µs** | `[773.56 µs, 788.90 µs]` |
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

### Incremental Cache Resting-Index Memory Footprint (`#134`, `#148`, `#149`)

Measured in release mode (`--release`) via `core::mem::size_of` and exact `Vec` capacity totals (`resting_arena`, `resting_buckets`, `shape_arena`, `shape_buckets`, `mark_pair_arena`, `mark_pair_buckets`, `mark_pair_materialize_buf`, `materialize_scratch`):

- `size_of::<RestingNode>()`: **`240 B`**
- `size_of::<ShapeNode>()`: **`32 B`** (reduced from `224 B` by dropping the redundant 192 B `sample_ord` copy and comparing against `resting_arena[shape.head_exact].ord`)
- `size_of::<MarkPairNode>()`: **`64 B`** (intrusive balanced AVL tree links `avl_left`, `avl_right`, `avl_parent` with 2-bit balance factor packed into `line_idx_and_bf`, zero per-line tree `Vec`s)
- `materialize_scratch` (`MaterializeSortScratch`, `#168`, `#172`, `#177`, `#184`): tiered lazy/proportional footprint — **`0 B`** on `new()` / collapsed rebuilds / `D <= 64`, **`O(D)` leaf-only** (`16 * max_distinct_mark_pairs` reserved up to `8,192` pairs, e.g. `16,384 B` at `1,024` pairs; lazy unreserved `<= 2,048 B` at `D = 65` narrow or wide, `<= 4,096 B` at `D = 200`, `<= 131,072 B` up to `8,192` pairs), and **`377,856 B` (`0.36 MiB`, including `64`-entry heap `pending` stack)** only when `max_distinct_mark_pairs > 8,192` or multi-bucket materialize runs (keeps caller thread stack `<= 16 KiB` in release builds and `<= 48 KiB` in debug builds, `<= 32 KiB` leaf-only)

| Scenario | `resting_arena` | `resting_buckets` | `shape_arena` | `shape_buckets` | `mark_pair_arena` | `mark_pair_buckets` | `mark_pair_materialize_buf` + `materialize_scratch` | Total Index Footprint | Per-Order Cost |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `reserve_resting_capacity(1_000_000)` | 240,000,000 B (228.88 MiB) | 8,388,608 B (8.00 MiB) | 32,000,000 B (30.52 MiB) | 8,388,608 B (8.00 MiB) | 64,000,000 B (61.04 MiB) | 8,388,608 B (8.00 MiB) | 4,377,856 B (4.18 MiB) | **365,543,680 B (348.61 MiB)** | **365.5 B/order** |
| `reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024)` | 240,000,000 B (228.88 MiB) | 8,388,608 B (8.00 MiB) | 32,000,000 B (30.52 MiB) | 8,388,608 B (8.00 MiB) | 65,536 B (0.06 MiB) | 8,192 B (0.01 MiB) | 20,480 B (0.02 MiB) | **288,871,424 B (275.48 MiB)** | **288.9 B/order** |
| Unreserved `rebuild(1_000, 1_000_000)` (collapsed to `1,000` shapes) | 240,000,000 B (228.88 MiB) | 8,388,608 B (8.00 MiB) | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **248,388,608 B (236.88 MiB)** | **248.4 B/order** |
| Unreserved `rebuild(1_000, 1_000_000)` (`1,000,000` distinct shapes) | 240,000,000 B (228.88 MiB) | 8,388,608 B (8.00 MiB) | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **248,388,608 B (236.88 MiB)** | **248.4 B/order** |
| Unreserved `rebuild(0, 1_000_000)` (position-less distinct marks) | 240,000,000 B (228.88 MiB) | 8,388,608 B (8.00 MiB) | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **0 B** *(lazy)* | **248,388,608 B (236.88 MiB)** | **248.4 B/order** |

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
   - `PreTradeGate::evaluate`, `HierarchicalGate::evaluate`, `RingSlidingWindow`, `BucketedSlidingWindow`, `ScaledTokenBucket`, and `IncrementalAccountCache` (`evaluate_candidate` non-fallback path and fallback path once `fallback_resting_scratch` is warm; `apply_order`, `remove_order`, `on_fill`, `on_mark_with_losses`, and differing-mark overlays when `reserve_resting_capacity` / `try_reserve_resting_capacity` or `reserve_resting_capacity_with_mark_pairs` / `try_reserve_resting_capacity_with_mark_pairs` is sized for live distinct orders and total live mark pairs summed across all instrument lines, i.e. `>= 2 * lines_with_off_mark_quotes` for 2-node promotion) execute with **0 heap allocations** after startup registration.
   - `AdmissionGate::{reserve, reserve_with_positions_version, resize, commit, on_fill, rollback, rollback_token, release}` uses open-addressing `SlotHashTable` indices, dense `< 4_096` vectors, intrusive per-line lists, 4-way generation-stamped `RuleCache` tags/bodies, and reusable scratch buffers, executing with **0 heap allocations** across dense and sparse `OrderId`/`InstrumentId`/`ScopeKey` tuples when capacities are sized (`AdmissionGateConfig::with_capacities`, `reserve_order_capacity`, and `reserve_rule_cache_with_bodies`) and `(account, instrument)` pairs / scopes are pre-registered (`pre_register` / `pre_register_instruments` / `register_scope`).
   - First-touch orders on un-registered sparse instruments or exceeding `initial_order_capacity` (or `IncrementalAccountCache` operations exceeding `resting.len().max(reserved_resting_capacity)` or exceeding `reserved_mark_pair_capacity` across all instrument lines during `apply_order` / `on_fill` 2-node promotion, `materialize_line_mark_heap`, or `ensure_line_shape_indexed` — noting that `apply_order` / `on_fill` 2-node promotion consumes 2 `MarkPairNode`s per promoted uniform line, so `max_distinct_mark_pairs` should be sized `>= 2 * lines_with_off_mark_quotes`, e.g. `1_024` covers up to `512` uniform lines each with one off-mark quote and `600` such lines require `>= 1_200`) still allocate when growing internal tables (`SlotHashTable`, `acct_lines`, `live_orders`, `resting_arena`/`resting_buckets`, `shape_arena`/`shape_buckets`, `mark_pair_arena`/`mark_pair_buckets`/`mark_pair_materialize_buf`).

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
   - **`IncrementalAccountCache` (`#45`, `#107`, `#109`, `#116`, `#118`, `#119`, `#120`, `#123`, `#126`, `#127`, `#128`, `#132`, `#133`, `#134`, `#135`, `#138`, `#139`, `#140`, `#141`, `#142`, `#145`, `#146`, `#147`, `#148`, `#149`, `#150`, `#152`, `#155`, `#158`, `#159`, `#171`, `#172`, `#174`, `#175`, `#176`, `#177`, `#179`, `#180`, `#181`, `#183`, `#184`, `#187`)**: Uses a pre-allocated slab + `InstSlotMap` hash table + compact `active_lines: Vec<u32>` (`LineTable`), per-line `LineOverlayMemo` entries keyed by `(line_rev, mark, index, fee_identity)`, and an `O(1)` intrusive per-line multiset resting-order index (`resting_arena` `240 B/node` with split `(cur_mult, stale_mult, sync_epoch: u32)` + exact `entry_hash` `resting_buckets` + lazy per-line `32 B/node` `(total_mult: u32, tail_exact: u32)` `shape_arena`/`shape_buckets` built lazily on a line's first dirty-line shape-fallback lookup + per-line `resting_marks_dirty`/`resting_synced_mark`/`resting_sync_epoch` + lazy `(posless_top_pair, posless_top_count, posless_total_orders)` with `O(1)` 2-node promotion on both position-less and positioned uniform/clean lines, `O(1)` deferral on mixed-mark positioned/`q_lots != 0` unique-top removals, and an intrusive `64 B/node` balanced AVL tree built iteratively bottom-up in `O(R_line + D)` via monotonic, pairwise-disjoint block concatenation, or zero-waste `2..=65`-way streaming run-merge (`<= 4` interleaved runs or `<= 1` long run with `<= 256` short-run keys) or worst-case `O(R_line + D log D)` via dense-mark shift-bucket fast path (`max_mark - min_mark <= 4 * n`) and per-cache salted SplitMix64 smooth power-of-2 (`8..=256`) Eytzinger sample sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard + 16-lane intrusive gather + L2-local `16 B` `(u64, u32)` LSB-radix/top-64-bit shifted leaf sort (`<= 8,192` pairs) on `(mark, index)` with `<= 16 KiB` caller stack in release builds and `<= 48 KiB` in debug builds (`<= 32 KiB` leaf-only), guaranteeing worst-case `O(log D)` insert, arbitrary delete, and top-mark removal). Equal-mark `evaluate_candidate_versioned` stays `O(1)` (`46.50 ns` Criterion / `45.25 ns p50` at `100p/100r`), whereas `evaluate_candidate` with alternating slice buffers pays `O(P + R)` full field hashing (`1.27 µs` Criterion / `1.32 µs p50`).
     - **Split-multiplicity single-node Flow E & lazy `O(1)` dirty shape fallback (`#138`, `#141`, `#150`)**: Splitting `RestingNode` into `(cur_mult, stale_mult, sync_epoch: u32)` keeps one node per identical record across sync epochs (`incremental_cache_flow_e_identical_cancel_replace_after_2n_ticks_1000r`: `253.81 ns` Criterion / `270.18 ns p50`; `10000r`: `264.04 ns` Criterion / `274.73 ns p50`), while `ShapeNode.(head_exact, tail_exact)` keeps stale-bearing members contiguous at `head_exact` and fresh-only members at `tail_exact` (`incremental_cache_dirty_same_shape_pre_sync_removals_2k_2k`: `243.87 µs` Criterion / `265.08 µs p50` for `2,000` removals = `~122 ns/removal`). Note (`#150`): the first dirty-line shape-fallback lookup (`remove_order` / `on_fill`) per line per rebuild runs `ensure_line_shape_indexed` as a one-off `O(R_line)` scan (`0` heap allocations when `reserve_resting_capacity` is sized; allocates on unreserved caches), while all subsequent removals/fills on that line are `O(1)`.
     - **`O(1)` same-shape distinct-mark ops, intrusive `64 B` balanced AVL tree with `O(1)` 2-node promotion (position-less & positioned) & bottom-up materialize, zero-hash `free_line_mark_heap`, & linear `rebuild` (`#127`, `#134`, `#139`, `#145`, `#146`, `#147`, `#148`, `#149`, `#152`, `#155`, `#158`, `#159`, `#160`, `#161`, `#165`, `#166`, `#174`, `#175`, `#177`, `#179`, `#180`, `#181`, `#183`, `#184`)**: Keying `resting_buckets` by exact `entry_hash` distributes `1,000` `Buy 1 @ 90` orders at distinct placement marks uniformly across buckets (`incremental_cache_same_shape_distinct_marks_remove_apply_1000r`: `205.11 ns` Criterion / `213.38 ns p50`, and `incremental_cache_same_shape_distinct_marks_rebuild_1000r`: `25.58 µs` Criterion / `26.53 µs p50`), while lazy per-line `shape_indexed` and lazy mark tracking keep `rebuild` linear (`0 B` `shape_arena`, `0 B` `mark_pair_arena`, and `0 B` `mark_pair_materialize_buf` on unreserved `1M` rebuild = `236.88 MiB`; `incremental_cache_rebuild_positionless_distinct_marks_100k`: `2.95 ms` Criterion / `3.24 ms p50`; `1m`: `40.68 ms` Criterion / `40.03 ms p50`). On uniform/clean lines (both position-less and positioned, `#158`, `#160`), adding a distinct mark promotes in `O(1)` to a 2-node intrusive `64 B` balanced AVL tree and collapses cleanly in `O(1)` (`incremental_cache_uniform_book_high_quote_posless_10000r`: `235.45 ns` Criterion / `228.84 ns p50`; `incremental_cache_uniform_book_high_quote_positioned_10000r`: `220.59 ns` Criterion / `208.66 ns p50`; `incremental_cache_flow_e_early_quote_positioned_10000r`: `292.07 ns` Criterion / `287.11 ns p50`; `incremental_cache_uniform_book_quote_close_position_p2_10000r`: `359.18 ns` Criterion / `351.56 ns p50`; `incremental_cache_uniform_book_fill_roundtrip_p3_10000r`: `448.80 ns` Criterion / `444.01 ns p50`; isolated `Z1` closing fill `incremental_cache_z1_quote_while_positioned_closing_fill_10000r`: `163.97 ns` Criterion / `167.00 ns p50`; isolated `Z3` `remove_position` `incremental_cache_z3_quote_while_positioned_remove_position_10000r`: `48.04 ns` Criterion / `42.00 ns p50`). Note (`#166` `N15-P02`, `R16-P02`, `#174` `R17-P01`): the `O(log D)` intrusive `64 B` AVL constant factor (`Z5P` / `M3`) applies to positioned lines carrying multiple distinct `(mark, index)` pairs just as it does to position-less lines, trading a modest mean constant factor for worst-case `O(log D)` bounds and `O(1)` position closes; calling `on_mark_with_losses` frees the line's mark-pair AVL tree in `free_line_mark_heap` with zero `mark_pair_hash` recomputation via `BUCKET_HEAD_TAG` (`#166` `N15-P01`, `R16-P02`, `M2`, `#174` `M2X`: Tier 1 bulk `memset` reset `995.43 ns` Criterion / `1.04 µs p50` or Tier 2 zero-hash dense sequential arena reset when the line owns all active mark-pair nodes; Tier 2.5a linear sequential arena scan or Tier 3 `O(D_line)` zero-hash preorder unlink in multi-line books — cold arena `40.06 µs` Criterion at `D = 10k`, `382.55 µs` Criterion at `D = 100k`, and `781.06 µs` Criterion on sparse multi-line `D0 = 140k, N1 = 500k` at `reserve(1M)`, amortized `O(1)` per distinct pair placed since the previous sync). Under trending/anchor flows (`#155` `R13-01` `Q6` and `Q1b`, `#160` `R14-03` single-cancel guards, `#165` `R15-P02` `B=100k` + host-independent apply-ratio guard), the balanced AVL tree guarantees **worst-case `O(log D)`** insert, arbitrary delete, and top-mark removal on both position-less and positioned lines (`incremental_cache_trending_anchor_cancel_posless_100kr` first cancel: `487.70 ns` Criterion / `709.00 ns p50`; `incremental_cache_trending_anchor_cancel_positioned_100kr` first cancel: `420.70 ns` Criterion / `750.00 ns p50`; `incremental_cache_q1b_anchor_falling_burst_posless_10kr` first cancel after 10k burst: `274.90 ns` Criterion / `250.00 ns p50`; `incremental_cache_q1b_anchor_falling_burst_positioned_10kr` first cancel after 10k burst: `229.30 ns` Criterion / `209.00 ns p50`). On a mixed-mark line built by `rebuild` (`0 < top_count < total`), removing the unique top-mark order on a positioned (`pos_count > 0 || q_lots != 0`) line defers materialization in `O(1)` (`posless_top_count = 0`); removing/replacing it on a position-less line (or transitioning a deferred positioned line to position-less) triggers at most once per line per rebuild a one-off iterative bottom-up balanced AVL build in `materialize_line_mark_heap` (`#159` `N14-02` / `N15-01` / `R16-01` / `R17-02`, `#168` `R16-02`, `#171` `R17-01`, `#172` `R17-03`, `#175`, `#177`, `#180`, `#181`, `#183`, `#184`, `#187`, `O(R_line + D)` monotonic, pairwise-disjoint block concatenation, or zero-waste `2..=65`-way streaming run-merge for `<= 4` interleaved runs or `<= 1` long run with `<= 256` short-run keys, or worst-case `O(R_line + D log D)` via dense-mark shift-bucket fast path (`<= 4 * n`) and per-cache salted SplitMix64 smooth power-of-2 (`8..=256`) Eytzinger sample sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard + 16-lane intrusive gather + L2-local `16 B` `(u64, u32)` LSB-radix/top-64-bit shifted leaf sort (`<= 8,192` pairs) on `(mark, index)` using `MarkPairNode::avl_left`, `<= 16 KiB` caller stack in release builds and `<= 48 KiB` in debug builds (`<= 32 KiB` leaf-only), `0` rotations, `bf ∈ {-1, 0}`, `0` heap allocations when `mark_pair_arena` / `mark_pair_buckets` / `mark_pair_materialize_buf` / `materialize_scratch` are sized), after which subsequent top removals run in worst-case `O(log D)`: `incremental_cache_first_and_second_top_cancel_after_rebuild_100kr` (`1.549 ms` Criterion reserved monotonic), `incremental_cache_first_and_second_top_cancel_unreserved_100kr` (`4.481 ms` Criterion), `incremental_cache_first_top_cancel_scrambled_reserved_100kr` (`2.176 ms` Criterion), `incremental_cache_first_top_cancel_after_rebuild_reserved_1m` (`39.73 ms` Criterion), `incremental_cache_first_top_cancel_after_rebuild_scrambled_reserved_1m` (`51.72 ms` Criterion), `incremental_cache_first_top_cancel_after_rebuild_random_wide_reserved_1m` (`53.70 ms` Criterion), `incremental_cache_first_top_cancel_after_rebuild_outlier_reserved_1m` (`53.43 ms` Criterion), `incremental_cache_first_top_cancel_after_rebuild_unreserved_1m` (`69.95 ms` Criterion), `incremental_cache_positionless_top_mark_cancel_replace_{1000r,10000r}` (`233.43–235.07 ns` Criterion), `incremental_cache_positionless_higher_mark_on_fill_{1000r,10000r}` (`346.30–349.33 ns` Criterion), `incremental_cache_positionless_remove_position_10000r` (`115.22 ns` Criterion / `120.44 ns p50`), and `incremental_cache_positionless_fill_through_flat_10000r` (`386.31 ns` Criterion / `392.91 ns p50`). `on_mark_with_losses` rejects mixed position-less lines, dirty position-less lines reject off-mark orders (`#135`), fill-opened `pos_count == 0` lines (`pos_mark_unknown`) and dirty `remove_position` / `on_fill` transitions with mixed/off-mark orders fail closed (`#135`, `#145`), `reserve_resting_capacity` preallocates `mark_pair_arena` / `mark_pair_buckets` / `mark_pair_materialize_buf` to `max_resting_orders` plus `377,856 B` (`0.36 MiB`) `materialize_scratch` (`348.61 MiB` at `1M`) for full `0`-allocation mixed-mark ops, and `reserve_resting_capacity_with_mark_pairs` / `try_reserve_resting_capacity_with_mark_pairs` reserves arenas and tiered scratch buffers (`0 B` up to `64`, `16 * max_distinct_mark_pairs` leaf-only up to `8,192`, `377,856 B` above `8,192`) virtual-first before unfilled bucket tables (`#161`) for bounded distinct mark-pair reservations summed across all lines (`>= 2 * lines_with_off_mark_quotes` for 2-node promotion; `275.48 MiB` at `1M` orders and `1,024` pairs covering up to `512` uniform lines with one off-mark quote each, while `600` such lines require `>= 1_200`) (`#148`, `#154`, `#172`, `#177`, `#184`).
     - **Compact `active_lines` `O(old_live_nodes + live_lines + R)` `rebuild` clearing (`#128`, `#140`)**: `rebuild` and `LineTable::clear` iterate `&self.lines.active_lines` (swap-removed on `LineTable::remove`) and live lines' `resting_heads` lists instead of scanning `slab` or freed arena slots (`incremental_cache_rebuild_10p_100r_after_1m_reserved`: `2.73 µs` Criterion / `2.87 µs p50`; `incremental_cache_rebuild_10p_100r_after_100k_cancelled_to_100`: `4.73 µs` Criterion / `4.04 µs p50`; `incremental_cache_rebuild_posless_100r_after_10k_lines_cancelled`: `3.41 µs` Criterion / `3.42 µs p50`).
     - **`O(1)` FIFO worst-case `remove_order` & `on_fill` (`#119`, `#123`)**: Open-addressing bucket lookup unlinks even the oldest (FIFO tail) resting order in `O(1)` regardless of `R_line`: `incremental_cache_remove_order_fifo_1000r` (`203.92 ns` Criterion / `213.87 ns p50`) and `incremental_cache_remove_order_fifo_10000r` (`213.61 ns` Criterion / `220.70 ns p50`) vs LIFO head removal (`190.24 ns` Criterion / `194.98 ns p50`), and `incremental_cache_on_fill_fifo_{1000r,10000r}` measures `231.96–240.03 ns` Criterion (`237.63–248.21 ns p50`).
     - **`O(1)` pre-sized `apply_order` beyond rebuild size (`#118`, `#119`, `#123`)**: Calling `reserve_resting_capacity(10_000)` before/after a `1,000`-order `rebuild` keeps both steady-state `apply_order` + `remove_order` at `9,000` live orders (`234.04 ns` Criterion / `329.10 ns p50`) and a fresh `9,000`-order `apply_order` burst pushing `resting_arena` from `1,000` to `10,000` (`1.013 ms` Criterion / `1.148 ms p50`) allocation-free and `O(1)`.
     - **`O(1)` per-line overlay memo hit**: Unchanged `(line_rev, mark, index)` when fee-free / `Adr0014` or when `FeeModel::schedule_identity()` returns `Some(id)`: repeated queries on empty line `0` (`58.31 ns` Criterion / `55.18 ns p50`), populated line `0` with `ZeroFeeModel` (`62.15 ns` Criterion / `59.73 ns p50`), Flow C interleaved with `apply_order`/`remove_order` on another instrument (`266.10 ns` Criterion / `269.53 ns p50` for the full 3-op cycle at `100p/10_000r`), Flow D alternating between two instruments (`72.45 ns` Criterion / `71.94 ns p50` at `100p/10_000r`), and `FeeTreatment::Adr0014` even with `NoIdForwardingFeeModel` returning `schedule_identity() == None` (`68.09 ns` Criterion / `67.71 ns p50`).
     - **`O(R_line)` per-line intrusive-index miss (conditional on `R_line`, independent of `R_total`)**: Occurs on candidate mark ticks (`Flow E`, `101 <-> 102`), on candidate overlays after `on_mark_with_losses` (`resting_marks_dirty[line_idx]`), on first differing-mark evaluation after a line mutation, or on every differing-mark evaluation under `FeeTreatment::RestingFeesIncluded` when a custom `FeeModel` returns `schedule_identity() == None` (`overlay_unmemoizable_misses`). This miss path is `O(R_line)` (not `O(1)` and not `O(R_total)`): Flow E (`R_line = 100`) stays flat across a 10× increase in `R_total` (`2.674 µs` Criterion at `100p/10_000r` vs `2.613 µs` at `1_000p/100_000r`), Flow E after `on_mark_with_losses` stays flat (`2.609 µs` vs `2.598 µs` Criterion), and live `on_mark_with_losses` round-trip ticks + Flow E overlay (`100 <-> 101` line tick + `100 <-> 102` overlay) stay flat (`2.664 µs` vs `2.668 µs` Criterion). `NoIdForwardingFeeModel` under `RestingFeesIncluded` (`R_line = 100`) measures `2.581 µs` Criterion (`2.615 µs p50`).
   - **`MarginRsOracle` (`#79`, `#80`)**: Precompiled tiers and `O(1)` generation-stamped `OracleSlotMap` evaluate `64` positions + `64` resting orders across `5` tiers at `18`-dp wide arithmetic (`margin_rs_oracle_wide_64p_64r_5tier_18dp`) in `21.89 µs` Criterion (`21.89 µs p50`).
   - **`DenseScenarioCache`**: The `O(S)` incremental API (`evaluate_candidate_delta` `15.62 ns p50`, `apply_leg_delta` `23.07 ns p50` at `S = 15`) meets the `< 90 ns` design target; `evaluate_portfolio_b` remains available as the `O(L·S + O·S)` full-recompute fallback (`394.86 ns p50`).
   - **`PortfolioGreeks::apply_fill`**: Measures `55.09 ns p50` (`56.48 ns` Criterion), above the `< 25 ns` target due to two `BTreeMap` lookups (`by_underlying_bucket` and `by_bucket`) and 10-field `Decimal` checked arithmetic per fill.
   - **`StressEngine::evaluate`**: Pre-indexed underlying lookups and fast fixed-point `FastDec` arithmetic bring `500` options × `15` scenarios to `10.67 µs p50` (`10.35 µs` Criterion), within the `< 15 µs` target.
