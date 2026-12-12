use super::super::avl::StreamAvlBuilder;
use super::super::kway::KWayHeapEntry;
use super::avl::assert_freshly_materialized_bf_only_neg1_or_0;
use super::*;

#[test]
fn issue159_n15_01_sample_sort_mark_pairs_all_branches_and_avl_invariants() {
    let _read_guard = unit_perf_read_guard();
    let mut scratch = MaterializeSortScratch::default();
    let verify_sort =
        |label: &str, pairs: &[(u128, u128)], scratch: &mut MaterializeSortScratch| {
            let mut arena: Vec<MarkPairNode> = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
            let (min_mark, max_mark, min_index, max_index) = if let Some(&fp) = pairs.first() {
                let mut mm = fp.0;
                let mut xm = fp.0;
                let mut mi = fp.1;
                let mut xi = fp.1;
                for &(m, idx) in pairs.iter().skip(1) {
                    mm = mm.min(m);
                    xm = xm.max(m);
                    mi = mi.min(idx);
                    xi = xi.max(idx);
                }
                (mm, xm, mi, xi)
            } else {
                (0, 0, 0, 0)
            };
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                scratch,
                min_mark,
                max_mark,
                min_index,
                max_index,
                pairs.iter().all(|&(m, idx)| m == idx),
            );
            assert_eq!(buf.len(), pairs.len(), "{label}: length mismatch");
            let mut seen = vec![false; pairs.len()];
            for &idx in &buf {
                let u = idx as usize;
                assert!(!seen[u], "{label}: duplicate node idx {u}");
                seen[u] = true;
            }
            for w in buf.windows(2) {
                let a = &arena[w[0] as usize];
                let b = &arena[w[1] as usize];
                assert!(
                    (a.mark, a.index) <= (b.mark, b.index),
                    "{label}: out of order ({}, {}) > ({}, {})",
                    a.mark,
                    a.index,
                    b.mark,
                    b.index
                );
            }
        };

    // 1. Small-slice fast paths (d <= 64) keep scratch unallocated.
    for d in [0_usize, 1, 2, 17, 64] {
        let pairs: Vec<(u128, u128)> = (0..d)
            .map(|i| {
                let k = ((i * 7919) % d.max(1)) as u128;
                (100 + k, 50 + (k % 5))
            })
            .collect();
        verify_sort("small_slice", &pairs, &mut scratch);
    }
    assert_eq!(scratch.allocated_bytes(), 0);

    // 2. All keys identical.
    verify_sort("all_equal", &vec![(42, 99); 200], &mut scratch);

    // 3. Equal mark, varying index (`leaf_u64` and `sample_sort` paths).
    let idx_only_small: Vec<(u128, u128)> = (0..300_usize)
        .map(|i| (500, 100 + ((i * 7919) % 300) as u128))
        .collect();
    verify_sort("index_only_small", &idx_only_small, &mut scratch);
    let idx_only_large: Vec<(u128, u128)> = (0..10_000_usize)
        .map(|i| (500, 100 + ((i * 7919) % 10_000) as u128))
        .collect();
    verify_sort("index_only_large", &idx_only_large, &mut scratch);

    // 4. Dense scrambled (same index & distinct index).
    let dense_const_idx: Vec<(u128, u128)> = (0..12_000_usize)
        .map(|i| (100 + ((i * 7919) % 12_000) as u128, 7))
        .collect();
    verify_sort("dense_const_idx", &dense_const_idx, &mut scratch);
    let dense_eq_idx: Vec<(u128, u128)> = (0..12_000_usize)
        .map(|i| {
            let v = 100 + ((i * 7919) % 12_000) as u128;
            (v, v)
        })
        .collect();
    verify_sort("dense_eq_idx", &dense_eq_idx, &mut scratch);

    // 5. Random u64 & random_wide (40-bit sparse marks).
    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let random_u64: Vec<(u128, u128)> = (0..15_000_usize)
        .map(|i| {
            let r = splitmix(i as u64);
            (u128::from(r), 42)
        })
        .collect();
    verify_sort("random_u64", &random_u64, &mut scratch);

    let random_wide_40: Vec<(u128, u128)> = (0..15_000_usize)
        .map(|i| {
            let r = splitmix(i as u64) & ((1_u64 << 40) - 1);
            (100 + u128::from(r), 100 + u128::from(r))
        })
        .collect();
    verify_sort("random_wide_40bit", &random_wide_40, &mut scratch);

    // 6. Random u128 marks & 1 mark + random u128 indices.
    let random_u128: Vec<(u128, u128)> = (0..12_000_usize)
        .map(|i| {
            let hi = u128::from(splitmix((i * 2) as u64));
            let lo = u128::from(splitmix((i * 2 + 1) as u64));
            ((hi << 64) | lo, u128::from(splitmix((i * 3) as u64)))
        })
        .collect();
    verify_sort("random_u128", &random_u128, &mut scratch);

    let one_mark_u128_idx: Vec<(u128, u128)> = (0..12_000_usize)
        .map(|i| {
            let hi = u128::from(splitmix((i * 2) as u64));
            let lo = u128::from(splitmix((i * 2 + 1) as u64));
            (777, (hi << 64) | lo)
        })
        .collect();
    verify_sort("one_mark_random_u128_idx", &one_mark_u128_idx, &mut scratch);

    // 7. 16 marks x 30-bit index.
    let sixteen_marks_30bit_idx: Vec<(u128, u128)> = (0..16_000_usize)
        .map(|i| {
            let m = 1_000 + u128::from((splitmix(i as u64) >> 60) & 15);
            let idx = 1_000 + u128::from(splitmix((i + 100_000) as u64) & ((1_u64 << 30) - 1));
            (m, idx)
        })
        .collect();
    verify_sort("16_marks_30bit_idx", &sixteen_marks_30bit_idx, &mut scratch);

    // 8. 2^43 + i scrambled + outlier at mark = 1, and dense-mask outlier (every bit set).
    let mut hi43_outlier: Vec<(u128, u128)> = (0..15_000_usize)
        .map(|i| {
            let k = ((i * 7919) % 15_000) as u128;
            let m = (1_u128 << 43) + k;
            (m, m)
        })
        .collect();
    hi43_outlier[7_500] = (1, 1);
    verify_sort("hi43_plus_outlier", &hi43_outlier, &mut scratch);

    let mut dense_mask_outlier: Vec<(u128, u128)> = (0..15_000_usize)
        .map(|i| {
            let k = ((i * 7919) % 15_000) as u128;
            (100 + k, 100 + k)
        })
        .collect();
    dense_mask_outlier[0] = (u128::MAX ^ 123, 0);
    dense_mask_outlier[1] = (1, 1);
    verify_sort("dense_mask_outlier", &dense_mask_outlier, &mut scratch);

    // 9. Skewed buckets: many identical keys + outliers, and multi-pass > leaf cap.
    let mut skewed_equal = vec![(42_u128, 77_u128); 10_000];
    skewed_equal[0] = (42_u128, 1_u128 << 90);
    skewed_equal[5_000] = (1_u128 << 80, 1);
    verify_sort("skewed_equal_with_outliers", &skewed_equal, &mut scratch);

    let mut skewed_heavy_min = vec![(10_u128, 10_u128); 10_000];
    skewed_heavy_min[9_999] = (1_u128 << 90, 99);
    verify_sort("skewed_heavy_min_one_hi", &skewed_heavy_min, &mut scratch);

    // 10. End-to-end 10,000 scrambled `(i * 7919) % 10_000` + outlier via materialize_line_mark_heap
    //     with full AVL invariant verification (plus iterative link_sorted_mark_pair_avl).
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let k = 10_000_usize;
    let mut orders: Vec<RestingOrderExposure> = (0..k)
        .map(|i| {
            let key = (i * 7919) % k;
            let m = (1_u128 << 43) + (key as u128);
            RestingOrderExposure {
                instrument_id: InstrumentId(0),
                kind: InstrumentKind::Spot,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 50 + ((i % 17) as u128),
                mark_price_ticks: m,
                index_price_ticks: m,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            }
        })
        .collect();
    orders.push(RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 1,
        mark_price_ticks: 1,
        index_price_ticks: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    });
    let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
    for o in &orders {
        *oracle
            .entry((o.mark_price_ticks, o.index_price_ticks))
            .or_insert(0) += 1;
    }
    let mut cache = IncrementalAccountCache::new(
        AccountId(3),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    cache.reserve_resting_capacity(k + 8);
    assert!(cache.materialize_scratch.is_reserved());
    cache.rebuild(&[], &orders, 1);
    let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
    cache.materialize_line_mark_heap(line_idx);
    assert!(cache.mark_pair_materialize_buf.is_empty());
    validate_line_avl_state(&cache, line_idx, &oracle);
    assert_freshly_materialized_bf_only_neg1_or_0(&cache, cache.lines.posless_heap_root[line_idx]);
}

#[test]
fn issue171_r17_01_sample_sort_adversarial_strided_periodic_and_depth_guard() {
    fn build_adv_ranks(n: usize) -> Vec<usize> {
        let mut ranks = vec![usize::MAX; n];
        let mut cur: Vec<usize> = (0..n).collect();
        let mut hi_rank = n;
        while cur.len() > SAMPLE_SORT_LEAF_U64_CAP {
            let len = cur.len();
            let target_buckets = len
                .div_ceil(512)
                .next_power_of_two()
                .clamp(32, SAMPLE_SORT_BUCKETS);
            let s = len.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
            let cut = s / target_buckets;
            let count = s - cut;
            let mut is_top = vec![false; len];
            for (assign, i) in (hi_rank - count..).zip(cut..s) {
                let pos = (i * len) / s;
                is_top[pos] = true;
                ranks[cur[pos]] = assign;
            }
            hi_rank -= count;

            // Simulate 16-lane LIFO push + round-robin drain for bucket 0.
            let mut lanes: [Vec<usize>; 16] = Default::default();
            let mut b_cnt = 0_usize;
            for (pos, &orig) in cur.iter().enumerate() {
                if !is_top[pos] {
                    lanes[b_cnt & 15].push(orig);
                    b_cnt += 1;
                }
            }
            let mut next_cur = Vec::with_capacity(b_cnt);
            let mut cursors = [0_usize; 16];
            for lane in 0..16 {
                cursors[lane] = lanes[lane].len();
            }
            while next_cur.len() < b_cnt {
                for lane in 0..16 {
                    if cursors[lane] > 0 {
                        cursors[lane] -= 1;
                        next_cur.push(lanes[lane][cursors[lane]]);
                    }
                }
            }
            cur = next_cur;
        }
        for (r, &orig) in cur.iter().enumerate() {
            ranks[orig] = r;
        }
        ranks
    }

    let verify_pairs_sorted =
        |label: &str, pairs: &[(u128, u128)], pin_seed: bool| -> SampleSortTestStats {
            let mut scratch = MaterializeSortScratch::default();
            if pin_seed {
                scratch.seed_salt = 0;
                scratch.seed_counter = 0;
            }
            let mut arena: Vec<MarkPairNode> = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
            let (mut mm, mut xm, mut mi, mut xi) = (pairs[0].0, pairs[0].0, pairs[0].1, pairs[0].1);
            for &(m, i) in pairs.iter().skip(1) {
                mm = mm.min(m);
                xm = xm.max(m);
                mi = mi.min(i);
                xi = xi.max(i);
            }
            let stats = IncrementalAccountCache::sample_sort_mark_pairs_with_stats(
                &mut arena,
                &mut buf,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                pairs.iter().all(|&(m, i)| m == i),
            );
            assert_eq!(buf.len(), pairs.len(), "{label}: length mismatch");
            let mut seen = vec![false; pairs.len()];
            for &idx in &buf {
                let u = idx as usize;
                assert!(!seen[u], "{label}: duplicate idx {u}");
                seen[u] = true;
            }
            for w in buf.windows(2) {
                let a = &arena[w[0] as usize];
                let b = &arena[w[1] as usize];
                assert!(
                    (a.mark, a.index) <= (b.mark, b.index),
                    "{label}: out of order ({}, {}) > ({}, {})",
                    a.mark,
                    a.index,
                    b.mark,
                    b.index
                );
            }
            stats
        };

    // Single-level fixed-seed SplitMix64 adversary targeting only `(depth=0, retried=false)`:
    // rescued on the deterministic retry (`retried=true`) with `guard_triggers == 0`.
    let build_hashed_adv_ranks_single =
        |n: usize, seed_counter: u64, mark_of: fn(usize) -> u128| -> Vec<usize> {
            let mut ranks = vec![usize::MAX; n];
            let mut cur: Vec<usize> = (0..n).collect();
            let mut hi_rank = n;
            let cur_min_mark = mark_of(0);
            let cur_max_mark = mark_of(n - 1);
            let target_buckets = IncrementalAccountCache::sample_sort_target_buckets(
                n,
                cur_max_mark - cur_min_mark,
                cur_max_mark - cur_min_mark,
            );
            let s = n.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
            let seed: u64 = (n as u64)
                ^ (0_u64).rotate_left(17)
                ^ (0_u64).rotate_left(33)
                ^ (cur_min_mark as u64).rotate_left(7)
                ^ (cur_max_mark as u64).rotate_left(41)
                ^ seed_counter.rotate_left(23);
            let mut newly_sampled = Vec::with_capacity(s);
            for i in 0..s {
                let pos = (((IncrementalAccountCache::sample_sort_mix64(seed.wrapping_add(i as u64))
                    as u128)
                    * (n as u128))
                    >> 64) as usize;
                newly_sampled.push(cur[pos]);
            }
            newly_sampled.sort_unstable();
            newly_sampled.dedup();
            let new_cnt = newly_sampled.len();
            for (offset, &orig) in newly_sampled.iter().enumerate() {
                ranks[orig] = hi_rank - new_cnt + offset;
            }
            hi_rank -= new_cnt;
            cur.retain(|&orig| ranks[orig] == usize::MAX);
            for (r, &orig) in cur.iter().enumerate() {
                ranks[orig] = r;
            }
            debug_assert_eq!(hi_rank, cur.len());
            ranks
        };

    // Multi-level SplitMix64 adversary simulating both `retried=false` (depth=0) and
    // `retried=true` (depth>=1) + Lemire reduction + 16-lane LIFO drain level by level.
    let build_hashed_adv_ranks_multi =
        |n: usize, seed_counter: u64, mark_of: fn(usize) -> u128| -> Vec<usize> {
            let mut ranks = vec![usize::MAX; n];
            let mut cur: Vec<usize> = (0..n).collect();
            let mut hi_rank = n;
            let cur_min_mark = mark_of(0);
            let mut cur_max_mark = mark_of(n - 1);
            let mut depth = 0_u8;
            let mut retried = false;
            while cur.len() > SAMPLE_SORT_LEAF_U64_CAP {
                let len = cur.len();
                let target_buckets = IncrementalAccountCache::sample_sort_target_buckets(
                    len,
                    cur_max_mark - cur_min_mark,
                    cur_max_mark - cur_min_mark,
                );
                let s = len.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
                let retry_salt = if retried {
                    0x9E37_79B9_7F4A_7C15_u64
                } else {
                    0
                };
                let seed: u64 = (len as u64)
                    ^ (0_u64).rotate_left(17)
                    ^ (depth as u64).rotate_left(33)
                    ^ (cur_min_mark as u64).rotate_left(7)
                    ^ (cur_max_mark as u64).rotate_left(41)
                    ^ seed_counter.rotate_left(23)
                    ^ retry_salt;
                let mut sampled_pos = Vec::with_capacity(s);
                let mut newly_sampled = Vec::with_capacity(s);
                for i in 0..s {
                    let pos =
                        (((IncrementalAccountCache::sample_sort_mix64(seed.wrapping_add(i as u64))
                            as u128)
                            * (len as u128))
                            >> 64) as usize;
                    sampled_pos.push(pos);
                    if ranks[cur[pos]] == usize::MAX {
                        newly_sampled.push(cur[pos]);
                    }
                }
                newly_sampled.sort_unstable();
                newly_sampled.dedup();
                let new_cnt = newly_sampled.len();
                for (offset, &orig) in newly_sampled.iter().enumerate() {
                    ranks[orig] = hi_rank - new_cnt + offset;
                }
                hi_rank -= new_cnt;

                let mut samples: Vec<u128> = sampled_pos
                    .iter()
                    .map(|&pos| mark_of(ranks[cur[pos]]))
                    .collect();
                samples.sort_unstable();
                let mut splitters = Vec::with_capacity(target_buckets - 1);
                for j in 1..target_buckets {
                    let cand = samples[(j * s) / target_buckets];
                    if splitters.last().is_none_or(|&prev| cand > prev) {
                        splitters.push(cand);
                    }
                }
                let Some(&splitter_0_mark) = splitters.first() else {
                    break;
                };

                let mut lanes: [Vec<usize>; 16] = Default::default();
                let mut b_cnt = 0_usize;
                for &orig in &cur {
                    let in_b0 = ranks[orig] == usize::MAX || mark_of(ranks[orig]) < splitter_0_mark;
                    if in_b0 {
                        lanes[b_cnt & 15].push(orig);
                        b_cnt += 1;
                    }
                }
                let mut next_cur = Vec::with_capacity(b_cnt);
                let mut cursors = [0_usize; 16];
                for lane in 0..16 {
                    cursors[lane] = lanes[lane].len();
                }
                while next_cur.len() < b_cnt {
                    for lane in 0..16 {
                        if cursors[lane] > 0 {
                            cursors[lane] -= 1;
                            next_cur.push(lanes[lane][cursors[lane]]);
                        }
                    }
                }
                cur = next_cur;
                cur_max_mark = splitter_0_mark;
                depth = depth.saturating_add(1);
                retried = true;
            }
            for &orig in &cur {
                if ranks[orig] == usize::MAX {
                    hi_rank -= 1;
                    ranks[orig] = hi_rank;
                }
            }
            debug_assert_eq!(hi_rank, 0);
            ranks
        };

    // 1. Adversarial strided order (sparse stride bypasses dense fast path, exercises SplitMix64 + introsort guard).
    let n_adv = 70_000_usize;
    let adv = build_adv_ranks(n_adv);
    let adv_sparse: Vec<(u128, u128)> = adv
        .iter()
        .map(|&r| {
            let m = 1_000 + (r as u128) * 1_000_000;
            (m, m)
        })
        .collect();
    verify_pairs_sorted("adv_sparse_70k", &adv_sparse, false);

    let adv_dense: Vec<(u128, u128)> = adv
        .iter()
        .map(|&r| {
            let m = 1_000 + (r as u128);
            (m, m)
        })
        .collect();
    verify_pairs_sorted("adv_dense_70k", &adv_dense, false);

    // 1b. Single-level fixed-seed adversary (pinned seed_salt=0, seed_counter=0 -> 1):
    // rescued by `retried = true` with `guard_triggers == 0`.
    let mark_of_sparse = |r: usize| 1_000 + (r as u128) * 1_000_000;
    let single_adv = build_hashed_adv_ranks_single(n_adv, 1, mark_of_sparse);
    let single_adv_sparse: Vec<(u128, u128)> = single_adv
        .iter()
        .map(|&r| {
            let m = mark_of_sparse(r);
            (m, m)
        })
        .collect();
    let single_stats = verify_pairs_sorted("hashed_adv_single_70k", &single_adv_sparse, true);
    assert_eq!(
        single_stats.guard_triggers, 0,
        "single-level fixed-seed adversary should be rescued by retry without fallback, got {single_stats:?}"
    );
    assert!(
        single_stats.max_depth_seen <= 2,
        "single-level retry should stay shallow, got {single_stats:?}"
    );

    // 1c. Multi-level SplitMix64 adversary (`retried=false` at depth=0 AND `retried=true` at depth=1..):
    // must trigger the MSD skew fallback guard at depth <= 2 when unsalted (`seed_salt=0`),
    // whereas a fresh default `MaterializeSortScratch` (non-zero `seed_salt`) defeats it with
    // `guard_triggers == 0` (R20-06).
    let tiers_salt = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let cache_a = IncrementalAccountCache::new(
        AccountId(901),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers_salt.clone(),
    )
    .unwrap();
    let cache_b = IncrementalAccountCache::new(
        AccountId(902),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers_salt,
    )
    .unwrap();
    assert_ne!(cache_a.materialize_scratch.seed_salt, 0);
    assert_ne!(cache_b.materialize_scratch.seed_salt, 0);
    assert_ne!(
        cache_a.materialize_scratch.seed_salt, cache_b.materialize_scratch.seed_salt,
        "fresh caches must receive distinct per-cache seed_salt values"
    );

    let hashed_adv = build_hashed_adv_ranks_multi(n_adv, 1, mark_of_sparse);
    let hashed_adv_sparse: Vec<(u128, u128)> = hashed_adv
        .iter()
        .map(|&r| {
            let m = mark_of_sparse(r);
            (m, m)
        })
        .collect();
    {
        let mut scratch_a = MaterializeSortScratch::default();
        let mut scratch_b = MaterializeSortScratch::default();
        assert_ne!(scratch_a.seed_salt, 0);
        assert_ne!(scratch_b.seed_salt, 0);
        assert_ne!(scratch_a.seed_salt, scratch_b.seed_salt);
        let probe_arena: Vec<MarkPairNode> = hashed_adv_sparse
            .iter()
            .map(|&(mark, index)| MarkPairNode {
                mark,
                index,
                count: 1,
                line_idx_and_bf: 0,
                avl_left: EMPTY_NODE,
                avl_right: EMPTY_NODE,
                avl_parent: EMPTY_NODE,
                bucket_prev: EMPTY_NODE,
                bucket_next: EMPTY_NODE,
            })
            .collect();
        let probe_buf: Vec<u32> = (0..u32::try_from(hashed_adv_sparse.len()).unwrap()).collect();
        let probe_range = SampleSortPendingRange {
            lo: 0,
            hi: probe_buf.len(),
            min_mark: mark_of_sparse(0),
            max_mark: mark_of_sparse(n_adv - 1),
            min_idx: mark_of_sparse(0),
            max_idx: mark_of_sparse(n_adv - 1),
            depth: 0,
            retried: false,
            force_msd: false,
        };
        IncrementalAccountCache::sample_sort_choose_splitters(
            &probe_arena,
            &probe_buf,
            &mut scratch_a,
            0,
            &probe_range,
        );
        IncrementalAccountCache::sample_sort_choose_splitters(
            &probe_arena,
            &probe_buf,
            &mut scratch_b,
            0,
            &probe_range,
        );
        assert_ne!(
            scratch_a.samples, scratch_b.samples,
            "distinct seed_salt must produce distinct sample sequences on equal inputs"
        );
        assert_ne!(
            scratch_a.sorted_splitters, scratch_b.sorted_splitters,
            "distinct seed_salt must produce distinct splitters on equal inputs"
        );
    }

    let hashed_stats = verify_pairs_sorted("hashed_adv_multi_70k", &hashed_adv_sparse, true);
    assert!(
        hashed_stats.guard_triggers >= 1 && hashed_stats.max_depth_seen <= 2,
        "expected MSD/depth guard to fire early on multi-level SplitMix64 adversary, got {hashed_stats:?}"
    );
    let salted_stats =
        verify_pairs_sorted("hashed_adv_multi_70k_salted", &hashed_adv_sparse, false);
    assert_eq!(
        salted_stats.guard_triggers, 0,
        "fresh default MaterializeSortScratch (non-zero seed_salt) must defeat salt-free adversary without guard fallback, got {salted_stats:?}"
    );

    // 1d. Release white-box timing: even with pinned seed_salt=0 & seed_counter=0, the MSD
    //     shift-bucket skew fallback keeps 100k `adv_hashed_multi` < 2.00x of `shuffled`.
    #[cfg(not(debug_assertions))]
    {
        let k_tim = 100_000_usize;
        let adv_multi_ranks = build_hashed_adv_ranks_multi(k_tim, 1, mark_of_sparse);
        let adv_pairs: Vec<(u128, u128)> = adv_multi_ranks
            .iter()
            .map(|&r| {
                let m = mark_of_sparse(r);
                (m, m)
            })
            .collect();
        let shuf_ranks = {
            let mut v: Vec<usize> = (0..k_tim).collect();
            for i in (1..k_tim).rev() {
                let j =
                    (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x517C_C1B7_2722_0A95)
                        as usize)
                        % (i + 1);
                v.swap(i, j);
            }
            v
        };
        let shuf_pairs: Vec<(u128, u128)> = shuf_ranks
            .iter()
            .map(|&r| {
                let m = mark_of_sparse(r);
                (m, m)
            })
            .collect();

        let mk_arena = |pairs: &[(u128, u128)]| -> Vec<MarkPairNode> {
            pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect()
        };
        let mut adv_arena = mk_arena(&adv_pairs);
        let mut shuf_arena = mk_arena(&shuf_pairs);
        let min_m = mark_of_sparse(0);
        let max_m = mark_of_sparse(k_tim - 1);
        let init_buf: Vec<u32> = (0..u32::try_from(k_tim).unwrap()).collect();
        let mut buf = init_buf.clone();
        let mut scratch = MaterializeSortScratch::default();
        scratch.ensure_full_reserved();

        let _unit_perf_guard = unit_perf_write_guard();
        // 1 untimed warmup for both inputs.
        buf.copy_from_slice(&init_buf);
        scratch.seed_salt = 0;
        scratch.seed_counter = 0;
        IncrementalAccountCache::sample_sort_mark_pairs(
            &mut adv_arena,
            &mut buf,
            &mut scratch,
            min_m,
            max_m,
            min_m,
            max_m,
            true,
        );
        buf.copy_from_slice(&init_buf);
        scratch.seed_salt = 0;
        scratch.seed_counter = 0;
        IncrementalAccountCache::sample_sort_mark_pairs(
            &mut shuf_arena,
            &mut buf,
            &mut scratch,
            min_m,
            max_m,
            min_m,
            max_m,
            true,
        );

        let mut ratios = Vec::with_capacity(11);
        for iter in 0..11_usize {
            let (dt_adv, dt_shuf) = if (iter & 1) == 0 {
                buf.copy_from_slice(&init_buf);
                scratch.seed_salt = 0;
                scratch.seed_counter = 0;
                let t0 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut adv_arena,
                    &mut buf,
                    &mut scratch,
                    min_m,
                    max_m,
                    min_m,
                    max_m,
                    true,
                );
                let a = t0.elapsed().as_nanos().max(1);

                buf.copy_from_slice(&init_buf);
                scratch.seed_salt = 0;
                scratch.seed_counter = 0;
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut shuf_arena,
                    &mut buf,
                    &mut scratch,
                    min_m,
                    max_m,
                    min_m,
                    max_m,
                    true,
                );
                let s = t1.elapsed().as_nanos().max(1);
                (a, s)
            } else {
                buf.copy_from_slice(&init_buf);
                scratch.seed_salt = 0;
                scratch.seed_counter = 0;
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut shuf_arena,
                    &mut buf,
                    &mut scratch,
                    min_m,
                    max_m,
                    min_m,
                    max_m,
                    true,
                );
                let s = t1.elapsed().as_nanos().max(1);

                buf.copy_from_slice(&init_buf);
                scratch.seed_salt = 0;
                scratch.seed_counter = 0;
                let t0 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut adv_arena,
                    &mut buf,
                    &mut scratch,
                    min_m,
                    max_m,
                    min_m,
                    max_m,
                    true,
                );
                let a = t0.elapsed().as_nanos().max(1);
                (a, s)
            };
            ratios.push((dt_adv * 1_000) / dt_shuf);
        }
        drop(_unit_perf_guard);
        ratios.sort_unstable();
        let med_ratio = ratios[5];
        // Broken-MSD-skew-fallback detector (< 3.000x after 1 untimed warmup + 11 alternating
        // paired rounds; fallback failure reads > 5x). This is intentionally not a tight
        // relative regression gate — release perf acceptance is gated by native x86_64
        // paired runs on flumix (~35% headroom above 2.226x on x86_64 flumix 7eda151 full
        // parallel run 2).
        // Measured release distributions: arm64 ~1.28x..1.45x; x86_64 flumix up to 2.226x.
        assert!(
            med_ratio < 3_000,
            "R19-P03 MSD skew fallback failed: paired_med_ratio={:.3}x >= 3.000x",
            med_ratio as f64 / 1_000.0
        );
    }

    // 2. Periodic round-robin ladders P = 488 and P = 4_096 at n = 65_536.
    let n_per = 65_536_usize;
    for &p in &[488_usize, 4_096_usize] {
        let ladder_sparse: Vec<(u128, u128)> = (0..n_per)
            .map(|i| {
                let rank = (i % p) * (n_per / p + 1) + i / p;
                let m = 1_000 + (rank as u128) * 1_000_000;
                (m, m)
            })
            .collect();
        verify_pairs_sorted(&format!("periodic_sparse_P{p}"), &ladder_sparse, false);

        let ladder_dense: Vec<(u128, u128)> = (0..n_per)
            .map(|i| {
                let rank = (i % p) * (n_per / p + 1) + i / p;
                let m = 1_000 + (rank as u128);
                (m, m)
            })
            .collect();
        verify_pairs_sorted(&format!("periodic_dense_P{p}"), &ladder_dense, false);
    }

    // 3. Skewed duplicate/outlier inputs exercising k==1 and len > n/2 introsort/MSD fallbacks.
    let mut skew_min_heavy = vec![(10_u128, 10_u128); 12_000];
    for (i, slot) in skew_min_heavy.iter_mut().take(12).enumerate() {
        *slot = (10 + ((i as u128 + 1) << 70), i as u128);
    }
    verify_pairs_sorted("skew_min_heavy_12k", &skew_min_heavy, false);

    let mut skew_max_heavy = vec![(1_u128 << 90, 77_u128); 12_000];
    for (i, slot) in skew_max_heavy.iter_mut().take(12).enumerate() {
        *slot = (1 + (i as u128), 77);
    }
    verify_pairs_sorted("skew_max_heavy_12k", &skew_max_heavy, false);
}

#[test]
fn issue172_r17_03_materialize_scratch_proportional_and_lazy_footprint() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let mk_ord = |mark: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };

    let run_unreserved_d = |d: usize, wide: bool| -> usize {
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        let mut orders: Vec<RestingOrderExposure> = (0..d)
            .map(|i| {
                let k = ((i * 7_919) % d) as u128;
                let m = if wide {
                    (1_u128 << 80) + k * (1_u128 << 65)
                } else {
                    100 + k
                };
                mk_ord(m)
            })
            .collect();
        let top_ord = mk_ord(if wide {
            (1_u128 << 80) + (d as u128) * (1_u128 << 65)
        } else {
            100 + (d as u128)
        });
        orders.push(top_ord);
        cache.rebuild(&[], &orders, 1);
        assert_eq!(cache.materialize_scratch.allocated_bytes(), 0);
        cache.remove_order(&top_ord).unwrap();
        let bytes_after_first = cache.materialize_scratch.allocated_bytes();
        cache.rebuild(&[], &orders, 2);
        assert_eq!(
            cache.materialize_scratch.allocated_bytes(),
            bytes_after_first
        );
        bytes_after_first
    };

    assert_eq!(run_unreserved_d(63, false), 0);
    assert!(run_unreserved_d(64, false) <= 2_048 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 65 pairs (64 + top): leaf_u64 cap 128 + kway_heap cap 65
    assert!(run_unreserved_d(199, false) <= 4_096 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 200 pairs
    assert!(run_unreserved_d(64, true) <= 2_048 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 65 wide pairs
    assert!(run_unreserved_d(4_999, false) <= 131_072 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 5,000 narrow
    assert!(run_unreserved_d(8_191, true) <= 131_072 + 65 * core::mem::size_of::<KWayHeapEntry>()); // D = 8,192 wide
    const KWAY_HEAP_BYTES: usize =
        SAMPLE_SORT_KWAY_HEAP_CAP * core::mem::size_of::<KWayHeapEntry>();
    const FULL_SCRATCH_BYTES: usize = 371_712
        + SAMPLE_SORT_PENDING_CAP * core::mem::size_of::<SampleSortPendingRange>()
        + KWAY_HEAP_BYTES;
    assert_eq!(FULL_SCRATCH_BYTES, 380_976);
    assert_eq!(run_unreserved_d(8_999, false), FULL_SCRATCH_BYTES); // D = 9,000: full sample sort

    // Reserved tiered scratch footprints + incremental upgrades.
    let mut res_cache = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
    res_cache.reserve_resting_capacity_with_mark_pairs(100, 64);
    assert_eq!(res_cache.materialize_scratch.allocated_bytes(), 0);
    res_cache.reserve_resting_capacity_with_mark_pairs(100, 65);
    assert_eq!(
        res_cache.materialize_scratch.allocated_bytes(),
        16 * 65 + KWAY_HEAP_BYTES
    );
    res_cache.reserve_resting_capacity_with_mark_pairs(100, 200);
    assert_eq!(
        res_cache.materialize_scratch.allocated_bytes(),
        16 * 200 + KWAY_HEAP_BYTES
    );
    res_cache.reserve_resting_capacity_with_mark_pairs(100, 8_192);
    assert_eq!(
        res_cache.materialize_scratch.allocated_bytes(),
        16 * 8_192 + KWAY_HEAP_BYTES
    );
    res_cache.reserve_resting_capacity_with_mark_pairs(100, 8_193);
    assert_eq!(
        res_cache.materialize_scratch.allocated_bytes(),
        FULL_SCRATCH_BYTES
    );

    let mut res_1m_bounded =
        IncrementalAccountCache::new(AccountId(3), sem, ft, tiers.clone()).unwrap();
    res_1m_bounded.reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024);
    assert_eq!(
        res_1m_bounded.materialize_scratch.allocated_bytes(),
        16 * 1_024 + KWAY_HEAP_BYTES
    );

    let mut res_1m_full = IncrementalAccountCache::new(AccountId(4), sem, ft, tiers).unwrap();
    res_1m_full.reserve_resting_capacity(1_000_000);
    assert_eq!(
        res_1m_full.materialize_scratch.allocated_bytes(),
        FULL_SCRATCH_BYTES
    );
}

#[test]
fn issue159_r17_02_dense_shift_bucket_fast_path_and_duplicates() {
    let _read_guard = unit_perf_read_guard();
    let mut scratch = MaterializeSortScratch::default();
    let verify_dense =
        |label: &str, pairs: &[(u128, u128)], scratch: &mut MaterializeSortScratch| {
            let mut arena: Vec<MarkPairNode> = pairs
                .iter()
                .map(|&(mark, index)| MarkPairNode {
                    mark,
                    index,
                    count: 1,
                    line_idx_and_bf: 0,
                    avl_left: EMPTY_NODE,
                    avl_right: EMPTY_NODE,
                    avl_parent: EMPTY_NODE,
                    bucket_prev: EMPTY_NODE,
                    bucket_next: EMPTY_NODE,
                })
                .collect();
            let mut buf: Vec<u32> = (0..u32::try_from(pairs.len()).unwrap()).collect();
            let (mut mm, mut xm, mut mi, mut xi) = (pairs[0].0, pairs[0].0, pairs[0].1, pairs[0].1);
            for &(m, i) in pairs.iter().skip(1) {
                mm = mm.min(m);
                xm = xm.max(m);
                mi = mi.min(i);
                xi = xi.max(i);
            }
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                scratch,
                mm,
                xm,
                mi,
                xi,
                pairs.iter().all(|&(m, i)| m == i),
            );
            for w in buf.windows(2) {
                let a = &arena[w[0] as usize];
                let b = &arena[w[1] as usize];
                assert!(
                    (a.mark, a.index) <= (b.mark, b.index),
                    "{label}: out of order"
                );
            }
        };

    // 1. Duplicate marks with all_index_eq_mark == true (mark_span <= 2*n).
    let dup_eq: Vec<(u128, u128)> = (0..20_000_usize)
        .map(|i| {
            let m = 1_000 + (((i * 7_919) % 10_000) as u128) * 3;
            (m, m)
        })
        .collect();
    verify_dense("dense_dup_eq_20k", &dup_eq, &mut scratch);

    // 2. Duplicate marks with min_idx == max_idx (index != mark).
    let dup_const_idx: Vec<(u128, u128)> = (0..20_000_usize)
        .map(|i| {
            let m = 500 + (((i * 7_919) % 5_000) as u128) * 7;
            (m, 42)
        })
        .collect();
    verify_dense("dense_dup_const_idx_20k", &dup_const_idx, &mut scratch);

    // 3. mark_span == 1 with 20k elements (triggers shift=0, num_buckets=2, len > n/2 fallback).
    let two_marks: Vec<(u128, u128)> = (0..20_000_usize)
        .map(|i| if i % 4 == 0 { (101, 7) } else { (100, 7) })
        .collect();
    verify_dense("dense_span_1_20k", &two_marks, &mut scratch);

    // 4. End-to-end materialize_line_mark_heap on 20k dense scrambled orders with duplicates.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let orders: Vec<RestingOrderExposure> = (0..20_000_usize)
        .map(|i| {
            let m = 100 + (((i * 7_919) % 10_000) as u128) * 2;
            RestingOrderExposure {
                instrument_id: InstrumentId(0),
                kind: InstrumentKind::Spot,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 50 + ((i % 7) as u128),
                mark_price_ticks: m,
                index_price_ticks: m,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 0,
                raw_loss_quanta: 0,
                res_excluded: false,
                res_quanta: 0,
            }
        })
        .collect();
    let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
    for o in &orders {
        *oracle
            .entry((o.mark_price_ticks, o.index_price_ticks))
            .or_insert(0) += 1;
    }
    let mut cache = IncrementalAccountCache::new(
        AccountId(9),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    cache.rebuild(&[], &orders, 1);
    let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
    cache.materialize_line_mark_heap(line_idx);
    validate_line_avl_state(&cache, line_idx, &oracle);
    assert_freshly_materialized_bf_only_neg1_or_0(&cache, cache.lines.posless_heap_root[line_idx]);
}

#[test]
fn issue175_r17_p02_presorted_rw55_sawtooth_ladder2048_and_dense_4x_span_parity() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let mk_ord = |mark: u128, idx: u128, qty: u64| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: qty,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: idx,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };
    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };

    // 1. rw55 random walk (+1 w.p. 0.55, -1 w.p. 0.45) most-recent-first (`ascents` <= limit).
    let rw55_orders: Vec<RestingOrderExposure> = {
        let mut m = 1_000_000_u128;
        (0..20_000_usize)
            .map(|i| {
                if splitmix(i as u64 ^ 0xA5A5_5A5A) % 100 < 55 {
                    m += 1;
                } else {
                    m -= 1;
                }
                mk_ord(m, m, 1 + (i as u64))
            })
            .collect()
    };

    // 2. Near-sorted ascending (`descents <= near_sorted_limit`) & near-sorted descending (`ascents <= near_sorted_limit`).
    let near_asc_orders: Vec<RestingOrderExposure> = (0..12_000_usize)
        .rev()
        .map(|i| {
            let m = if i % 4_000 == 0 {
                100
            } else {
                200 + (i as u128)
            };
            mk_ord(m, m, 1 + (i as u64))
        })
        .collect();
    let near_desc_orders: Vec<RestingOrderExposure> = (0..12_000_usize)
        .map(|i| {
            let m = if i % 4_000 == 0 {
                100
            } else {
                200 + (i as u128)
            };
            mk_ord(m, m, 1 + (i as u64))
        })
        .collect();

    // 3. Sawtooth (batches ascending).
    let sawtooth_orders: Vec<RestingOrderExposure> = (0..20_000_usize)
        .map(|i| {
            let batch = 10_usize;
            let b_idx = i / batch;
            let in_b = i % batch;
            let m = 100 + ((b_idx * 3 + in_b * 2_048) as u128);
            mk_ord(m, m, 1 + (i as u64))
        })
        .collect();

    // 4. Ladder2048 (2048 rounds x W levels).
    let ladder_orders: Vec<RestingOrderExposure> = (0..20_000_usize)
        .map(|i| {
            let rounds = 2_048_usize;
            let w = 20_000 / rounds + 1;
            let round = i / w;
            let level = i % w;
            let m = 100 + ((level * rounds + round) as u128);
            mk_ord(m, m, 1 + (i as u64))
        })
        .collect();

    // 5. Dense span == 4 * D (both `all_index_eq_mark` and constant `index`).
    let dense_4x_eq: Vec<RestingOrderExposure> = (0..12_000_usize)
        .map(|i| {
            let m = 100 + (((i * 7_919) % 12_000) as u128) * 4;
            mk_ord(m, m, 1)
        })
        .collect();
    let dense_4x_const_idx: Vec<RestingOrderExposure> = (0..12_000_usize)
        .map(|i| {
            let m = 100 + (((i * 7_919) % 12_000) as u128) * 4;
            mk_ord(m, 42, 1 + (i as u64))
        })
        .collect();

    for (label, orders) in [
        ("rw55", &rw55_orders),
        ("near_asc", &near_asc_orders),
        ("near_desc", &near_desc_orders),
        ("sawtooth", &sawtooth_orders),
        ("ladder2048", &ladder_orders),
        ("dense_4x_eq", &dense_4x_eq),
        ("dense_4x_const_idx", &dense_4x_const_idx),
    ] {
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for o in orders {
            *oracle
                .entry((o.mark_price_ticks, o.index_price_ticks))
                .or_insert(0) += 1;
        }
        let mut cache =
            IncrementalAccountCache::new(AccountId(11), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
        let top = *oracle.keys().next_back().unwrap();
        assert_eq!(cache.lines.posless_top_pair[line_idx], top, "{label}");
    }
}

#[test]
fn issue179_r18_04_dense_u128_max_no_overflow() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: index,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };

    for d in [10_000_usize, 20_000_usize] {
        for index_eq_mark in [true, false] {
            let mut orders: Vec<RestingOrderExposure> = (0..d)
                .map(|i| {
                    let k = ((i * 7_919) % d) as u128;
                    let m = u128::MAX - (d as u128) + k;
                    let idx = if index_eq_mark { m } else { 7 };
                    mk_ord(m, idx)
                })
                .collect();
            let top_ord = mk_ord(u128::MAX, if index_eq_mark { u128::MAX } else { 7 });
            orders.push(top_ord);

            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for o in &orders[..d] {
                *oracle
                    .entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }

            let mut cache =
                IncrementalAccountCache::new(AccountId(179), sem, ft, tiers.clone()).unwrap();
            cache.rebuild(&[], &orders, 1);
            cache.remove_order(&top_ord).unwrap();

            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );

            // 200 descending cancels: exact AVL & fresh rebuild parity.
            for step in 1..=200_u128 {
                let m = u128::MAX - step;
                let idx = if index_eq_mark { m } else { 7 };
                let rm = mk_ord(m, idx);
                cache.remove_order(&rm).unwrap();
                let cnt = oracle.get_mut(&(m, idx)).unwrap();
                *cnt -= 1;
                if *cnt == 0 {
                    oracle.remove(&(m, idx));
                }
            }
            validate_line_avl_state(&cache, line_idx, &oracle);
        }
    }
}

#[test]
fn issue180_r18_05_displaced_merge_and_teeth_fallbacks() {
    let _read_guard = unit_perf_read_guard();
    let make_arena_and_buf = |pairs: &[(u128, u128)]| -> (Vec<MarkPairNode>, Vec<u32>) {
        let arena = pairs
            .iter()
            .map(|&(mark, index)| MarkPairNode {
                mark,
                index,
                count: 1,
                line_idx_and_bf: 0,
                avl_left: EMPTY_NODE,
                avl_right: EMPTY_NODE,
                avl_parent: EMPTY_NODE,
                bucket_prev: EMPTY_NODE,
                bucket_next: EMPTY_NODE,
            })
            .collect();
        let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
        (arena, buf)
    };

    // 1. Streaming AVL builders (`link_2way_merge_into_avl` and `link_kway_merge_into_avl`)
    //    must produce the exact same node-by-node AVL tree shape & bf as `link_sorted_mark_pair_avl`
    //    across edge sizes n = 2..=65.
    for n in [2_usize, 3, 4, 5, 6, 7, 8, 15, 16, 17, 63, 64, 65] {
        let pairs_sorted: Vec<(u128, u128)> = (0..n)
            .map(|i| (100 + (i as u128), 100 + (i as u128)))
            .collect();
        let (mut ref_arena, ref_buf) = make_arena_and_buf(&pairs_sorted);
        let ref_root = IncrementalAccountCache::link_sorted_mark_pair_avl(
            &mut ref_arena,
            &ref_buf,
            0,
            n,
            EMPTY_NODE,
        );

        // 2-way merge: even then odd keys.
        let mut pairs_2way: Vec<(u128, u128)> = (0..n)
            .filter(|i| i % 2 == 0)
            .map(|i| (100 + (i as u128), 100 + (i as u128)))
            .collect();
        let split = pairs_2way.len();
        if split > 0 && split < n {
            pairs_2way.extend(
                (0..n)
                    .filter(|i| i % 2 == 1)
                    .map(|i| (100 + (i as u128), 100 + (i as u128))),
            );
            let (mut a2, b2) = make_arena_and_buf(&pairs_2way);
            let (r2, top2) = IncrementalAccountCache::link_2way_merge_into_avl(
                &mut a2,
                &b2,
                split,
                &mut StreamAvlBuilder::empty(),
            );
            assert_eq!(
                (a2[top2 as usize].mark, a2[top2 as usize].index),
                pairs_sorted[n - 1]
            );
            assert_eq!(a2[r2 as usize].mark, ref_arena[ref_root as usize].mark);
            let mut q_ref = vec![ref_root];
            let mut q_2 = vec![r2];
            while let (Some(nr), Some(n2)) = (q_ref.pop(), q_2.pop()) {
                assert_eq!(ref_arena[nr as usize].mark, a2[n2 as usize].mark, "n={n}");
                assert_eq!(ref_arena[nr as usize].bf(), a2[n2 as usize].bf(), "n={n}");
                assert_eq!(
                    ref_arena[nr as usize].avl_left != EMPTY_NODE,
                    a2[n2 as usize].avl_left != EMPTY_NODE
                );
                assert_eq!(
                    ref_arena[nr as usize].avl_right != EMPTY_NODE,
                    a2[n2 as usize].avl_right != EMPTY_NODE
                );
                if ref_arena[nr as usize].avl_left != EMPTY_NODE {
                    q_ref.push(ref_arena[nr as usize].avl_left);
                    q_2.push(a2[n2 as usize].avl_left);
                }
                if ref_arena[nr as usize].avl_right != EMPTY_NODE {
                    q_ref.push(ref_arena[nr as usize].avl_right);
                    q_2.push(a2[n2 as usize].avl_right);
                }
            }
        }

        // 3-way merge when n >= 3.
        if n >= 3 {
            let mut pairs_3way = Vec::with_capacity(n);
            let mut splits = [0_u32; 2];
            for rem in 0..3_usize {
                if rem > 0 {
                    splits[rem - 1] = pairs_3way.len() as u32;
                }
                for i in (rem..n).step_by(3) {
                    pairs_3way.push((100 + (i as u128), 100 + (i as u128)));
                }
            }
            let (mut a3, mut b3) = make_arena_and_buf(&pairs_3way);
            let (r3, top3) =
                IncrementalAccountCache::link_kway_merge_into_avl(&mut a3, &mut b3, &splits);
            assert_eq!(
                (a3[top3 as usize].mark, a3[top3 as usize].index),
                pairs_sorted[n - 1]
            );
            let mut q_ref = vec![ref_root];
            let mut q_3 = vec![r3];
            while let (Some(nr), Some(n3)) = (q_ref.pop(), q_3.pop()) {
                assert_eq!(
                    ref_arena[nr as usize].mark, a3[n3 as usize].mark,
                    "3way n={n}"
                );
                assert_eq!(
                    ref_arena[nr as usize].bf(),
                    a3[n3 as usize].bf(),
                    "3way n={n}"
                );
                if ref_arena[nr as usize].avl_left != EMPTY_NODE {
                    q_ref.push(ref_arena[nr as usize].avl_left);
                    q_3.push(a3[n3 as usize].avl_left);
                }
                if ref_arena[nr as usize].avl_right != EMPTY_NODE {
                    q_ref.push(ref_arena[nr as usize].avl_right);
                    q_3.push(a3[n3 as usize].avl_right);
                }
            }
        }
    }

    // 2. End-to-end materialize_line_mark_heap parity + bf ∈ {-1, 0} on all #183 shapes:
    //    near_asc_tail, blocks2, teeth2, teeth3, teeth16, teeth33, teeth65,
    //    lowtail64 (random & reversed), lowtail65 (random & reversed),
    //    highhead64 (random & reversed), highhead65 (random & reversed), and rw55.
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let mk_ord = |mark: u128, qty: u64| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: qty,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };
    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let d_n = 20_000_usize;
    let mut cases: Vec<(String, Vec<RestingOrderExposure>)> = Vec::new();

    // rw55
    let rw55_orders: Vec<RestingOrderExposure> = {
        let mut m = 1_000_000_u128;
        (0..d_n)
            .map(|i| {
                if splitmix(i as u64 ^ 0xA5A5_5A5A) % 100 < 55 {
                    m += 1;
                } else {
                    m -= 1;
                }
                mk_ord(m, 1 + (i as u64))
            })
            .collect()
    };
    cases.push(("rw55".into(), rw55_orders));

    // near_asc_tail
    let mut near_asc_tail: Vec<RestingOrderExposure> =
        (0..d_n - 1).map(|i| mk_ord(100 + (i as u128), 1)).collect();
    near_asc_tail.push(mk_ord(50, 1));
    cases.push(("near_asc_tail".into(), near_asc_tail));

    // blocks2 (two non-overlapping sorted blocks)
    let mut blocks2: Vec<RestingOrderExposure> = (0..d_n / 2)
        .map(|i| mk_ord(100_000 + (i as u128), 1))
        .collect();
    blocks2.extend((0..d_n / 2).map(|i| mk_ord(100 + (i as u128), 1)));
    cases.push(("blocks2".into(), blocks2));

    // blocks8 (8 permuted disjoint blocks)
    let mut blocks8: Vec<RestingOrderExposure> = Vec::with_capacity(d_n);
    let per_blk = d_n / 8;
    for blk in (0..8_usize).rev() {
        let base = 100 + (blk as u128) * 10_000;
        for i in 0..per_blk {
            blocks8.push(mk_ord(base + (i as u128), 1));
        }
    }
    cases.push(("blocks8".into(), blocks8));

    // teeth 2, 3, 4, 8, 16, 33, 65
    for &t_runs in &[2_usize, 3, 4, 8, 16, 33, 65] {
        let per_run = d_n / t_runs;
        let mut orders = Vec::with_capacity(per_run * t_runs);
        for r in 0..t_runs {
            for lvl in 0..per_run {
                let m = 100 + ((lvl * t_runs + r) as u128);
                orders.push(mk_ord(m, 1 + (orders.len() as u64)));
            }
        }
        cases.push((format!("teeth_t{t_runs}"), orders));
    }

    // long16short48: 16 interleaved long runs + 48 overlapping short runs of 64 keys.
    let mut long16short48: Vec<RestingOrderExposure> = Vec::with_capacity(d_n);
    let short_runs = 48_usize;
    let short_len = 64_usize;
    let long_total = d_n - short_runs * short_len;
    let long_per = long_total / 16;
    for r in 0..16_usize {
        for lvl in 0..long_per {
            let m = 100 + ((lvl * 16 + r) as u128) * 2;
            long16short48.push(mk_ord(m, 1 + (long16short48.len() as u64)));
        }
    }
    for s_run in 0..short_runs {
        for j in 0..short_len {
            let m = 100 + ((j * short_runs + s_run) as u128) * 2 + 1;
            long16short48.push(mk_ord(m, 1 + (long16short48.len() as u64)));
        }
    }
    cases.push(("long16short48".into(), long16short48));

    // lowtail64 & lowtail65 (random & reversed)
    for &k_tail in &[64_usize, 65] {
        let mut tail_vals: Vec<u128> = (1..=k_tail as u128).collect();
        let mut rev_orders: Vec<RestingOrderExposure> = (0..d_n - k_tail)
            .map(|i| mk_ord(1_000 + (i as u128), 1))
            .collect();
        for &v in tail_vals.iter().rev() {
            rev_orders.push(mk_ord(v, 1));
        }
        cases.push((format!("lowtail{k_tail}_reversed"), rev_orders));

        for i in (1..k_tail).rev() {
            let j = (splitmix(i as u64 ^ 0xCAFE) as usize) % (i + 1);
            tail_vals.swap(i, j);
        }
        let mut rand_orders: Vec<RestingOrderExposure> = (0..d_n - k_tail)
            .map(|i| mk_ord(1_000 + (i as u128), 1))
            .collect();
        for v in tail_vals {
            rand_orders.push(mk_ord(v, 1));
        }
        cases.push((format!("lowtail{k_tail}_random"), rand_orders));
    }

    // highhead64 & highhead65 (random & reversed)
    for &k_head in &[64_usize, 65] {
        let mut head_vals: Vec<u128> = (0..k_head).map(|i| 1_000_000 + (i as u128)).collect();
        let mut rev_orders: Vec<RestingOrderExposure> =
            head_vals.iter().rev().map(|&v| mk_ord(v, 1)).collect();
        rev_orders.extend((0..d_n - k_head).map(|i| mk_ord(100 + (i as u128), 1)));
        cases.push((format!("highhead{k_head}_reversed"), rev_orders));

        for i in (1..k_head).rev() {
            let j = (splitmix(i as u64 ^ 0xBEEF) as usize) % (i + 1);
            head_vals.swap(i, j);
        }
        let mut rand_orders: Vec<RestingOrderExposure> =
            head_vals.into_iter().map(|v| mk_ord(v, 1)).collect();
        rand_orders.extend((0..d_n - k_head).map(|i| mk_ord(100 + (i as u128), 1)));
        cases.push((format!("highhead{k_head}_random"), rand_orders));
    }

    for (label, orders) in &cases {
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for o in orders {
            *oracle
                .entry((o.mark_price_ticks, o.index_price_ticks))
                .or_insert(0) += 1;
        }
        let mut cache =
            IncrementalAccountCache::new(AccountId(180), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
        let top = *oracle.keys().next_back().unwrap();
        assert_eq!(cache.lines.posless_top_pair[line_idx], top, "{label}");
        match &**label {
            "blocks2" => {
                assert_eq!(
                    cache.materialize_scratch.rotate_fast_path_hits, 1,
                    "R20-07: blocks2 must hit rotate_left fast path"
                );
                assert_eq!(cache.materialize_scratch.disjoint_runs_fast_path_hits, 0);
            }
            "blocks8" => {
                assert_eq!(cache.materialize_scratch.rotate_fast_path_hits, 0);
                assert_eq!(
                    cache.materialize_scratch.disjoint_runs_fast_path_hits, 1,
                    "R20-04/R20-07: blocks8 must hit disjoint_runs fast path"
                );
            }
            "teeth_t2" => {
                assert_eq!(
                    cache.materialize_scratch.rotate_fast_path_hits, 0,
                    "{label} must not hit rotate fast path"
                );
                assert_eq!(
                    cache.materialize_scratch.disjoint_runs_fast_path_hits, 0,
                    "{label} must not hit disjoint_runs fast path"
                );
                assert_eq!(cache.materialize_scratch.kway_merge_hits, 0);
                assert_eq!(cache.materialize_scratch.kway_merge_aborts, 0);
            }
            "teeth_t4" => {
                assert_eq!(cache.materialize_scratch.rotate_fast_path_hits, 0);
                assert_eq!(cache.materialize_scratch.disjoint_runs_fast_path_hits, 0);
                assert_eq!(
                    cache.materialize_scratch.kway_merge_hits, 1,
                    "teeth_t4 must complete via k-way merge"
                );
                assert_eq!(cache.materialize_scratch.kway_merge_aborts, 0);
            }
            "teeth_t8" | "teeth_t16" | "long16short48" => {
                assert_eq!(
                    cache.materialize_scratch.rotate_fast_path_hits, 0,
                    "{label} must not hit rotate fast path"
                );
                assert_eq!(
                    cache.materialize_scratch.disjoint_runs_fast_path_hits, 0,
                    "{label} must not hit disjoint_runs fast path"
                );
                assert_eq!(
                    cache.materialize_scratch.kway_merge_hits, 0,
                    "{label} must abort k-way merge"
                );
                assert_eq!(
                    cache.materialize_scratch.kway_merge_aborts, 1,
                    "{label} must record 1 k-way merge abort"
                );
            }
            _ => {}
        }
    }
}

#[test]
fn issue184_r19_07_wide_u128_leaf_and_250k_parity() {
    let make_arena_and_buf = |pairs: &[(u128, u128)]| -> (Vec<MarkPairNode>, Vec<u32>) {
        let arena = pairs
            .iter()
            .map(|&(mark, index)| MarkPairNode {
                mark,
                index,
                count: 1,
                line_idx_and_bf: 0,
                avl_left: EMPTY_NODE,
                avl_right: EMPTY_NODE,
                avl_parent: EMPTY_NODE,
                bucket_prev: EMPTY_NODE,
                bucket_next: EMPTY_NODE,
            })
            .collect();
        let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
        (arena, buf)
    };
    let assert_sorted = |label: &str, arena: &[MarkPairNode], buf: &[u32]| {
        let mut seen = vec![false; buf.len()];
        for &idx in buf {
            assert!(!seen[idx as usize], "{label}: duplicate idx {idx}");
            seen[idx as usize] = true;
        }
        for w in buf.windows(2) {
            let a = &arena[w[0] as usize];
            let b = &arena[w[1] as usize];
            assert!(
                (a.mark, a.index) <= (b.mark, b.index),
                "{label}: out of order ({}, {}) > ({}, {})",
                a.mark,
                a.index,
                b.mark,
                b.index
            );
        }
    };

    // 1. Direct `sort_leaf_u64` on wide u128 spans (> u64::MAX) including top-64-bit ties.
    for &n in &[500_usize, 4_096, 8_192] {
        let wide_eq: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xA1B2_C3D4)
                        & ((1_u64 << 36) - 1),
                );
                let m = (1_u128 << 100) + (hi << 64) + ((i as u128) & 0xFF);
                (m, m)
            })
            .collect();
        let (arena, mut buf) = make_arena_and_buf(&wide_eq);
        let mut leaf = Vec::new();
        let mm = wide_eq.iter().map(|p| p.0).min().unwrap();
        let xm = wide_eq.iter().map(|p| p.0).max().unwrap();
        IncrementalAccountCache::sort_leaf_u64(&arena, &mut buf, &mut leaf, mm, xm, mm, xm, true);
        assert_sorted(&format!("wide_eq_{n}"), &arena, &buf);

        // Top-64-bit ties with varying low 64 bits and varying index.
        let wide_ties: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let hi = u128::from((i % 16) as u64);
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(i as u64));
                let m = (hi << 90) + lo;
                let idx = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x5555,
                ));
                (m, idx)
            })
            .collect();
        let (arena_t, mut buf_t) = make_arena_and_buf(&wide_ties);
        let mm_t = wide_ties.iter().map(|p| p.0).min().unwrap();
        let xm_t = wide_ties.iter().map(|p| p.0).max().unwrap();
        let mi_t = wide_ties.iter().map(|p| p.1).min().unwrap();
        let xi_t = wide_ties.iter().map(|p| p.1).max().unwrap();
        IncrementalAccountCache::sort_leaf_u64(
            &arena_t, &mut buf_t, &mut leaf, mm_t, xm_t, mi_t, xi_t, false,
        );
        assert_sorted(&format!("wide_ties_{n}"), &arena_t, &buf_t);

        // Equal mark (`mark_span == 0`), `idx_span > u64::MAX` with top-64-bit ties.
        let idx_wide: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let hi = u128::from((i % 8) as u64);
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x7777,
                ));
                (42_u128, (hi << 96) + lo)
            })
            .collect();
        let (arena_i, mut buf_i) = make_arena_and_buf(&idx_wide);
        let mi_i = idx_wide.iter().map(|p| p.1).min().unwrap();
        let xi_i = idx_wide.iter().map(|p| p.1).max().unwrap();
        IncrementalAccountCache::sort_leaf_u64(
            &arena_i, &mut buf_i, &mut leaf, 42, 42, mi_i, xi_i, false,
        );
        assert_sorted(&format!("idx_wide_{n}"), &arena_i, &buf_i);
    }

    // 2. 250,000 random 100-bit `wide_u128` (`x == m`, shuffled): exact parity vs indirect sort,
    //    plus release timing proving `sample_sort_mark_pairs` beats `sort_small_mark_pairs_slice`.
    let n_wide = 250_000_usize;
    let wide_250k: Vec<(u128, u128)> = (0..n_wide)
        .map(|i| {
            let hi = u128::from(
                IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                    & ((1_u64 << 36) - 1),
            );
            let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                (i as u64) ^ 0x3333_4444,
            ));
            let m = 1_000 + ((hi << 64) | lo);
            (m, m)
        })
        .collect();
    let (mut arena_ss, mut buf_ss) = make_arena_and_buf(&wide_250k);
    let init_buf = buf_ss.clone();
    let mm = wide_250k.iter().map(|p| p.0).min().unwrap();
    let xm = wide_250k.iter().map(|p| p.0).max().unwrap();
    let mut scratch = MaterializeSortScratch::default();
    IncrementalAccountCache::sample_sort_mark_pairs(
        &mut arena_ss,
        &mut buf_ss,
        &mut scratch,
        mm,
        xm,
        mm,
        xm,
        true,
    );
    let mut buf_ind = init_buf.clone();
    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_ss, &mut buf_ind);
    assert_eq!(buf_ss, buf_ind, "250k wide_u128 parity mismatch");

    #[cfg(not(debug_assertions))]
    {
        let _unit_perf_guard = unit_perf_write_guard();
        let mut ss_min = u128::MAX;
        let mut ind_min = u128::MAX;
        for _ in 0..5_usize {
            buf_ss.copy_from_slice(&init_buf);
            let t0 = std::time::Instant::now();
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena_ss,
                &mut buf_ss,
                &mut scratch,
                mm,
                xm,
                mm,
                xm,
                true,
            );
            ss_min = ss_min.min(t0.elapsed().as_nanos());

            buf_ind.copy_from_slice(&init_buf);
            let t1 = std::time::Instant::now();
            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_ss, &mut buf_ind);
            ind_min = ind_min.min(t1.elapsed().as_nanos());
        }
        drop(_unit_perf_guard);
        assert!(
            ss_min < ind_min,
            "R19-07 wide_u128 250k: sample_sort ({ss_min} ns) must beat indirect_sort ({ind_min} ns)"
        );

        // R20-08: 1,000,000 random 100-bit `wide_u128` (`x == m`, shuffled): `ss_min < 0.95 * ind_min`.
        let n_wide_1m = 1_000_000_usize;
        let wide_1m: Vec<(u128, u128)> = (0..n_wide_1m)
            .map(|i| {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x2222_3333)
                        & ((1_u64 << 36) - 1),
                );
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x4444_5555,
                ));
                let m = 1_000 + ((hi << 64) | lo);
                (m, m)
            })
            .collect();
        let (mut arena_1m, mut buf_1m_ss) = make_arena_and_buf(&wide_1m);
        let init_1m = buf_1m_ss.clone();
        let mm_1m = wide_1m.iter().map(|p| p.0).min().unwrap();
        let xm_1m = wide_1m.iter().map(|p| p.0).max().unwrap();
        let mut buf_1m_ind = init_1m.clone();
        let mut ss_1m_min = u128::MAX;
        let mut ind_1m_min = u128::MAX;
        let _unit_perf_guard = unit_perf_write_guard();
        for _ in 0..3_usize {
            buf_1m_ss.copy_from_slice(&init_1m);
            let t0 = std::time::Instant::now();
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena_1m,
                &mut buf_1m_ss,
                &mut scratch,
                mm_1m,
                xm_1m,
                mm_1m,
                xm_1m,
                true,
            );
            ss_1m_min = ss_1m_min.min(t0.elapsed().as_nanos());

            buf_1m_ind.copy_from_slice(&init_1m);
            let t1 = std::time::Instant::now();
            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena_1m, &mut buf_1m_ind);
            ind_1m_min = ind_1m_min.min(t1.elapsed().as_nanos());
        }
        drop(_unit_perf_guard);
        assert_eq!(buf_1m_ss, buf_1m_ind, "1M wide_u128 parity mismatch");
        assert!(
            ss_1m_min.saturating_mul(100) < ind_1m_min.saturating_mul(95),
            "R20-08 wide_u128 1M: sample_sort ({ss_1m_min} ns) must beat 0.95x indirect_sort ({ind_1m_min} ns)"
        );
    }
}

#[test]
fn issue181_n18_p03_target_buckets_boundary_wide_u128_parity() {
    let _read_guard = unit_perf_read_guard();
    // R20-02/R21-01: uniform 2,048-key bucket ramp across all spans (top-40-bit leaf radix
    // + recursive tie-break handles > 40-bit buckets without shrinking bucket sizes).
    for &(n, expected_u64, expected_wide) in &[
        (8_193_usize, 2_usize, 2_usize),
        (12_288, 2, 2),
        (12_289, 4, 4),
        (16_384, 4, 4),
        (16_385, 16, 16),
        (32_768, 16, 16),
        (32_769, 24, 24),
        (65_536, 32, 32),
        (65_537, 40, 40),
        (131_072, 64, 64),
        (131_073, 72, 72),
        (262_144, 128, 128),
        (262_145, 136, 136),
    ] {
        assert_eq!(
            IncrementalAccountCache::sample_sort_target_buckets(n, 1_u128 << 40, 1_u128 << 40),
            expected_u64,
            "u64-radix bucket count mismatch at n={n}"
        );
        assert_eq!(
            IncrementalAccountCache::sample_sort_target_buckets(n, 0, 1_u128 << 40),
            expected_u64,
            "idx-only u64-radix bucket count mismatch at n={n}"
        );
        assert_eq!(
            IncrementalAccountCache::sample_sort_target_buckets(n, 1_u128 << 100, 1_u128 << 100),
            expected_wide,
            "wide u128 bucket count mismatch at n={n}"
        );
    }

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let den = 1_000_000_000_000_000_000_000_000_000_000_000_u128;
    let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: index,
        lot_size: 1,
        contract_num: 1,
        contract_den: den,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };

    for &d in &[
        8_192_usize,
        8_193,
        16_384,
        16_385,
        32_768,
        32_769,
        65_536,
        65_537,
    ] {
        let orders: Vec<RestingOrderExposure> = (0..d)
            .map(|i| {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                        & ((1_u64 << 36) - 1),
                );
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x3333_4444,
                ));
                let m = 1_000 + ((hi << 64) | lo);
                mk_ord(m, m ^ 0xDEAD_BEEF)
            })
            .collect();

        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for o in &orders {
            *oracle
                .entry((o.mark_price_ticks, o.index_price_ticks))
                .or_insert(0) += 1;
        }
        let mut cache =
            IncrementalAccountCache::new(AccountId(181), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(d + 8);
        cache.rebuild(&[], &orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
    }
}

fn sort_test_make_arena_and_buf(pairs: &[(u128, u128)]) -> (Vec<MarkPairNode>, Vec<u32>) {
    let arena = pairs
        .iter()
        .map(|&(mark, index)| MarkPairNode {
            mark,
            index,
            count: 1,
            line_idx_and_bf: 0,
            avl_left: EMPTY_NODE,
            avl_right: EMPTY_NODE,
            avl_parent: EMPTY_NODE,
            bucket_prev: EMPTY_NODE,
            bucket_next: EMPTY_NODE,
        })
        .collect();
    let buf = (0..u32::try_from(pairs.len()).unwrap()).collect();
    (arena, buf)
}

fn sort_test_gen_shape(shape: &str, n: usize) -> Vec<(u128, u128)> {
    (0..n)
        .map(|i| match shape {
            "u40" => {
                let m = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64(i as u64) & ((1_u64 << 40) - 1),
                    );
                (m, m)
            }
            "u44" => {
                let m = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64(i as u64) & ((1_u64 << 44) - 1),
                    );
                (m, m)
            }
            "u46" => {
                let m = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64(i as u64) & ((1_u64 << 46) - 1),
                    );
                (m, m)
            }
            "u48" => {
                let m = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64(i as u64) & ((1_u64 << 48) - 1),
                    );
                (m, m)
            }
            "u128wide" => {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1111_2222)
                        & ((1_u64 << 36) - 1),
                );
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0x3333_4444,
                ));
                let m = 1_000 + ((hi << 64) | lo);
                (m, m)
            }
            "clustered_top40" => {
                let cluster = u128::from((i as u64) & 3);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x7777_8888)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 80) + lo;
                (m, m)
            }
            "clustered_idx64" => {
                let m = 100 + u128::from((i as u64) & 3);
                let x = 1_000
                    + u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x9999_AAAA,
                    ));
                (m, x)
            }
            "clustered_idx40" => {
                let m = 100 + u128::from((i as u64) & 3);
                let x = 1_000
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x9999_AAAA)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
            "clu48" => {
                let cluster = u128::from((i as u64) & 3);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 44) + lo;
                (m, m)
            }
            "clu48_shl8" => {
                let cluster = u128::from((i as u64) & 3);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                        & ((1_u64 << 32) - 1),
                );
                let m = 1_000 + (cluster << 44) + (lo << 8);
                (m, m)
            }
            "clu65" => {
                let cluster = u128::from((i as u64) & 3);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_2222)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 63) + lo;
                (m, m)
            }
            "pairg65" => {
                let cluster = u128::from((i as u64) & 3);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_3333)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 63) + lo;
                let x = 1_000
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_4444)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
            "clu48p" => {
                let cluster = u128::from((i as u64) / 65);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_1111)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 44) + lo;
                (m, m)
            }
            "clu65p" => {
                let cluster = u128::from((i as u64) / 65);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_2222)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 90) + lo;
                (m, m)
            }
            "pairg65p" => {
                let cluster = u128::from((i as u64) / 65);
                let lo = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_3333)
                        & ((1_u64 << 40) - 1),
                );
                let m = 1_000 + (cluster << 90) + lo;
                let x = 1_000
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_4444)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
            "pair64w" => {
                let c = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xABCD_1234) & 63,
                );
                let m = 100 + (c << 94) + 7 * c;
                let x = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
            "outl20" => {
                if i + 1 == n {
                    let m = 100 + (1_u128 << 100);
                    (m, m)
                } else {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_2020)
                                & ((1_u64 << 20) - 1),
                        );
                    (m, m)
                }
            }
            "outl30" => {
                if i + 1 == n {
                    let m = 100 + (1_u128 << 100);
                    (m, m)
                } else {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_3030)
                                & ((1_u64 << 30) - 1),
                        );
                    (m, m)
                }
            }
            "outlier" => {
                if i + 1 == n {
                    let m = 100 + (1_u128 << 100);
                    (m, m)
                } else {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_5555)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, m)
                }
            }
            "outlier60" => {
                if i + 1 == n {
                    let m = 100 + (1_u128 << 60);
                    (m, m)
                } else {
                    let m = 100
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_6666)
                                & ((1_u64 << 40) - 1),
                        );
                    (m, m)
                }
            }
            "pair65" => {
                let m = 100 + u128::from((i as u64) & 63);
                let x = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_BBBB)
                            & ((1_u64 << 59) - 1),
                    );
                (m, x)
            }
            "m1e6_u24" => {
                let q = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0024)
                        & ((1_u64 << 24) - 1),
                );
                let m = 100 + q * 1_000_000;
                (m, m)
            }
            "m1e6_u22" => {
                let q = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0022)
                        & ((1_u64 << 22) - 1),
                );
                let m = 100 + q * 1_000_000;
                (m, m)
            }
            "rf_5pass" => {
                let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xAF00_0005);
                let m = 100 + u128::from((h & 31).wrapping_mul(0x0001_0101_0101_u64));
                (m, m)
            }
            "rf_hit" => {
                let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xAF00_0001);
                let lo = u128::from(h & 31);
                let hi = u128::from((h >> 8) & ((1_u64 << 24) - 1));
                let m = 1_000 + (hi << 8) + lo;
                (m, m)
            }
            "scl_hit" => {
                let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5C10_0001);
                let lo = u128::from(h % 80);
                let clu = u128::from((h >> 8) & 3);
                let m = 1_000 + (clu << 16) + lo;
                (m, m)
            }
            "cc_reject" => {
                let h = IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCC00_0001);
                let lo = u128::from(h % 160);
                let clu = u128::from((h >> 8) & 3);
                let m = 1_000 + (clu << 16) + lo;
                (m, m)
            }
            "pair_skew30" => {
                let m = if (i & 1) == 0 {
                    100_u128
                } else {
                    100 + u128::from(
                        1 + (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_1111)
                            % 29),
                    ) * 1_000_000
                };
                let x = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
            _ => {
                // pair64: 64 distinct marks x 40-bit index
                let m = 100 + u128::from((i as u64) & 63);
                let x = 100
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x5555_AAAA)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            }
        })
        .collect()
}

fn sort_test_run_sample_sort(pairs: &[(u128, u128)]) -> SampleSortTestStats {
    let (mut arena, mut buf) = sort_test_make_arena_and_buf(pairs);
    let init_buf = buf.clone();
    let mm = pairs.iter().map(|p| p.0).min().unwrap();
    let xm = pairs.iter().map(|p| p.0).max().unwrap();
    let mi = pairs.iter().map(|p| p.1).min().unwrap();
    let xi = pairs.iter().map(|p| p.1).max().unwrap();
    let all_eq = pairs.iter().all(|&(m, i)| m == i);
    let mut scratch = MaterializeSortScratch::default();
    scratch.ensure_full_reserved();
    let stats = IncrementalAccountCache::sample_sort_mark_pairs_with_stats(
        &mut arena,
        &mut buf,
        &mut scratch,
        mm,
        xm,
        mi,
        xi,
        all_eq,
    );
    let mut expected = init_buf;
    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut expected);
    let actual_keys: Vec<(u128, u128)> = buf
        .iter()
        .map(|&idx| {
            let node = &arena[idx as usize];
            (node.mark, node.index)
        })
        .collect();
    let expected_keys: Vec<(u128, u128)> = expected
        .iter()
        .map(|&idx| {
            let node = &arena[idx as usize];
            (node.mark, node.index)
        })
        .collect();
    assert_eq!(actual_keys, expected_keys, "sample_sort parity mismatch");
    buf.sort_unstable();
    expected.sort_unstable();
    assert_eq!(buf, expected, "sample_sort permutation mismatch");
    stats
}

#[test]
fn issue181_r21_structural_pins_and_feature_counters() {
    let _read_guard = unit_perf_read_guard();
    let gen_shape = sort_test_gen_shape;
    let run_sample_sort = sort_test_run_sample_sort;

    // 1. Pin medium 3-way leaf on narrow-span 8,193..=12,288, multibucket on wide-span 8,193..=12,288,
    // and first_pass_buckets at n = 8,193 / 12,289 / 100,000.
    for &(shape, n) in &[
        ("u40", 8_193_usize),
        ("u48", 8_193),
        ("clu48", 8_193),
        ("u40", 12_288),
        ("clu48", 12_288),
    ] {
        let pairs = gen_shape(shape, n);
        let stats = run_sample_sort(&pairs);
        assert!(
            stats.medium_3way_leaf_hits > 0,
            "R24-04 (#210) {shape} n={n} must hit medium_3way_leaf"
        );
        assert_eq!(
            stats.guard_triggers, 0,
            "R24-04 (#210) {shape} n={n} triggered guard path"
        );
    }
    for &(shape, n) in &[
        ("u128wide", 8_193_usize),
        ("pair64w", 8_193),
        ("u128wide", 12_288),
        ("pair64w", 12_288),
    ] {
        let pairs = gen_shape(shape, n);
        let stats = run_sample_sort(&pairs);
        assert_eq!(
            stats.medium_3way_leaf_hits, 0,
            "R27-03 {shape} n={n} wide-span must bypass medium_3way_leaf"
        );
        assert!(
            stats.first_pass_buckets > 0,
            "R27-03 {shape} n={n} wide-span must enter multibucket"
        );
        assert_eq!(
            stats.guard_triggers, 0,
            "R27-03 {shape} n={n} triggered guard path"
        );
    }
    for &n in &[8_193_usize, 10_000, 12_288] {
        let mark64_var_idx: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let m = 100
                    + u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x6400_1111,
                    ));
                let x = 1_000
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x6400_2222)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            })
            .collect();
        let stats = run_sample_sort(&mark64_var_idx);
        assert!(
            stats.medium_3way_leaf_hits > 0,
            "R27-03 mark64_var_idx n={n} must hit medium_3way_leaf"
        );
        assert_eq!(stats.guard_triggers, 0);

        // Deterministic varying-index tie-break fixtures for `sort_medium_3way_single_mark`
        // (both 40-bit and >64-bit `idx_span`, descending and shuffled indices), with `mark_span`
        // in `2^63..=u64::MAX`, equal-mark group sizes `2`, `3..=512`, `>512`, and ties
        // straddling the `m0` / `m1` chunk boundary.
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let mark_big = 100_u128;
        let mark_high = 100_u128 + ((1_u128 << 63) | 0x1234_5678_9abc_def0);
        let mark_med = 100_u128 + 0x1000;
        let mark_pair2 = 100_u128 + 0x2000;
        for &(wide_idx, shuffled) in &[(false, false), (false, true), (true, false), (true, true)] {
            let tie_pairs: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let m = if i < 2 {
                        mark_high
                    } else if i < 602 {
                        mark_big
                    } else if i < 642 {
                        mark_med
                    } else if i >= m0 && i < m0 + 600 {
                        mark_big
                    } else if i >= m0 + 600 && i < m0 + 624 {
                        mark_med
                    } else if i >= m0 + 624 && i < m0 + 626 {
                        mark_pair2
                    } else {
                        let h = IncrementalAccountCache::sample_sort_mix64(
                            ((i % 250) as u64) ^ 0x6400_3333,
                        );
                        100 + ((u128::from(h & ((1_u64 << 61) - 1)) + 0x1000) << 2)
                    };
                    let raw = if shuffled {
                        u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x6400_5555)
                                & ((1_u64 << 40) - 1),
                        )
                    } else {
                        u128::from(((n * 2) - i * 2 + usize::from(i >= m0)) as u64)
                    };
                    let x = if wide_idx {
                        let lo = if shuffled {
                            u128::from(
                                IncrementalAccountCache::sample_sort_mix64(
                                    (i as u64) ^ 0x6400_7777,
                                ) & 0xffff,
                            )
                        } else {
                            u128::from((n - i) as u64)
                        };
                        1_000 + (raw << 70) + lo
                    } else {
                        1_000 + raw
                    };
                    (m, x)
                })
                .collect();
            let stats = run_sample_sort(&tie_pairs);
            assert!(
                stats.medium_3way_leaf_hits > 0,
                "R27-03 tiebreak (wide_idx={wide_idx}, shuffled={shuffled}) n={n} must hit medium_3way_leaf"
            );
            assert_eq!(stats.guard_triggers, 0);
        }
    }
    for &(shape, n, expected_buckets) in &[
        ("u40", 12_289_usize, 4_usize),
        ("u48", 12_289, 4),
        ("u128wide", 12_289, 4),
        ("pair64w", 100_000, 56),
        ("pair64", 8_193, 64),
        ("pair64", 12_289, 64),
        ("pair64", 100_000, 64),
        ("pair65", 8_193, 64),
        ("pair65", 12_289, 64),
        ("pair65", 100_000, 64),
    ] {
        let pairs = gen_shape(shape, n);
        let stats = run_sample_sort(&pairs);
        assert_eq!(
            stats.first_pass_buckets, expected_buckets,
            "first_pass_buckets mismatch for {shape} n={n}"
        );
        assert_eq!(
            stats.guard_triggers, 0,
            "guard_triggers mismatch for {shape} n={n}"
        );
        if shape == "pair64w" {
            assert!(
                stats.eytzinger_u128_pair_hits > 0,
                "R23-07 pair64w n={n} must hit eytzinger_u128_pair"
            );
        }
    }
    for shape in ["clustered_top40", "clustered_idx64", "clustered_idx40"] {
        for &n in &[8_192_usize, 40_000] {
            let pairs = gen_shape(shape, n);
            let stats = run_sample_sort(&pairs);
            if shape == "clustered_idx64" && n == 8_192 {
                assert!(
                    stats.tie_break_index_u64_hits > 0,
                    "R23-07 clustered_idx64 n=8192 must hit tie_break_index_u64"
                );
            }
            if n == 40_000 {
                match shape {
                    "clustered_top40" => assert!(
                        stats.tie_break_full_u64_hits > 0,
                        "R23-07 clustered_top40 n=40000 must hit tie_break_full_u64"
                    ),
                    "clustered_idx64" => {
                        assert_eq!(
                            stats.first_pass_buckets, 4,
                            "R24-04 clustered_idx64 n=40000 must hit 4-bucket dense_shift_pass"
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    {
        let wide_mark_idx64: Vec<(u128, u128)> = (0..40_000_usize)
            .map(|i| {
                let m = 100 + u128::from((i as u64) & 3) * 100;
                let x = 1_000
                    + u128::from(IncrementalAccountCache::sample_sort_mix64(
                        (i as u64) ^ 0x9999_AAAA,
                    ));
                (m, x)
            })
            .collect();
        let stats = run_sample_sort(&wide_mark_idx64);
        assert!(
            stats.tie_break_index_u64_hits > 0,
            "R23-07 wide_mark_idx64 n=40000 must hit tie_break_index_u64"
        );
    }
    // #226: outlier key sets (outl20, outl30, outlier) at 8,193..=12,288 exact sortedness,
    // and dense teeth16/32/64 at d = 10,000 route via sample_sort_dense_shift_pass.
    for shape in ["outl20", "outl30", "outlier"] {
        for &n in &[8_193_usize, 10_000, 12_288] {
            let pairs = gen_shape(shape, n);
            let stats = run_sample_sort(&pairs);
            assert_eq!(
                stats.guard_triggers, 0,
                "#226 {shape} n={n} triggered guard path"
            );
        }
    }
    // #226 edge parity: bottom outlier, two-sided outliers, and varying index with outlier.
    for &n in &[8_193_usize, 10_000, 12_288] {
        let bottom_outl: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let m = if i == 0 {
                    1_u128
                } else {
                    (1_u128 << 100)
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xB077)
                                & ((1_u64 << 30) - 1),
                        )
                };
                (m, m)
            })
            .collect();
        let st_bot = run_sample_sort(&bottom_outl);
        assert_eq!(st_bot.guard_triggers, 0);

        let two_sided: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let m = if i == 0 {
                    1_u128
                } else if i + 1 == n {
                    1_u128 << 101
                } else {
                    (1_u128 << 60)
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x7705)
                                & ((1_u64 << 30) - 1),
                        )
                };
                (m, m)
            })
            .collect();
        let st_two = run_sample_sort(&two_sided);
        assert_eq!(st_two.guard_triggers, 0);

        let var_idx_outl: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let m = if i + 1 == n {
                    100 + (1_u128 << 100)
                } else {
                    100 + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x41D7)
                            & ((1_u64 << 20) - 1),
                    )
                };
                let x = 1_000
                    + u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x9999)
                            & ((1_u64 << 40) - 1),
                    );
                (m, x)
            })
            .collect();
        let st_var = run_sample_sort(&var_idx_outl);
        assert_eq!(st_var.guard_triggers, 0);
    }
    for t in [16_usize, 32, 64] {
        let n = 10_000_usize;
        let per = n / t;
        let mut teeth = Vec::with_capacity(n);
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (lvl * t + r) as u128;
                teeth.push((m, m));
            }
        }
        for i in (per * t)..n {
            let m = 100 + (i as u128);
            teeth.push((m, m));
        }
        let stats = run_sample_sort(&teeth);
        assert!(
            stats.first_pass_buckets > 0,
            "#226 dense teeth{t} d={n} must hit sample_sort_dense_shift_pass"
        );
        assert_eq!(
            stats.medium_3way_leaf_hits, 0,
            "#226 dense teeth{t} d={n} must skip sort_medium_3way_leaf"
        );
        assert_eq!(
            stats.guard_triggers, 0,
            "#226 dense teeth{t} d={n} triggered guard path"
        );
    }
    // #231 (R25-10): dense teethc64c2 (clustered 64 runs x 2 cycles, both eq-index and varying
    // index) at 9,000..=12,288 must also bypass sort_medium_3way_leaf cleanly.
    for index_varies in [false, true] {
        for &n in &[9_000_usize, 10_000, 12_288] {
            let t = 64_usize;
            let per = n / t;
            let mut teeth_c2 = Vec::with_capacity(n);
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + ((lvl * t + r) / 2) as u128;
                    let x = if index_varies {
                        1_000 + u128::from((r * per + lvl) as u64)
                    } else {
                        m
                    };
                    teeth_c2.push((m, x));
                }
            }
            for i in (per * t)..n {
                let m = 100 + (i as u128);
                let x = if index_varies { 1_000 + (i as u128) } else { m };
                teeth_c2.push((m, x));
            }
            let stats = run_sample_sort(&teeth_c2);
            assert!(
                stats.first_pass_buckets > 0,
                "#231 dense teethc64c2 index_varies={index_varies} d={n} must hit dense_shift_pass"
            );
            assert_eq!(
                stats.medium_3way_leaf_hits, 0,
                "#231 dense teethc64c2 index_varies={index_varies} d={n} must skip medium_3way_leaf"
            );
            assert_eq!(
                stats.guard_triggers, 0,
                "#231 dense teethc64c2 index_varies={index_varies} d={n} triggered guard path"
            );
        }
    }
    // R24-09: k == 1 (two target buckets, n <= 12,288) must not classify by mark only
    // when index varies; dominant-mark shapes must complete without guard triggers.
    {
        for &dom_n in &[10_000_usize, 14_000] {
            let dom90: Vec<(u128, u128)> = (0..dom_n)
                .map(|i| {
                    let m = if i % 10 == 0 { 200_u128 } else { 100_u128 };
                    let x = 1_000
                        + u128::from(
                            IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xA1B2_C3D4)
                                & ((1_u64 << 60) - 1),
                        );
                    (m, x)
                })
                .collect();
            let st_dom = run_sample_sort(&dom90);
            assert_eq!(
                st_dom.guard_triggers, 0,
                "R24-09 twomark_dom90_idx60 n={dom_n} triggered guard path"
            );
        }

        let onemark: Vec<(u128, u128)> = (0..8_193_usize)
            .map(|i| {
                let hi = u128::from(
                    IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xDEAD_1001)
                        & ((1_u64 << 36) - 1),
                );
                let lo = u128::from(IncrementalAccountCache::sample_sort_mix64(
                    (i as u64) ^ 0xDEAD_1002,
                ));
                (100_u128, 1_000 + ((hi << 64) | lo))
            })
            .collect();
        let st_one = run_sample_sort(&onemark);
        assert_eq!(
            st_one.guard_triggers, 0,
            "R24-09 onemark_idx100 triggered guard path"
        );
    }
    // R22-P03/R23-03 parity for clu48, clu65, pairg65, clu48p, clu65p, pairg65p, outlier, outlier60.
    for shape in [
        "clu48",
        "clu65",
        "pairg65",
        "clu48p",
        "clu65p",
        "pairg65p",
        "outlier",
        "outlier60",
    ] {
        for &n in &[4_097_usize, 8_192, 100_000] {
            let pairs = gen_shape(shape, n);
            let _ = run_sample_sort(&pairs);
        }
    }

    // #232: Structural feature-counter pins (strictly isolated from timing assertions so
    // timing flakes can never mask mutant detection).
    // 1) mutLB (low_bits_zero fast return)
    for &(shape, n) in &[
        ("m1e6_u24", 8_000_usize),
        ("m1e6_u22", 24_000),
        ("clu48_shl8", 40_804),
    ] {
        let stats = run_sample_sort(&gen_shape(shape, n));
        assert!(
            stats.low_bits_zero_hits > 0,
            "#232 mutLB: {shape} n={n} must hit low_bits_zero"
        );
    }
    // 2) mutRF (sparse_first fallback)
    for &(shape, n) in &[("rf_5pass", 5_202_usize), ("rf_hit", 5_000)] {
        let stats = run_sample_sort(&gen_shape(shape, n));
        assert!(
            stats.sparse_first_hits > 0,
            "#232 mutRF: {shape} n={n} must hit sparse_first"
        );
    }
    // 3) mutSCL / mutCC removal verification: clustered shapes must stay on radix (no fallback)
    for &(shape, n) in &[("scl_hit", 2_000_usize), ("cc_reject", 4_000)] {
        let stats = run_sample_sort(&gen_shape(shape, n));
        assert_eq!(
            stats.sparse_first_hits, 0,
            "#232 mutSCL/CC: {shape} n={n} must stay on radix sort"
        );
    }
    // 4) mutEY (eytzinger_u64, eytzinger_u128, eytzinger_u128_pair)
    for &(shape, n) in &[("u40", 100_000_usize), ("m1e6_u24", 50_000)] {
        let stats = run_sample_sort(&gen_shape(shape, n));
        assert!(
            stats.eytzinger_u64_hits > 0,
            "#232 mutEY: {shape} n={n} must hit eytzinger_u64"
        );
    }
    for &(shape, n) in &[
        ("clu65", 41_212_usize),
        ("clu65", 100_000),
        ("outlier", 41_212),
        ("pairg65", 41_212),
    ] {
        let stats = run_sample_sort(&gen_shape(shape, n));
        assert!(
            stats.eytzinger_u128_hits > 0,
            "#232 mutEY: {shape} n={n} must hit eytzinger_u128"
        );
    }
    {
        let stats = run_sample_sort(&gen_shape("pair64w", 100_000));
        assert!(
            stats.eytzinger_u128_pair_hits > 0,
            "#232 mutEY: pair64w n=100000 must hit eytzinger_u128_pair"
        );
    }
    // 5) mutNG (splitter mark-tie nudge)
    {
        let stats = run_sample_sort(&gen_shape("pair_skew30", 24_000));
        assert!(
            stats.mark_tie_nudge_hits > 0,
            "#232 mutNG: pair_skew30 n=24000 must hit mark_tie_nudge"
        );
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn issue181_r21_bucket_pins_and_sort_guards() {
    let make_arena_and_buf = sort_test_make_arena_and_buf;
    let gen_shape = sort_test_gen_shape;
    let run_sample_sort = sort_test_run_sample_sort;

    // Release-mode sort-level guards using paired alternating medians (R22-T01, R22-P03, R23-01, #232).
    {
        const ITERS: usize = 15;
        const MED: usize = ITERS / 2;
        let _unit_perf_guard = unit_perf_write_guard();
        let prep_shape = |shape: &str, n: usize| {
            let pairs = gen_shape(shape, n);
            let (arena, buf) = make_arena_and_buf(&pairs);
            let mm = pairs.iter().map(|p| p.0).min().unwrap();
            let xm = pairs.iter().map(|p| p.0).max().unwrap();
            let mi = pairs.iter().map(|p| p.1).min().unwrap();
            let xi = pairs.iter().map(|p| p.1).max().unwrap();
            let all_eq = pairs.iter().all(|&(m, i)| m == i);
            (arena, buf, mm, xm, mi, xi, all_eq)
        };

        let mut scratch = MaterializeSortScratch::default();
        scratch.ensure_full_reserved();

        for &n in &[12_000_usize, 40_000] {
            let mut entries = [
                prep_shape("u40", n),
                prep_shape("u44", n),
                prep_shape("u46", n),
                prep_shape("u48", n),
            ];
            let mut bufs: [Vec<u32>; 4] = [
                entries[0].1.clone(),
                entries[1].1.clone(),
                entries[2].1.clone(),
                entries[3].1.clone(),
            ];
            let mut ratios = [
                Vec::with_capacity(ITERS),
                Vec::with_capacity(ITERS),
                Vec::with_capacity(ITERS),
            ];
            for _ in 0..ITERS {
                let mut times = [0_u128; 4];
                for (idx, (arena, init_buf, mm, xm, mi, xi, all_eq)) in
                    entries.iter_mut().enumerate()
                {
                    bufs[idx].copy_from_slice(init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        arena,
                        &mut bufs[idx],
                        &mut scratch,
                        *mm,
                        *xm,
                        *mi,
                        *xi,
                        *all_eq,
                    );
                    times[idx] = t0.elapsed().as_nanos();
                }
                let t_base = times[0].max(1);
                ratios[0].push((times[1] * 1_000) / t_base);
                ratios[1].push((times[2] * 1_000) / t_base);
                ratios[2].push((times[3] * 1_000) / t_base);
            }
            for (r_idx, label) in [(0_usize, "u44"), (1, "u46"), (2, "u48")] {
                ratios[r_idx].sort_unstable();
                let med = ratios[r_idx][MED];
                assert!(
                    med < 1_350,
                    "R21-01/R22-T01 sort guard: {label} n={n} paired_med={:.3}x >= 1.350x u40",
                    med as f64 / 1_000.0
                );
            }
        }

        {
            let mut b_entries = [
                prep_shape("u40", 8_193),
                prep_shape("u48", 8_192),
                prep_shape("u48", 8_193),
                prep_shape("u128wide", 8_192),
                prep_shape("u128wide", 8_193),
            ];
            let mut b_bufs: [Vec<u32>; 5] = [
                b_entries[0].1.clone(),
                b_entries[1].1.clone(),
                b_entries[2].1.clone(),
                b_entries[3].1.clone(),
                b_entries[4].1.clone(),
            ];
            let mut r_u48_u40 = Vec::with_capacity(ITERS);
            let mut r_u48_iso = Vec::with_capacity(ITERS);
            let mut r_128_u40 = Vec::with_capacity(ITERS);
            let mut r_128_iso = Vec::with_capacity(ITERS);
            for _ in 0..ITERS {
                let mut times = [0_u128; 5];
                for (idx, (arena, init_buf, mm, xm, mi, xi, all_eq)) in
                    b_entries.iter_mut().enumerate()
                {
                    b_bufs[idx].copy_from_slice(init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        arena,
                        &mut b_bufs[idx],
                        &mut scratch,
                        *mm,
                        *xm,
                        *mi,
                        *xi,
                        *all_eq,
                    );
                    times[idx] = t0.elapsed().as_nanos();
                }
                r_u48_u40.push((times[2] * 1_000) / times[0].max(1));
                r_u48_iso.push((times[2] * 1_000) / times[1].max(1));
                r_128_u40.push((times[4] * 1_000) / times[0].max(1));
                r_128_iso.push((times[4] * 1_000) / times[3].max(1));
            }
            for (shape, max_u40, mut r_u40, mut r_iso) in [
                ("u48", 1_350_u128, r_u48_u40, r_u48_iso),
                ("u128wide", 1_500_u128, r_128_u40, r_128_iso),
            ] {
                r_u40.sort_unstable();
                r_iso.sort_unstable();
                let med_u40 = r_u40[MED];
                let med_iso = r_iso[MED];
                eprintln!(
                    "R24-04 (#210) {shape} 8192->8193 iso={:.3}x, u40_rel={:.3}x",
                    med_iso as f64 / 1_000.0,
                    med_u40 as f64 / 1_000.0
                );
                assert!(
                    med_u40 < max_u40,
                    "R21-P02/R22-T01/R23-01 sort parity {shape} n=8193 paired_med={:.3}x >= {:.3}x u40",
                    med_u40 as f64 / 1_000.0,
                    max_u40 as f64 / 1_000.0
                );
                assert!(
                    med_iso < 1_350,
                    "R21-P02/R22-T01/R24-04 isolated sort boundary {shape} 8192->8193 paired_med={:.3}x >= 1.350x",
                    med_iso as f64 / 1_000.0
                );
            }

            // R24-04 (#210): 8,192 -> 8,193 per-key step must stay <= 1.200x for pair64/pair65
            // and <= 1.350x for pair64w/clu48; also log 12,288 -> 12,289 for pair64/pair65.
            let mut r24_04_results: Vec<(&'static str, u128, u128)> = Vec::new();
            for &(shape, max_iso) in &[
                ("pair64", 1_200_u128),
                ("pair65", 1_200_u128),
                ("pair64w", 1_350_u128),
                ("clu48", 1_350_u128),
            ] {
                let mut lo_ent = prep_shape(shape, 8_192);
                let mut hi_ent = prep_shape(shape, 8_193);
                let mut b_lo = lo_ent.1.clone();
                let mut b_hi = hi_ent.1.clone();
                b_lo.copy_from_slice(&lo_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut lo_ent.0,
                    &mut b_lo,
                    &mut scratch,
                    lo_ent.2,
                    lo_ent.3,
                    lo_ent.4,
                    lo_ent.5,
                    lo_ent.6,
                );
                b_hi.copy_from_slice(&hi_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut hi_ent.0,
                    &mut b_hi,
                    &mut scratch,
                    hi_ent.2,
                    hi_ent.3,
                    hi_ent.4,
                    hi_ent.5,
                    hi_ent.6,
                );
                let mut ratios = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);

                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();
                        (d0, d1)
                    } else {
                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();

                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        (d0, d1)
                    };
                    let per_key_ratio = (dt_hi * 8_192 * 1_000) / (dt_lo * 8_193);
                    ratios.push(per_key_ratio);
                }
                ratios.sort_unstable();
                let med = ratios[MED];
                eprintln!(
                    "R24-04 (#210) {shape} 8192->8193 per_key={:.3}x",
                    med as f64 / 1_000.0
                );
                r24_04_results.push((shape, med, max_iso));
            }

            // R24-04 (#210, #236): 12,288 -> 12,289 per-key step must stay <= 1.200x for every
            // shape. Measured release distribution (paired alternating 15x):
            // pair64 0.985x, pair65 0.979x, pair64w 0.864x, u40 0.962x, u48 0.959x,
            // u128wide 1.109x, clu48 0.945x.
            let mut step_12288_results = Vec::new();
            for shape in [
                "pair64", "pair65", "pair64w", "u40", "u48", "u128wide", "clu48",
            ] {
                let mut lo_ent = prep_shape(shape, 12_288);
                let mut hi_ent = prep_shape(shape, 12_289);
                let mut b_lo = lo_ent.1.clone();
                let mut b_hi = hi_ent.1.clone();
                b_lo.copy_from_slice(&lo_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut lo_ent.0,
                    &mut b_lo,
                    &mut scratch,
                    lo_ent.2,
                    lo_ent.3,
                    lo_ent.4,
                    lo_ent.5,
                    lo_ent.6,
                );
                b_hi.copy_from_slice(&hi_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut hi_ent.0,
                    &mut b_hi,
                    &mut scratch,
                    hi_ent.2,
                    hi_ent.3,
                    hi_ent.4,
                    hi_ent.5,
                    hi_ent.6,
                );
                let mut ratios = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();
                        (d0, d1)
                    } else {
                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();
                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        (d0, d1)
                    };
                    ratios.push((dt_hi * 12_288 * 1_000) / (dt_lo * 12_289));
                }
                ratios.sort_unstable();
                let med = ratios[MED];
                eprintln!(
                    "R24-04 (#210) {shape} 12288->12289 per_key={:.3}x",
                    med as f64 / 1_000.0
                );
                step_12288_results.push((shape, med));
            }
            for (shape, med) in step_12288_results {
                assert!(
                    med <= 1_200,
                    "R24-04 (#210) {shape} 12288->12289 per_key={:.3}x > 1.200x",
                    med as f64 / 1_000.0
                );
            }

            // #210 / #236 / #250: pair64w 12,289 vs 8,192 per-key ratio must stay <= 1.350x
            // (matching `pair64w 8,192 -> 8,193`, because `8,192` uses `sort_leaf_radix_wide_mark`
            // while `12,289` enters multibucket Eytzinger `u128_u64` + 64 leaf passes).
            // Measured release medians: arm64 ~0.806x..0.810x; x86_64 (swarmer03, R27-02) 1.214x..1.259x.
            {
                let mut lo_ent = prep_shape("pair64w", 8_192);
                let mut hi_ent = prep_shape("pair64w", 12_289);
                let mut b_lo = lo_ent.1.clone();
                let mut b_hi = hi_ent.1.clone();
                b_lo.copy_from_slice(&lo_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut lo_ent.0,
                    &mut b_lo,
                    &mut scratch,
                    lo_ent.2,
                    lo_ent.3,
                    lo_ent.4,
                    lo_ent.5,
                    lo_ent.6,
                );
                b_hi.copy_from_slice(&hi_ent.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut hi_ent.0,
                    &mut b_hi,
                    &mut scratch,
                    hi_ent.2,
                    hi_ent.3,
                    hi_ent.4,
                    hi_ent.5,
                    hi_ent.6,
                );
                let mut ratios = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();
                        (d0, d1)
                    } else {
                        b_hi.copy_from_slice(&hi_ent.1);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut hi_ent.0,
                            &mut b_hi,
                            &mut scratch,
                            hi_ent.2,
                            hi_ent.3,
                            hi_ent.4,
                            hi_ent.5,
                            hi_ent.6,
                        );
                        let d1 = t1.elapsed().as_nanos();
                        b_lo.copy_from_slice(&lo_ent.1);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut lo_ent.0,
                            &mut b_lo,
                            &mut scratch,
                            lo_ent.2,
                            lo_ent.3,
                            lo_ent.4,
                            lo_ent.5,
                            lo_ent.6,
                        );
                        let d0 = t0.elapsed().as_nanos().max(1);
                        (d0, d1)
                    };
                    ratios.push((dt_hi * 8_192 * 1_000) / (dt_lo * 12_289));
                }
                ratios.sort_unstable();
                let med = ratios[MED];
                eprintln!(
                    "R24-04 (#210) pair64w 8192->12289 per_key={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= 1_350,
                    "R24-04 (#210) pair64w 8192->12289 per_key={:.3}x > 1.350x",
                    med as f64 / 1_000.0
                );
            }

            // #226 / R27-03: outl20, outl30, outlier at n = 8,193, 10,000, 12,288 vs n = 8,192 and 12,289.
            // `vs_12289 <= 1.350x` checks `#226` continuity once `mark_span > u64::MAX` at `8,193..=12,288`
            // routes via 4-bucket multibucket; `vs_8192 <= 1.500x` bounds the single-leaf (`8,192`) ->
            // 4-bucket multibucket (`8,193..=12,288`) step (~10% headroom above `1.364x` on x86_64):
            // - arm64: outl20 1.201x..1.277x / 0.991x..1.026x, outl30 1.233x..1.266x / 0.960x..1.009x,
            //   outlier 0.827x..0.830x / 0.966x..0.982x;
            // - x86_64 (flumix aecfbf9, full parallel run 2): outl20 n=8,193 1.301x / 0.971x,
            //   n=10,000 1.310x / 0.987x, n=12,288 1.364x / 1.041x.
            for shape in ["outl20", "outl30", "outlier"] {
                let mut base_lo = prep_shape(shape, 8_192);
                let mut base_hi = prep_shape(shape, 12_289);
                let mut b_base_lo = base_lo.1.clone();
                let mut b_base_hi = base_hi.1.clone();
                b_base_lo.copy_from_slice(&base_lo.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut base_lo.0,
                    &mut b_base_lo,
                    &mut scratch,
                    base_lo.2,
                    base_lo.3,
                    base_lo.4,
                    base_lo.5,
                    base_lo.6,
                );
                b_base_hi.copy_from_slice(&base_hi.1);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut base_hi.0,
                    &mut b_base_hi,
                    &mut scratch,
                    base_hi.2,
                    base_hi.3,
                    base_hi.4,
                    base_hi.5,
                    base_hi.6,
                );
                for &n_mid in &[8_193_usize, 10_000, 12_288] {
                    let mut mid_ent = prep_shape(shape, n_mid);
                    let mut b_mid = mid_ent.1.clone();
                    b_mid.copy_from_slice(&mid_ent.1);
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut mid_ent.0,
                        &mut b_mid,
                        &mut scratch,
                        mid_ent.2,
                        mid_ent.3,
                        mid_ent.4,
                        mid_ent.5,
                        mid_ent.6,
                    );
                    let mut r_vs_lo = Vec::with_capacity(ITERS);
                    let mut r_vs_hi = Vec::with_capacity(ITERS);
                    for iter in 0..ITERS {
                        let (dt_mid, dt_lo, dt_hi) = if (iter & 1) == 0 {
                            b_mid.copy_from_slice(&mid_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut mid_ent.0,
                                &mut b_mid,
                                &mut scratch,
                                mid_ent.2,
                                mid_ent.3,
                                mid_ent.4,
                                mid_ent.5,
                                mid_ent.6,
                            );
                            let d_m = t0.elapsed().as_nanos();

                            b_base_lo.copy_from_slice(&base_lo.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut base_lo.0,
                                &mut b_base_lo,
                                &mut scratch,
                                base_lo.2,
                                base_lo.3,
                                base_lo.4,
                                base_lo.5,
                                base_lo.6,
                            );
                            let d_l = t1.elapsed().as_nanos().max(1);

                            b_base_hi.copy_from_slice(&base_hi.1);
                            let t2 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut base_hi.0,
                                &mut b_base_hi,
                                &mut scratch,
                                base_hi.2,
                                base_hi.3,
                                base_hi.4,
                                base_hi.5,
                                base_hi.6,
                            );
                            let d_h = t2.elapsed().as_nanos().max(1);
                            (d_m, d_l, d_h)
                        } else {
                            b_base_hi.copy_from_slice(&base_hi.1);
                            let t2 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut base_hi.0,
                                &mut b_base_hi,
                                &mut scratch,
                                base_hi.2,
                                base_hi.3,
                                base_hi.4,
                                base_hi.5,
                                base_hi.6,
                            );
                            let d_h = t2.elapsed().as_nanos().max(1);

                            b_base_lo.copy_from_slice(&base_lo.1);
                            let t1 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut base_lo.0,
                                &mut b_base_lo,
                                &mut scratch,
                                base_lo.2,
                                base_lo.3,
                                base_lo.4,
                                base_lo.5,
                                base_lo.6,
                            );
                            let d_l = t1.elapsed().as_nanos().max(1);

                            b_mid.copy_from_slice(&mid_ent.1);
                            let t0 = std::time::Instant::now();
                            IncrementalAccountCache::sample_sort_mark_pairs(
                                &mut mid_ent.0,
                                &mut b_mid,
                                &mut scratch,
                                mid_ent.2,
                                mid_ent.3,
                                mid_ent.4,
                                mid_ent.5,
                                mid_ent.6,
                            );
                            let d_m = t0.elapsed().as_nanos();
                            (d_m, d_l, d_h)
                        };
                        r_vs_lo.push((dt_mid * 8_192 * 1_000) / (dt_lo * n_mid as u128));
                        r_vs_hi.push((dt_mid * 12_289 * 1_000) / (dt_hi * n_mid as u128));
                    }
                    r_vs_lo.sort_unstable();
                    r_vs_hi.sort_unstable();
                    let med_lo = r_vs_lo[MED];
                    let med_hi = r_vs_hi[MED];
                    eprintln!(
                        "#226 {shape} n={n_mid}: vs_8192={:.3}x, vs_12289={:.3}x",
                        med_lo as f64 / 1_000.0,
                        med_hi as f64 / 1_000.0
                    );
                    assert!(
                        med_lo <= 1_500,
                        "#226 {shape} n={n_mid}: per_key vs 8192 = {:.3}x > 1.500x",
                        med_lo as f64 / 1_000.0
                    );
                    assert!(
                        med_hi <= 1_350,
                        "#226 {shape} n={n_mid}: per_key vs 12289 = {:.3}x > 1.350x",
                        med_hi as f64 / 1_000.0
                    );
                }
            }

            for (shape, med, max_iso) in r24_04_results {
                assert!(
                    med <= max_iso,
                    "R24-04 (#210) {shape} 8192->8193 per_key={:.3}x > {:.3}x",
                    med as f64 / 1_000.0,
                    max_iso as f64 / 1_000.0
                );
            }
        }

        for &n in &[16_385_usize, 65_537, 100_000] {
            const U128_ITERS: usize = 21;
            const U128_MED: usize = U128_ITERS / 2;
            let pairs = gen_shape("u128wide", n);
            let (mut arena, mut buf) = make_arena_and_buf(&pairs);
            let init_buf = buf.clone();
            let mm = pairs.iter().map(|p| p.0).min().unwrap();
            let xm = pairs.iter().map(|p| p.0).max().unwrap();
            let mut scratch = MaterializeSortScratch::default();
            scratch.ensure_full_reserved();
            let mut leaf_buf = vec![(0_u64, 0_u32); n];
            // 1 untimed warmup pass of all 3 routines before timing.
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                &mut scratch,
                mm,
                xm,
                mm,
                xm,
                true,
            );
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sort_leaf_u64(
                &arena,
                &mut buf,
                &mut leaf_buf,
                mm,
                xm,
                mm,
                xm,
                true,
            );
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);

            let mut r_leaf = Vec::with_capacity(U128_ITERS);
            let mut r_ind = Vec::with_capacity(U128_ITERS);
            for iter in 0..U128_ITERS {
                let (t_ss, t_leaf, t_ind) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mm,
                        xm,
                        true,
                    );
                    let dt_ss = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_leaf_u64(
                        &arena,
                        &mut buf,
                        &mut leaf_buf,
                        mm,
                        xm,
                        mm,
                        xm,
                        true,
                    );
                    let dt_leaf = t1.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t2 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let dt_ind = t2.elapsed().as_nanos();

                    (dt_ss, dt_leaf, dt_ind)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t2 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let dt_ind = t2.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_leaf_u64(
                        &arena,
                        &mut buf,
                        &mut leaf_buf,
                        mm,
                        xm,
                        mm,
                        xm,
                        true,
                    );
                    let dt_leaf = t1.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mm,
                        xm,
                        true,
                    );
                    let dt_ss = t0.elapsed().as_nanos();

                    (dt_ss, dt_leaf, dt_ind)
                };

                r_leaf.push((t_ss * 1_000) / t_leaf.max(1));
                r_ind.push((t_ss * 1_000) / t_ind.max(1));
            }
            r_leaf.sort_unstable();
            r_ind.sort_unstable();
            let med_leaf = r_leaf[U128_MED];
            let med_ind = r_ind[U128_MED];
            eprintln!(
                "R21-P02/R22-T01/R23-01 u128wide n={n}: vs_leaf={:.3}x, vs_ind={:.3}x",
                med_leaf as f64 / 1_000.0,
                med_ind as f64 / 1_000.0
            );
            // Restored <= 1.150x limit (#236) stabilized via warmup + 21 alternating paired
            // rounds; measured release medians: n=16,385 0.863x, n=65,537 0.726x, n=100,000 0.718x.
            assert!(
                med_leaf <= 1_150,
                "R21-P02/R22-T01/R23-01 u128wide n={n}: paired_med vs sort_leaf_u64 = {:.3}x > 1.150x",
                med_leaf as f64 / 1_000.0
            );
            assert!(
                med_ind < 800,
                "R21-P02/R22-T01 u128wide n={n}: paired_med vs indirect = {:.3}x >= 0.800x",
                med_ind as f64 / 1_000.0
            );
        }

        // pair64 and pair64w at n = 100,000 must beat indirect sort (< 0.80x), and pair64w
        // 65,536 -> 65,537 must have no boundary cliff (< 1.25x).
        for shape in ["pair64", "pair64w"] {
            let pairs = gen_shape(shape, 100_000);
            let (mut arena, mut buf) = make_arena_and_buf(&pairs);
            let init_buf = buf.clone();
            let mm = pairs.iter().map(|p| p.0).min().unwrap();
            let xm = pairs.iter().map(|p| p.0).max().unwrap();
            let mi = pairs.iter().map(|p| p.1).min().unwrap();
            let xi = pairs.iter().map(|p| p.1).max().unwrap();
            let mut r_ind = Vec::with_capacity(ITERS);
            for _ in 0..ITERS {
                buf.copy_from_slice(&init_buf);
                let t0 = std::time::Instant::now();
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    false,
                );
                let t_ss = t0.elapsed().as_nanos();

                buf.copy_from_slice(&init_buf);
                let t1 = std::time::Instant::now();
                IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                let t_ind = t1.elapsed().as_nanos();

                r_ind.push((t_ss * 1_000) / t_ind.max(1));
            }
            r_ind.sort_unstable();
            let med_ind = r_ind[MED];
            assert!(
                med_ind < 800,
                "R21-N01/R23-12 {shape} 100k: paired_med vs indirect = {:.3}x >= 0.800x",
                med_ind as f64 / 1_000.0
            );
        }
        {
            let mut pw_lo = prep_shape("pair64w", 65_536);
            let mut pw_hi = prep_shape("pair64w", 65_537);
            let mut buf_lo = pw_lo.1.clone();
            let mut buf_hi = pw_hi.1.clone();
            // 1 untimed warmup for both sizes before alternating order measurement.
            buf_lo.copy_from_slice(&pw_lo.1);
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut pw_lo.0,
                &mut buf_lo,
                &mut scratch,
                pw_lo.2,
                pw_lo.3,
                pw_lo.4,
                pw_lo.5,
                pw_lo.6,
            );
            buf_hi.copy_from_slice(&pw_hi.1);
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut pw_hi.0,
                &mut buf_hi,
                &mut scratch,
                pw_hi.2,
                pw_hi.3,
                pw_hi.4,
                pw_hi.5,
                pw_hi.6,
            );
            let mut r_fwd = Vec::with_capacity(ITERS);
            let mut r_rev = Vec::with_capacity(ITERS);
            for iter in 0..ITERS {
                let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                    buf_lo.copy_from_slice(&pw_lo.1);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut pw_lo.0,
                        &mut buf_lo,
                        &mut scratch,
                        pw_lo.2,
                        pw_lo.3,
                        pw_lo.4,
                        pw_lo.5,
                        pw_lo.6,
                    );
                    let dt_lo = t0.elapsed().as_nanos();

                    buf_hi.copy_from_slice(&pw_hi.1);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut pw_hi.0,
                        &mut buf_hi,
                        &mut scratch,
                        pw_hi.2,
                        pw_hi.3,
                        pw_hi.4,
                        pw_hi.5,
                        pw_hi.6,
                    );
                    let dt_hi = t1.elapsed().as_nanos();
                    (dt_lo, dt_hi)
                } else {
                    buf_hi.copy_from_slice(&pw_hi.1);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut pw_hi.0,
                        &mut buf_hi,
                        &mut scratch,
                        pw_hi.2,
                        pw_hi.3,
                        pw_hi.4,
                        pw_hi.5,
                        pw_hi.6,
                    );
                    let dt_hi = t1.elapsed().as_nanos();

                    buf_lo.copy_from_slice(&pw_lo.1);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut pw_lo.0,
                        &mut buf_lo,
                        &mut scratch,
                        pw_lo.2,
                        pw_lo.3,
                        pw_lo.4,
                        pw_lo.5,
                        pw_lo.6,
                    );
                    let dt_lo = t0.elapsed().as_nanos();
                    (dt_lo, dt_hi)
                };

                r_fwd.push((dt_hi * 1_000) / dt_lo.max(1));
                r_rev.push((dt_lo * 1_000) / dt_hi.max(1));
            }
            r_fwd.sort_unstable();
            r_rev.sort_unstable();
            let med_fwd = r_fwd[MED];
            let med_rev = r_rev[MED];
            eprintln!(
                "R23-12 sort pair64w 65536->65537: fwd={:.3}x, inv={:.3}x",
                med_fwd as f64 / 1_000.0,
                med_rev as f64 / 1_000.0
            );
            assert!(
                med_fwd < 1_250 && med_rev < 1_250,
                "R23-12 sort pair64w 65536->65537 cliff: fwd={:.3}x, inv={:.3}x",
                med_fwd as f64 / 1_000.0,
                med_rev as f64 / 1_000.0
            );
        }

        // R22-05: clustered_top40 & clustered_idx64 at n = 8_192, clustered_top40 & clustered_idx40 at n = 40_000
        for &(n, ind_pct, shapes) in &[
            (
                8_192_usize,
                82_u128,
                [("clustered_top40", 200_u128), ("clustered_idx64", 200_u128)],
            ),
            (
                40_000_usize,
                80_u128,
                [("clustered_top40", 155_u128), ("clustered_idx40", 185_u128)],
            ),
        ] {
            let (mut u40_arena, u40_init, u40_mm, u40_xm, u40_mi, u40_xi, u40_eq) =
                prep_shape("u40", n);
            let mut u40_buf = u40_init.clone();
            for (shape, u40_pct) in shapes {
                let (mut arena, init_buf, mm, xm, mi, xi, all_eq) = prep_shape(shape, n);
                let mut buf = init_buf.clone();
                let mut r_u40 = Vec::with_capacity(ITERS);
                let mut r_ind = Vec::with_capacity(ITERS);
                for _ in 0..ITERS {
                    u40_buf.copy_from_slice(&u40_init);
                    let t_u = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut u40_arena,
                        &mut u40_buf,
                        &mut scratch,
                        u40_mm,
                        u40_xm,
                        u40_mi,
                        u40_xi,
                        u40_eq,
                    );
                    let dt_u40 = t_u.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let dt_ss = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let dt_ind = t1.elapsed().as_nanos();

                    r_u40.push((dt_ss * 1_000) / dt_u40.max(1));
                    r_ind.push((dt_ss * 1_000) / dt_ind.max(1));
                }
                r_u40.sort_unstable();
                r_ind.sort_unstable();
                let med_u40 = r_u40[MED];
                let med_ind = r_ind[MED];
                eprintln!(
                    "R22-05 {shape} n={n}: vs_u40={:.3}x, vs_ind={:.3}x",
                    med_u40 as f64 / 1_000.0,
                    med_ind as f64 / 1_000.0,
                );
                assert!(
                    med_u40 < u40_pct * 10,
                    "R22-05 {shape} n={n}: paired_med vs u40 = {:.3}x >= {}%",
                    med_u40 as f64 / 1_000.0,
                    u40_pct
                );
                assert!(
                    med_ind < ind_pct * 10,
                    "R22-05 {shape} n={n}: paired_med vs indirect = {:.3}x >= {}%",
                    med_ind as f64 / 1_000.0,
                    ind_pct
                );
            }
        }

        // R22-P03/R23-03/R23-01: comparison-leaf guards (<= 1.400x at 4,097; <= 1.200x at 8,192 and 100,000)
        // using warmup + alternating paired medians.
        // Measured release distributions vs comparison leaf:
        // - arm64: n=4,097 0.819x..1.001x, n=8,192 0.813x..1.030x, n=100,000 0.715x..0.911x
        // - x86_64 (R26-03): clu48p n=4,097 reached 1.255x under parallel load against old 1.250x.
        for &n in &[4_097_usize, 8_192, 100_000] {
            let max_ratio = if n == 4_097 { 1_400 } else { 1_200 };
            let mut leaf_buf = vec![(0_u64, 0_u32); n];
            for shape in [
                "clu48",
                "clu65",
                "pairg65",
                "clu48p",
                "clu65p",
                "pairg65p",
                "outlier",
                "outlier60",
            ] {
                let (mut arena, init_buf, mm, xm, mi, xi, all_eq) = prep_shape(shape, n);
                let mut buf = init_buf.clone();
                // 1 untimed warmup of both paths.
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    &mut arena,
                    &mut buf,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                buf.copy_from_slice(&init_buf);
                IncrementalAccountCache::sort_leaf_u64(
                    &arena,
                    &mut buf,
                    &mut leaf_buf,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                let mut r_leaf = Vec::with_capacity(ITERS);
                for iter in 0..ITERS {
                    let (t_ss, t_leaf) = if (iter & 1) == 0 {
                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_ss = t0.elapsed().as_nanos();

                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sort_leaf_u64(
                            &arena,
                            &mut buf,
                            &mut leaf_buf,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_leaf = t1.elapsed().as_nanos().max(1);
                        (dt_ss, dt_leaf)
                    } else {
                        buf.copy_from_slice(&init_buf);
                        let t1 = std::time::Instant::now();
                        IncrementalAccountCache::sort_leaf_u64(
                            &arena,
                            &mut buf,
                            &mut leaf_buf,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_leaf = t1.elapsed().as_nanos().max(1);

                        buf.copy_from_slice(&init_buf);
                        let t0 = std::time::Instant::now();
                        IncrementalAccountCache::sample_sort_mark_pairs(
                            &mut arena,
                            &mut buf,
                            &mut scratch,
                            mm,
                            xm,
                            mi,
                            xi,
                            all_eq,
                        );
                        let dt_ss = t0.elapsed().as_nanos();
                        (dt_ss, dt_leaf)
                    };

                    r_leaf.push((t_ss * 1_000) / t_leaf);
                }
                r_leaf.sort_unstable();
                let med_leaf = r_leaf[MED];
                eprintln!(
                    "R22-P03 {shape} n={n}: vs_cmp_leaf={:.3}x",
                    med_leaf as f64 / 1_000.0
                );
                assert!(
                    med_leaf <= max_ratio,
                    "R22-P03 {shape} n={n}: paired_med vs comparison leaf = {:.3}x > {:.3}x",
                    med_leaf as f64 / 1_000.0,
                    max_ratio as f64 / 1_000.0
                );
            }
        }

        // R24-05 (#217): keys << 6 and shuffled (0..n) * 1_000_000 must stay <= 1.150x of u40
        // (calibrated from 1.100x after x86_64 serial runs hit ~1.10x edge; still catches
        // `mutTZ` at ~1.517x), and 40-bit * 1_000_000 (60-bit span) <= 1.150x at n = 10k, 50k, 100k.
        // Measured release distributions vs u40:
        // - arm64: u40_shl6 ~0.98x..1.03x, scrambled_m1e6 ~0.97x..1.04x;
        // - x86_64: u40_shl6 ~1.00x..1.11x (edge > 1.100x at n=10,000), scrambled_m1e6 ~1.00x..1.09x.
        for &n in &[10_000_usize, 50_000, 100_000] {
            let u40_pairs = gen_shape("u40", n);
            let shl6_pairs: Vec<(u128, u128)> = u40_pairs
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + ((m - 100) << 6);
                    (v, v)
                })
                .collect();
            let scrambled_m1e6_pairs: Vec<(u128, u128)> = {
                let mut perm: Vec<usize> = (0..n).collect();
                for i in (1..n).rev() {
                    let j = (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0001)
                        as usize)
                        % (i + 1);
                    perm.swap(i, j);
                }
                perm.into_iter()
                    .map(|idx| {
                        let v = 100 + (idx as u128) * 1_000_000;
                        (v, v)
                    })
                    .collect()
            };
            let m1e6_pairs: Vec<(u128, u128)> = u40_pairs
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) * 1_000_000;
                    (v, v)
                })
                .collect();
            let m1e6_odd_pairs: Vec<(u128, u128)> = u40_pairs
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) * 1_000_001;
                    (v, v)
                })
                .collect();
            let _ = run_sample_sort(&u40_pairs);
            let _ = run_sample_sort(&shl6_pairs);
            let _ = run_sample_sort(&scrambled_m1e6_pairs);
            let _ = run_sample_sort(&m1e6_pairs);
            let _ = run_sample_sort(&m1e6_odd_pairs);
            let (a0, i0) = make_arena_and_buf(&u40_pairs);
            let (a1, i1) = make_arena_and_buf(&shl6_pairs);
            let (a2, i2) = make_arena_and_buf(&scrambled_m1e6_pairs);
            let (a3, i3) = make_arena_and_buf(&m1e6_pairs);
            let (a4, i4) = make_arena_and_buf(&m1e6_odd_pairs);
            let b0 = i0.clone();
            let b1 = i1.clone();
            let b2 = i2.clone();
            let b3 = i3.clone();
            let b4 = i4.clone();
            let mm0 = u40_pairs.iter().map(|p| p.0).min().unwrap();
            let xm0 = u40_pairs.iter().map(|p| p.0).max().unwrap();
            let mm1 = shl6_pairs.iter().map(|p| p.0).min().unwrap();
            let xm1 = shl6_pairs.iter().map(|p| p.0).max().unwrap();
            let mm2 = scrambled_m1e6_pairs.iter().map(|p| p.0).min().unwrap();
            let xm2 = scrambled_m1e6_pairs.iter().map(|p| p.0).max().unwrap();
            let mm3 = m1e6_pairs.iter().map(|p| p.0).min().unwrap();
            let xm3 = m1e6_pairs.iter().map(|p| p.0).max().unwrap();
            let mm4 = m1e6_odd_pairs.iter().map(|p| p.0).min().unwrap();
            let xm4 = m1e6_odd_pairs.iter().map(|p| p.0).max().unwrap();
            let mut entries = [
                (a0, &i0, b0, mm0, xm0),
                (a1, &i1, b1, mm1, xm1),
                (a2, &i2, b2, mm2, xm2),
                (a3, &i3, b3, mm3, xm3),
                (a4, &i4, b4, mm4, xm4),
            ];
            // 1 untimed warmup across all 5 buffers.
            for (a, init, b, mm, xm) in &mut entries {
                b.copy_from_slice(init);
                IncrementalAccountCache::sample_sort_mark_pairs(
                    a,
                    b,
                    &mut scratch,
                    *mm,
                    *xm,
                    *mm,
                    *xm,
                    true,
                );
            }
            let mut r_shl6 = Vec::with_capacity(ITERS);
            let mut r_scr_m1e6 = Vec::with_capacity(ITERS);
            let mut r_m1e6 = Vec::with_capacity(ITERS);
            for iter in 0..ITERS {
                let mut dts = [0_u128; 5];
                let order: [usize; 5] = if (iter & 1) == 0 {
                    [0, 1, 2, 3, 4]
                } else {
                    [4, 3, 2, 1, 0]
                };
                for &idx in &order {
                    let (a, init, b, mm, xm) = &mut entries[idx];
                    b.copy_from_slice(init);
                    let t = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        a,
                        b,
                        &mut scratch,
                        *mm,
                        *xm,
                        *mm,
                        *xm,
                        true,
                    );
                    dts[idx] = t.elapsed().as_nanos().max(1);
                }
                r_shl6.push((dts[1] * 1_000) / dts[0]);
                r_scr_m1e6.push((dts[2] * 1_000) / dts[0]);
                r_m1e6.push((dts[3] * 1_000) / dts[4]);
            }
            r_shl6.sort_unstable();
            r_scr_m1e6.sort_unstable();
            r_m1e6.sort_unstable();
            let med_shl6 = r_shl6[MED];
            let med_scr_m1e6 = r_scr_m1e6[MED];
            let med_m1e6 = r_m1e6[MED];
            eprintln!(
                "R24-05 (#217) n={n}: u40_shl6/u40={:.3}x, scrambled_m1e6/u40={:.3}x, u40_m1e6/m1e6_odd={:.3}x",
                med_shl6 as f64 / 1_000.0,
                med_scr_m1e6 as f64 / 1_000.0,
                med_m1e6 as f64 / 1_000.0
            );
            assert!(
                med_shl6 <= 1_150,
                "R24-05 (#217) u40_shl6 n={n}: paired_med vs u40 = {:.3}x > 1.150x",
                med_shl6 as f64 / 1_000.0
            );
            assert!(
                med_scr_m1e6 <= 1_150,
                "R24-05 (#217) scrambled_m1e6 n={n}: paired_med vs u40 = {:.3}x > 1.150x",
                med_scr_m1e6 as f64 / 1_000.0
            );
            assert!(
                med_m1e6 <= 1_150,
                "R24-05 (#217) u40_m1e6 n={n}: paired_med vs u40_m1e6_odd = {:.3}x > 1.150x",
                med_m1e6 as f64 / 1_000.0
            );
        }

        let make_m1e6_u24 = |n: usize| -> Vec<(u128, u128)> {
            (0..n)
                .map(|i| {
                    let q = u128::from(
                        IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0x1E60_0024)
                            & ((1_u64 << 24) - 1),
                    );
                    let m = 100 + q * 1_000_000;
                    (m, m)
                })
                .collect()
        };
        let run_paired_vs_u40 = |pairs: &[(u128, u128)],
                                 u40_pairs: &[(u128, u128)],
                                 sc: &mut MaterializeSortScratch|
         -> u128 {
            let (mut a_u, i_u) = make_arena_and_buf(u40_pairs);
            let mut b_u = i_u.clone();
            let mm_u = u40_pairs.iter().map(|p| p.0).min().unwrap();
            let xm_u = u40_pairs.iter().map(|p| p.0).max().unwrap();

            let (mut a_x, i_x) = make_arena_and_buf(pairs);
            let mut b_x = i_x.clone();
            let mm_x = pairs.iter().map(|p| p.0).min().unwrap();
            let xm_x = pairs.iter().map(|p| p.0).max().unwrap();
            let mi_x = pairs.iter().map(|p| p.1).min().unwrap();
            let xi_x = pairs.iter().map(|p| p.1).max().unwrap();
            let all_eq = pairs.iter().all(|&(m, i)| m == i);

            let mut ratios = Vec::with_capacity(ITERS);
            for iter in 0..=ITERS {
                let (dt_x, dt_u) = if (iter & 1) == 0 {
                    b_u.copy_from_slice(&i_u);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_u, &mut b_u, sc, mm_u, xm_u, mm_u, xm_u, true,
                    );
                    let du = t0.elapsed().as_nanos().max(1);

                    b_x.copy_from_slice(&i_x);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_x, &mut b_x, sc, mm_x, xm_x, mi_x, xi_x, all_eq,
                    );
                    let dx = t1.elapsed().as_nanos().max(1);
                    (dx, du)
                } else {
                    b_x.copy_from_slice(&i_x);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_x, &mut b_x, sc, mm_x, xm_x, mi_x, xi_x, all_eq,
                    );
                    let dx = t1.elapsed().as_nanos().max(1);

                    b_u.copy_from_slice(&i_u);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_u, &mut b_u, sc, mm_u, xm_u, mm_u, xm_u, true,
                    );
                    let du = t0.elapsed().as_nanos().max(1);
                    (dx, du)
                };
                if iter > 0 {
                    ratios.push((dt_x * 1_000) / dt_u);
                }
            }
            ratios.sort_unstable();
            ratios[MED]
        };

        // R25-06 / R25-11 (#230): random multiples of 1e6 below 2^44 and outl30 must not
        // misfire into pdqsort (pin vs u40 at n = 41_212, 50_000, 88_000).
        // Measured release distributions vs u40 for m1e6_u24:
        // - arm64: 0.988x..1.012x
        // - x86_64 (R26-03): 1.153x..1.184x (5 radix passes with tz=6 vs 4-5 on u40).
        // Bound <= 1.250x passes reliably on x86_64 while catching regressions.
        for &n in &[50_000_usize, 88_000] {
            let u40 = gen_shape("u40", n);
            let m1e6_u24 = make_m1e6_u24(n);
            let _ = run_sample_sort(&m1e6_u24);
            let med = run_paired_vs_u40(&m1e6_u24, &u40, &mut scratch);
            eprintln!(
                "R25-06/11 (#230) m1e6_u24 n={n}: vs_u40={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_250,
                "R25-06/11 (#230) m1e6_u24 n={n}: vs_u40={:.3}x > 1.250x",
                med as f64 / 1_000.0
            );
        }
        for &n in &[41_212_usize, 88_000] {
            let u40 = gen_shape("u40", n);
            let outl30 = gen_shape("outl30", n);
            let med = run_paired_vs_u40(&outl30, &u40, &mut scratch);
            eprintln!(
                "R25-11 (#230) outl30 n={n}: vs_u40={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_250,
                "R25-11 (#230) outl30 n={n}: vs_u40={:.3}x > 1.250x",
                med as f64 / 1_000.0
            );
        }

        // R25-10 (#231): dense teeth64 & teethc64c2 per-key n = 10_000 vs 8_192 (<= 1.150x).
        let gen_dense_teeth = |t: usize, n: usize, c2: bool, var_idx: bool| -> Vec<(u128, u128)> {
            let per = n / t;
            let mut pairs = Vec::with_capacity(n);
            for r in 0..t {
                for lvl in 0..per {
                    let raw = lvl * t + r;
                    let m = 100 + (if c2 { raw / 2 } else { raw }) as u128;
                    let x = if var_idx {
                        1_000 + u128::from((r * per + lvl) as u64)
                    } else {
                        m
                    };
                    pairs.push((m, x));
                }
            }
            for i in (per * t)..n {
                let m = 100 + (i as u128);
                let x = if var_idx { 1_000 + (i as u128) } else { m };
                pairs.push((m, x));
            }
            pairs
        };
        for &(label, c2, var_idx) in &[
            ("dense_teeth64", false, false),
            ("dense_teethc64c2_eq", true, false),
            ("dense_teethc64c2_var", true, true),
        ] {
            let lo_p = gen_dense_teeth(64, 8_192, c2, var_idx);
            let hi_p = gen_dense_teeth(64, 10_000, c2, var_idx);
            let (mut a_lo, i_lo) = make_arena_and_buf(&lo_p);
            let (mut a_hi, i_hi) = make_arena_and_buf(&hi_p);
            let mut b_lo = i_lo.clone();
            let mut b_hi = i_hi.clone();
            let mm_lo = lo_p.iter().map(|p| p.0).min().unwrap();
            let xm_lo = lo_p.iter().map(|p| p.0).max().unwrap();
            let mi_lo = lo_p.iter().map(|p| p.1).min().unwrap();
            let xi_lo = lo_p.iter().map(|p| p.1).max().unwrap();
            let mm_hi = hi_p.iter().map(|p| p.0).min().unwrap();
            let xm_hi = hi_p.iter().map(|p| p.0).max().unwrap();
            let mi_hi = hi_p.iter().map(|p| p.1).min().unwrap();
            let xi_hi = hi_p.iter().map(|p| p.1).max().unwrap();
            let mut ratios = Vec::with_capacity(ITERS);
            for iter in 0..=ITERS {
                let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                    b_lo.copy_from_slice(&i_lo);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_lo,
                        &mut b_lo,
                        &mut scratch,
                        mm_lo,
                        xm_lo,
                        mi_lo,
                        xi_lo,
                        !var_idx,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);

                    b_hi.copy_from_slice(&i_hi);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_hi,
                        &mut b_hi,
                        &mut scratch,
                        mm_hi,
                        xm_hi,
                        mi_hi,
                        xi_hi,
                        !var_idx,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    (d0, d1)
                } else {
                    b_hi.copy_from_slice(&i_hi);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_hi,
                        &mut b_hi,
                        &mut scratch,
                        mm_hi,
                        xm_hi,
                        mi_hi,
                        xi_hi,
                        !var_idx,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);

                    b_lo.copy_from_slice(&i_lo);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut a_lo,
                        &mut b_lo,
                        &mut scratch,
                        mm_lo,
                        xm_lo,
                        mi_lo,
                        xi_lo,
                        !var_idx,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    (d0, d1)
                };
                if iter > 0 {
                    ratios.push((dt_hi * 8_192 * 1_000) / (dt_lo * 10_000));
                }
            }
            ratios.sort_unstable();
            let med = ratios[MED];
            eprintln!(
                "R25-10 (#231) {label} 8192->10000 per_key={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_150,
                "R25-10 (#231) {label} 8192->10000 per_key={:.3}x > 1.150x",
                med as f64 / 1_000.0
            );
        }

        // R25-12 (#232): calibrated release timing guards for nudge (mutNG), low-bits (mutLB),
        // sparse_first (mutRF), sparse_cluster_last/cluster_cap removal (mutSCL/mutCC), and Eytzinger (mutEY).
        // Measured release distributions vs u40:
        // - arm64:
        //   n=8,000:  m1e6_u24 1.012x, clu65 1.577x..1.600x, outlier 1.718x..1.735x, pair64 1.229x..1.235x, clu48 1.192x..1.225x
        //   n=24,000: m1e6_u24 0.998x, clu65 1.381x..1.383x, outlier 1.114x..1.122x, pair64 0.946x..0.979x, clu48 1.029x..1.051x
        //   n=60,000: m1e6_u24 0.991x, clu65 1.257x..1.272x, outlier 1.127x..1.129x, pair64 0.857x..0.877x, clu48 1.045x..1.050x
        //   n=5,000:  clu48 1.208x..1.231x, pairg65 1.547x..1.559x
        // - x86_64 (R26-03): m1e6_u24 1.153x..1.184x; pair64 n=8,000 1.20x..1.30x, n=24,000 1.201x..1.461x
        //   (while mutNG causes 2.80x on pair64).
        for &(n, clu65_lim, outl_lim, p64_lim, clu48_lim) in &[
            (8_000_usize, 1_950_u128, 2_050_u128, 1_550_u128, 1_450_u128),
            (24_000_usize, 1_500_u128, 1_350_u128, 1_650_u128, 1_300_u128),
            (60_000_usize, 1_400_u128, 1_350_u128, 1_450_u128, 1_250_u128),
        ] {
            let u40 = gen_shape("u40", n);
            let m1e6_u24 = make_m1e6_u24(n);
            let med_m1e6 = run_paired_vs_u40(&m1e6_u24, &u40, &mut scratch);
            eprintln!(
                "R25-12 (#232) m1e6_u24 n={n}: vs_u40={:.3}x",
                med_m1e6 as f64 / 1_000.0
            );
            assert!(
                med_m1e6 <= 1_250,
                "R25-12 (#232) m1e6_u24 n={n}: vs_u40={:.3}x > 1.250x",
                med_m1e6 as f64 / 1_000.0
            );
            for &(shape, limit) in &[
                ("clu65", clu65_lim),
                ("outlier", outl_lim),
                ("pair64", p64_lim),
                ("clu48", clu48_lim),
            ] {
                let pairs = gen_shape(shape, n);
                let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                eprintln!(
                    "R25-12 (#232) {shape} n={n}: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= limit,
                    "R25-12 (#232) {shape} n={n}: vs_u40={:.3}x > {:.3}x",
                    med as f64 / 1_000.0,
                    limit as f64 / 1_000.0
                );
            }
        }
        {
            let u40 = gen_shape("u40", 5_000);
            for &(shape, limit) in &[("clu48", 1_450_u128), ("pairg65", 1_950_u128)] {
                let pairs = gen_shape(shape, 5_000);
                let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
                eprintln!(
                    "R25-12 (#232) {shape} n=5000: vs_u40={:.3}x",
                    med as f64 / 1_000.0
                );
                assert!(
                    med <= limit,
                    "R25-12 (#232) {shape} n=5000: vs_u40={:.3}x > {:.3}x",
                    med as f64 / 1_000.0,
                    limit as f64 / 1_000.0
                );
            }
        }

        // #232 feature-specific paired alternating-median timing guards:
        let run_paired_vs_ind = |label: &str,
                                 pairs: &[(u128, u128)],
                                 max_ratio: u128,
                                 sc: &mut MaterializeSortScratch| {
            let (mut arena, init_buf) = make_arena_and_buf(pairs);
            let mut buf = init_buf.clone();
            let mm = pairs.iter().map(|p| p.0).min().unwrap();
            let xm = pairs.iter().map(|p| p.0).max().unwrap();
            let mi = pairs.iter().map(|p| p.1).min().unwrap();
            let xi = pairs.iter().map(|p| p.1).max().unwrap();
            let all_eq = pairs.iter().all(|&(m, i)| m == i);
            // Warmup
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
            );
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
            let mut ratios = Vec::with_capacity(ITERS);
            for iter in 0..ITERS {
                let (dt_ss, dt_ind) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let d1 = t1.elapsed().as_nanos().max(1);
                    (d0, d1)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sort_small_mark_pairs_slice(&arena, &mut buf);
                    let d1 = t1.elapsed().as_nanos().max(1);
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena, &mut buf, sc, mm, xm, mi, xi, all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    (d0, d1)
                };
                ratios.push((dt_ss * 1_000) / dt_ind);
            }
            ratios.sort_unstable();
            let med = ratios[MED];
            eprintln!(
                "#232 {label} n={}: ss/indirect paired_med={:.3}x",
                pairs.len(),
                med as f64 / 1_000.0
            );
            assert!(
                med <= max_ratio,
                "#232 {label} n={}: ss/indirect paired_med={:.3}x > {:.3}x",
                pairs.len(),
                med as f64 / 1_000.0,
                max_ratio as f64 / 1_000.0
            );
        };
        // mutLB: m1e6_u22 n=24,000 & clu48_shl8 n=40,804 vs u40 (<= 1.250x; mutLB costs 1.89x..3.14x).
        for &(shape, n) in &[("m1e6_u22", 24_000_usize), ("clu48_shl8", 40_804)] {
            let u40 = gen_shape("u40", n);
            let pairs = gen_shape(shape, n);
            let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
            eprintln!(
                "#232 mutLB {shape} n={n}: vs_u40={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 1_250,
                "#232 mutLB {shape} n={n}: vs_u40={:.3}x > 1.250x",
                med as f64 / 1_000.0
            );
        }
        // mutNG: pair_skew30 n=24,000 vs u40 (<= 2.000x; arm64 ~1.63x) and vs indirect (<= 0.900x).
        {
            let u40 = gen_shape("u40", 24_000);
            let pairs = gen_shape("pair_skew30", 24_000);
            let med = run_paired_vs_u40(&pairs, &u40, &mut scratch);
            eprintln!(
                "#232 mutNG pair_skew30 n=24000: vs_u40={:.3}x",
                med as f64 / 1_000.0
            );
            assert!(
                med <= 2_000,
                "#232 mutNG pair_skew30 n=24000: vs_u40={:.3}x > 2.000x",
                med as f64 / 1_000.0
            );
            run_paired_vs_ind("mutNG pair_skew30", &pairs, 900, &mut scratch);
        }
        // mutRF: rf_5pass n=5,202 vs indirect (arm64 0.887x; without sparse_first it runs 5 radix passes ~2.24x slower).
        run_paired_vs_ind(
            "mutRF rf_5pass",
            &gen_shape("rf_5pass", 5_202),
            1_300,
            &mut scratch,
        );
        // mutSCL / mutCC removal guard: scl_hit n=2,000 & cc_reject n=4,000 stay fast on radix
        // (arm64 ss/indirect: scl_hit 0.418x, cc_reject 0.368x; sparse_cluster_last pdq misfire costs > 2x).
        run_paired_vs_ind(
            "mutSCL scl_hit",
            &gen_shape("scl_hit", 2_000),
            750,
            &mut scratch,
        );
        run_paired_vs_ind(
            "mutCC cc_reject",
            &gen_shape("cc_reject", 4_000),
            750,
            &mut scratch,
        );
        // mutEY: Eytzinger u64 (u40 n=100,000) & u128 (clu65 n=100,000) vs indirect (arm64 0.474x, 0.490x).
        run_paired_vs_ind("mutEY u40", &gen_shape("u40", 100_000), 800, &mut scratch);
        run_paired_vs_ind(
            "mutEY clu65",
            &gen_shape("clu65", 100_000),
            800,
            &mut scratch,
        );
    }
}
