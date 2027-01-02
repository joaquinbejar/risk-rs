use super::*;

#[test]
fn issue155_avl_tree_invariants_and_trending_anchor_stress() {
    let _read_guard = unit_perf_read_guard();
    // 1) Bit-packed MarkPairNode line_idx and balance factor round-trips.
    for line_id in [0_u32, 1, 1_000_000, LINE_IDX_MASK] {
        for bf in [-1_i8, 0, 1] {
            let mut node = MarkPairNode {
                mark: 42,
                index: 7,
                count: 3,
                line_idx_and_bf: line_id,
                avl_left: EMPTY_NODE,
                avl_right: EMPTY_NODE,
                avl_parent: EMPTY_NODE,
                bucket_prev: EMPTY_NODE,
                bucket_next: EMPTY_NODE,
            };
            node.set_bf(bf);
            assert_eq!(node.line_idx(), line_id);
            assert_eq!(node.bf(), bf);
        }
    }

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);

    let dummy_ord = RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 50,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };

    // 2) Ascending + Descending + 2-child deletions + collapse verification.
    for ascending in [true, false] {
        cache.rebuild(&[], &[dummy_ord], 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        oracle.insert((100, 100), 1);

        for step in 1..=256_u128 {
            let m = if ascending { 200 + step } else { 1_000 - step };
            let pair = (m, m);
            let _ = cache.posless_add_order(line_idx, pair, 1);
            *oracle.entry(pair).or_insert(0) += 1;
            if step <= 32 || step % 16 == 0 {
                validate_line_avl_state(&cache, line_idx, &oracle);
            }
        }

        // Explicitly delete root repeatedly (guaranteed 2-child deletions until <= 2 nodes).
        while oracle.len() > 2 {
            let root = cache.lines.posless_heap_root[line_idx];
            let r_node = cache.mark_pair_arena[root as usize];
            let key = (r_node.mark, r_node.index);
            let _ = cache.posless_remove_order(line_idx, key, false);
            let c = oracle.get_mut(&key).unwrap();
            *c -= 1;
            if *c == 0 {
                oracle.remove(&key);
            }
            validate_line_avl_state(&cache, line_idx, &oracle);
        }

        // Delete remaining pairs down to empty.
        let rem: Vec<(u128, u128)> = oracle.keys().copied().collect();
        for key in rem {
            let _ = cache.posless_remove_order(line_idx, key, false);
            oracle.remove(&key);
            validate_line_avl_state(&cache, line_idx, &oracle);
        }
        assert_eq!(cache.mark_pair_distinct_len, 0);
    }

    // 3) 10,000+ deterministic PRNG mixed inserts, multiplicity increments, 2-child/root/top deletes.
    cache.rebuild(&[], &[dummy_ord], 2);
    let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
    let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
    oracle.insert((100, 100), 1);
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    let mut live_keys: Vec<(u128, u128)> = vec![(100, 100)];

    for step in 0..10_500_u32 {
        rng = splitmix64(rng ^ u64::from(step));
        let do_insert = oracle.len() < 32 || (rng & 3) != 0 && oracle.len() < 400;
        if do_insert {
            let m = 1 + u128::from((rng >> 8) % 512);
            let idx = 1 + u128::from((rng >> 20) % 4);
            let pair = (m, idx);
            let _ = cache.posless_add_order(line_idx, pair, 1);
            let entry = oracle.entry(pair).or_insert(0);
            if *entry == 0 {
                live_keys.push(pair);
            }
            *entry += 1;
        } else {
            let key = match (rng >> 4) % 4 {
                0 => *oracle.keys().next_back().unwrap(), // top delete
                1 => {
                    let root = cache.lines.posless_heap_root[line_idx];
                    if root != EMPTY_NODE {
                        let rn = cache.mark_pair_arena[root as usize];
                        (rn.mark, rn.index)
                    } else {
                        *oracle.keys().next().unwrap()
                    }
                }
                _ => {
                    let pick = (rng as usize) % live_keys.len();
                    live_keys[pick]
                }
            };
            let _ = cache.posless_remove_order(line_idx, key, false);
            let c = oracle.get_mut(&key).unwrap();
            *c -= 1;
            if *c == 0 {
                oracle.remove(&key);
                let pos = live_keys.iter().position(|&k| k == key).unwrap();
                live_keys.swap_remove(pos);
            }
        }
        if step % 25 == 0 || oracle.len() <= 4 {
            validate_line_avl_state(&cache, line_idx, &oracle);
        }
    }
    validate_line_avl_state(&cache, line_idx, &oracle);

    // 4) Q6-style trending anchor churn on both position-less and positioned lines, plus q_lots != 0 fill deferral.
    let pos = PositionEntry {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 5,
        basis_quanta: 0,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let make_perp = |limit: u128, mark: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: limit,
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
    let anchor = make_perp(50, 10_000_000);
    let base_orders: Vec<RestingOrderExposure> =
        (0..500_usize).map(|_i| make_perp(50, 5_000_000)).collect();

    for (positioned, apply_anchor_after_rebuild) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let mut c = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        c.reserve_resting_capacity_with_mark_pairs(2_048, 2_048);
        let mut live = base_orders.clone();
        if positioned {
            if apply_anchor_after_rebuild {
                c.rebuild(&[pos], &live, 1);
                c.apply_order(&anchor).unwrap();
            } else {
                live.push(anchor);
                c.rebuild(&[pos], &live, 1);
            }
        } else if apply_anchor_after_rebuild {
            c.rebuild(&[], &live, 1);
            c.apply_order(&anchor).unwrap();
        } else {
            live.push(anchor);
            c.rebuild(&[], &live, 1);
        }
        if apply_anchor_after_rebuild {
            live.push(anchor);
        }

        let mut cur_mark = 4_999_999_u128;
        for step in 0..1_000_usize {
            let idx = (step * 37) % 500;
            c.remove_order(&live[idx]).unwrap();
            let new_ord = make_perp(50 + ((step % 13) as u128), cur_mark);
            cur_mark -= 1;
            c.apply_order(&new_ord).unwrap();
            live[idx] = new_ord;
        }
        let l_idx = c.lines.get_idx(InstrumentId(0)).unwrap();
        if apply_anchor_after_rebuild {
            // Uniform rebuild + off-mark anchor promotes in O(1) to the 2-node AVL tree on
            // both position-less and positioned lines (#158).
            assert_ne!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
            let mut exp = std::collections::BTreeMap::new();
            for o in &live {
                *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            validate_line_avl_state(&c, l_idx, &exp);
        } else {
            // Lazy mode stayed O(1) across falling churn while anchor remained untouched.
            assert_eq!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
            assert_eq!(
                c.lines.posless_top_pair[l_idx],
                (anchor.mark_price_ticks, anchor.index_price_ticks)
            );
            assert_eq!(c.lines.posless_top_count[l_idx], 1);
        }

        // Cancel anchor and check exact parity with fresh rebuild (AVL state when promoted or
        // position-less; deferred O(1) top_count == 0 only when removing unique lazy top on
        // a mixed-mark positioned line).
        c.remove_order(&anchor).unwrap();
        live.pop();
        if !positioned || apply_anchor_after_rebuild {
            let mut exp = std::collections::BTreeMap::new();
            for o in &live {
                *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            validate_line_avl_state(&c, l_idx, &exp);
        } else {
            assert_eq!(c.lines.posless_heap_root[l_idx], EMPTY_NODE);
            assert_eq!(c.lines.posless_top_count[l_idx], 0);
            assert_eq!(c.mark_pair_distinct_len, 0);
        }
        let mut fresh = IncrementalAccountCache::new(
            AccountId(3),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        if positioned {
            fresh.rebuild(&[pos], &live, 1);
        } else {
            fresh.rebuild(&[], &live, 1);
        }
        let cand = NewOrderInput {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 60,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 4_999_999,
            index_price_ticks: 4_999_999,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        assert_eq!(
            c.evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );

        // If positioned, transition back to position-less via remove_position and verify AVL tree + parity.
        if positioned {
            c.on_position(InstrumentId(0), 0).unwrap();
            c.remove_position(InstrumentId(0)).unwrap();
            let l_idx2 = c.lines.get_idx(InstrumentId(0)).unwrap();
            let mut exp = std::collections::BTreeMap::new();
            for o in &live {
                *exp.entry((o.mark_price_ticks, o.index_price_ticks))
                    .or_insert(0) += 1;
            }
            validate_line_avl_state(&c, l_idx2, &exp);
            fresh.rebuild(&[], &live, 1);
            assert_eq!(
                c.evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap(),
                fresh
                    .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap()
            );
        }
    }

    // 5) Fill-opened q_lots != 0 (pos_count == 0) promotes in O(1) on uniform book (#158),
    //    while unique-top removal on a mixed-mark q_lots != 0 rebuild still defers until
    //    closing fill.
    let mut q_cache = IncrementalAccountCache::new(
        AccountId(4),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    q_cache.reserve_resting_capacity_with_mark_pairs(64, 64);
    let buy_open = make_perp(80, 100);
    let sell_close = RestingOrderExposure {
        side: Side::Sell,
        limit_price_ticks: 120,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        ..buy_open
    };
    let extra_hi = make_perp(81, 105);
    let extra_lo = make_perp(82, 95);
    q_cache.rebuild(&[], &[buy_open, sell_close], 1);
    q_cache.on_fill(&buy_open, None, 1).unwrap(); // q_lots: 0 -> +1
    q_cache.apply_order(&extra_hi).unwrap();
    q_cache.apply_order(&extra_lo).unwrap();
    let q_line = q_cache.lines.get_idx(InstrumentId(0)).unwrap();
    assert_ne!(q_cache.lines.posless_heap_root[q_line], EMPTY_NODE);
    assert_eq!(q_cache.lines.posless_top_pair[q_line], (105, 105));
    assert_eq!(q_cache.mark_pair_distinct_len, 3);

    // Closing fill returns q_lots: 1 -> 0 -> deletes 100 in O(log D) & updates line mark to 105.
    q_cache.on_fill(&sell_close, None, 1).unwrap();
    assert_ne!(q_cache.lines.posless_heap_root[q_line], EMPTY_NODE);
    assert_eq!(q_cache.lines.posless_top_pair[q_line], (105, 105));
    assert_eq!(q_cache.lines.get_by_idx(q_line).mark_price_ticks, 105);

    // Mixed-mark rebuild with q_lots != 0 defers when removing unique top, then materializes on closing fill.
    let top_mix = make_perp(83, 110);
    q_cache.rebuild(&[], &[buy_open, sell_close, extra_hi, extra_lo, top_mix], 2);
    q_cache.on_fill(&buy_open, None, 1).unwrap(); // q_lots: 0 -> +1
    q_cache.remove_order(&top_mix).unwrap();
    let q_line_mix = q_cache.lines.get_idx(InstrumentId(0)).unwrap();
    assert_eq!(q_cache.lines.posless_heap_root[q_line_mix], EMPTY_NODE);
    assert_eq!(q_cache.lines.posless_top_count[q_line_mix], 0);
    assert_eq!(q_cache.mark_pair_distinct_len, 0);
    q_cache.on_fill(&sell_close, None, 1).unwrap();
    assert_ne!(q_cache.lines.posless_heap_root[q_line_mix], EMPTY_NODE);
    assert_eq!(q_cache.lines.posless_top_pair[q_line_mix], (105, 105));
    assert_eq!(q_cache.lines.get_by_idx(q_line_mix).mark_price_ticks, 105);

    let mut fresh_q = IncrementalAccountCache::new(
        AccountId(5),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    fresh_q.rebuild(&[], &[extra_hi, extra_lo], 1);
    let cand_q = NewOrderInput {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 85,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 105,
        index_price_ticks: 105,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    assert_eq!(
        q_cache
            .evaluate_cached(100_000_000, &cand_q, &ZeroFeeModel)
            .unwrap(),
        fresh_q
            .evaluate_cached(100_000_000, &cand_q, &ZeroFeeModel)
            .unwrap()
    );
}

pub(super) fn assert_freshly_materialized_bf_only_neg1_or_0(
    cache: &IncrementalAccountCache,
    node_idx: u32,
) {
    if node_idx == EMPTY_NODE {
        return;
    }
    let node = cache.mark_pair_arena[node_idx as usize];
    assert!(
        node.bf() == -1 || node.bf() == 0,
        "expected freshly materialized node bf in {{-1, 0}}, got {}",
        node.bf()
    );
    assert_freshly_materialized_bf_only_neg1_or_0(cache, node.avl_left);
    assert_freshly_materialized_bf_only_neg1_or_0(cache, node.avl_right);
}

#[test]
fn issue159_bottomup_avl_materialize_invariants() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let make_spot = |limit: u128, mark: u128, index: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: limit,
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

    let mut sizes: Vec<usize> = (2..=65).collect();
    sizes.push(1_000);
    sizes.push(10_000);

    for &d in &sizes {
        for pattern in 0..3_u8 {
            let mut orders: Vec<RestingOrderExposure> = Vec::with_capacity(d + d / 4);
            let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
            for i in 0..d {
                let key_idx = match pattern {
                    0 => i,
                    1 => d - 1 - i,
                    _ => ((i.wrapping_mul(2_654_435_761)) ^ (i >> 3)) % d,
                };
                let m = 100 + u128::try_from(key_idx).unwrap();
                let idx = 50 + u128::try_from(key_idx % 7).unwrap();
                let ord = make_spot(10 + u128::try_from(i % 19).unwrap(), m, idx);
                orders.push(ord);
                *oracle.entry((m, idx)).or_insert(0) += 1;
            }
            if pattern == 2 {
                // Add duplicates + ensure exact `d` distinct keys exist.
                for i in 0..d {
                    let m = 100 + u128::try_from(i).unwrap();
                    let idx = 50 + u128::try_from(i % 7).unwrap();
                    if !oracle.contains_key(&(m, idx)) {
                        let ord = make_spot(15, m, idx);
                        orders.push(ord);
                        *oracle.entry((m, idx)).or_insert(0) += 1;
                    }
                }
                let dup_m = 100_u128;
                let dup_idx = 50_u128;
                orders.push(make_spot(25, dup_m, dup_idx));
                *oracle.entry((dup_m, dup_idx)).or_insert(0) += 1;
            }

            let mut cache = IncrementalAccountCache::new(
                AccountId(1),
                FillSubsetSemantics::WorstCaseFillSubset,
                FeeTreatment::Adr0014,
                tiers.clone(),
            )
            .unwrap();
            cache.rebuild(&[], &orders, 1);
            let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
            cache.materialize_line_mark_heap(line_idx);
            assert!(cache.mark_pair_materialize_buf.is_empty());

            validate_line_avl_state(&cache, line_idx, &oracle);
            assert_freshly_materialized_bf_only_neg1_or_0(
                &cache,
                cache.lines.posless_heap_root[line_idx],
            );

            // Post-materialization mutations: insert above, middle, below, and remove top + root.
            if d <= 65 || d == 1_000 {
                let top_key = *oracle.keys().next_back().unwrap();
                let hi = make_spot(11, top_key.0 + 10, top_key.1 + 10);
                cache.apply_order(&hi).unwrap();
                *oracle
                    .entry((hi.mark_price_ticks, hi.index_price_ticks))
                    .or_insert(0) += 1;
                validate_line_avl_state(&cache, line_idx, &oracle);

                let mid_mark = 100 + u128::try_from(d / 2).unwrap();
                let mid = make_spot(12, mid_mark, 500);
                cache.apply_order(&mid).unwrap();
                *oracle
                    .entry((mid.mark_price_ticks, mid.index_price_ticks))
                    .or_insert(0) += 1;
                validate_line_avl_state(&cache, line_idx, &oracle);

                let lo = make_spot(13, 1, 1);
                cache.apply_order(&lo).unwrap();
                *oracle
                    .entry((lo.mark_price_ticks, lo.index_price_ticks))
                    .or_insert(0) += 1;
                validate_line_avl_state(&cache, line_idx, &oracle);

                cache.remove_order(&hi).unwrap();
                let c = oracle
                    .get_mut(&(hi.mark_price_ticks, hi.index_price_ticks))
                    .unwrap();
                *c -= 1;
                if *c == 0 {
                    oracle.remove(&(hi.mark_price_ticks, hi.index_price_ticks));
                }
                validate_line_avl_state(&cache, line_idx, &oracle);
            }
        }
    }

    // Dirty Known line materialize: stale orders collapse to synced mark + fresh off-mark orders.
    let pos = PositionEntry {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 2,
        basis_quanta: 0,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let base: Vec<RestingOrderExposure> = (0..16_u128)
        .map(|i| RestingOrderExposure {
            kind: InstrumentKind::LinearFutureOrPerp,
            limit_price_ticks: 50 + i,
            ..make_spot(50 + i, 100, 100)
        })
        .collect();
    let mut dirty_cache = IncrementalAccountCache::new(
        AccountId(2),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    dirty_cache.rebuild(&[pos], &base, 1);
    dirty_cache
        .on_mark_with_losses(InstrumentId(0), 200, 200, 0, 0)
        .unwrap();
    for i in 0..8_u128 {
        dirty_cache
            .apply_order(&RestingOrderExposure {
                kind: InstrumentKind::LinearFutureOrPerp,
                limit_price_ticks: 80 + i,
                ..make_spot(80 + i, 201 + i, 201 + i)
            })
            .unwrap();
    }
    let d_line = dirty_cache.lines.get_idx(InstrumentId(0)).unwrap();
    dirty_cache.materialize_line_mark_heap(d_line);
    let mut d_oracle = std::collections::BTreeMap::new();
    d_oracle.insert((200, 200), 16);
    for i in 0..8_u128 {
        d_oracle.insert((201 + i, 201 + i), 1);
    }
    validate_line_avl_state(&dirty_cache, d_line, &d_oracle);
    assert_freshly_materialized_bf_only_neg1_or_0(
        &dirty_cache,
        dirty_cache.lines.posless_heap_root[d_line],
    );
}

#[test]
fn issue166_three_tier_free_line_mark_heap_and_line_remove_invariants() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mk_pos = |inst: u64| PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 5,
        basis_quanta: 500,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let mk_ord = |inst: u64, mark: u128| RestingOrderExposure {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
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
    let check_sync = |cache: &IncrementalAccountCache| {
        let sum: usize = cache
            .lines
            .posless_heap_nodes
            .iter()
            .map(|&n| n as usize)
            .sum();
        assert_eq!(sum, cache.mark_pair_distinct_len);
    };

    // Tier 1: Single-line bulk memset reset (`line_nodes == mark_pair_distinct_len` and
    // `line_nodes * 16 >= mark_pair_buckets.len()`).
    {
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(&[mk_pos(0)], &[mk_ord(0, 100)], 1);
        for m in 101..164_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_eq!(cache.lines.posless_heap_nodes[l0], 64);
        assert_eq!(cache.mark_pair_distinct_len, 64);
        assert!(
            (cache.lines.posless_heap_nodes[l0] as usize) * 16 >= cache.mark_pair_buckets.len()
        );
        check_sync(&cache);

        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        assert_eq!(cache.mark_pair_distinct_len, 0);
        assert_eq!(cache.mark_pair_arena.len(), 0);
        assert_eq!(cache.mark_pair_free_head, EMPTY_NODE);
        assert!(cache.mark_pair_buckets.iter().all(|&b| b == EMPTY_NODE));
        check_sync(&cache);
    }

    // Tier 2: Single-line reserved dense sequential reset (`mark_pair_buckets.len() >> 16 * line_nodes`
    // and `mark_pair_arena.len() <= 2 * line_nodes`).
    {
        let mut cache = IncrementalAccountCache::new(
            AccountId(2),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
        cache.rebuild(&[mk_pos(0)], &[mk_ord(0, 100)], 1);
        for m in 101..132_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let n0 = cache.lines.posless_heap_nodes[l0] as usize;
        assert_eq!(n0, 32);
        assert_eq!(cache.mark_pair_distinct_len, 32);
        assert!(n0 * 16 < cache.mark_pair_buckets.len());
        assert!(cache.mark_pair_arena.len() <= n0 * 2);
        check_sync(&cache);

        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        assert_eq!(cache.mark_pair_distinct_len, 0);
        assert_eq!(cache.mark_pair_arena.len(), 0);
        assert_eq!(cache.mark_pair_free_head, EMPTY_NODE);
        assert!(cache.mark_pair_buckets.iter().all(|&b| b == EMPTY_NODE));
        check_sync(&cache);
    }

    // Tier 2.5a (Multi-line dense sequential arena scan): `line_nodes < mark_pair_distinct_len`
    // and `mark_pair_arena.len() <= 4 * line_nodes`. Freeing Line A leaves Line B's AVL tree,
    // `posless_heap_nodes[B]`, and `mark_pair_buckets` lookup & `BUCKET_HEAD_TAG` invariants
    // 100% intact across cancels/inserts, plus Tier 3 (sparse multi-line preorder unlink even
    // when `line_nodes * 16 >= mark_pair_buckets.len()`, and single-line sparse fallback), and
    // `LineTable::remove`.
    let validate_mark_pair_buckets = |cache: &IncrementalAccountCache| {
        let mut visited = 0_usize;
        for (b_idx, &head) in cache.mark_pair_buckets.iter().enumerate() {
            let mut cur = head;
            let mut prev = EMPTY_NODE;
            while cur != EMPTY_NODE {
                let node = cache.mark_pair_arena[cur as usize];
                assert_ne!(node.count, 0, "freed node reachable in bucket {b_idx}");
                if prev == EMPTY_NODE {
                    assert_eq!(
                        node.bucket_prev,
                        BUCKET_HEAD_TAG | (b_idx as u32),
                        "bucket head must carry BUCKET_HEAD_TAG | bucket_idx"
                    );
                } else {
                    assert_eq!(node.bucket_prev, prev);
                    assert_eq!(node.bucket_prev & BUCKET_HEAD_TAG, 0);
                }
                assert_eq!(
                    cache.find_mark_pair_node(
                        node.line_idx(),
                        node.mark,
                        node.index,
                        IncrementalAccountCache::mark_pair_hash(
                            node.line_idx(),
                            node.mark,
                            node.index,
                        ),
                    ),
                    Some(cur)
                );
                visited += 1;
                prev = cur;
                cur = node.bucket_next;
            }
        }
        assert_eq!(visited, cache.mark_pair_distinct_len);
    };

    {
        let mut cache = IncrementalAccountCache::new(
            AccountId(3),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(
            &[mk_pos(0), mk_pos(1)],
            &[mk_ord(0, 100), mk_ord(1, 200)],
            1,
        );
        let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
        expected_b.insert((200, 200), 1);

        for m in 101..140_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        for m in 201..235_u128 {
            cache.apply_order(&mk_ord(1, m)).unwrap();
            *expected_b.entry((m, m)).or_insert(0) += 1;
        }
        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
        assert_eq!(cache.lines.posless_heap_nodes[l0], 40);
        assert_eq!(cache.lines.posless_heap_nodes[l1], 35);
        assert_eq!(cache.mark_pair_distinct_len, 75);
        assert!(cache.mark_pair_arena.len() <= 40 * 4);
        check_sync(&cache);
        validate_mark_pair_buckets(&cache);

        // Free Line 0 via on_mark_with_losses (Tier 2.5a dense sequential arena scan).
        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        assert_eq!(cache.mark_pair_distinct_len, 35);
        check_sync(&cache);
        validate_mark_pair_buckets(&cache);
        validate_line_avl_state(&cache, l1, &expected_b);

        // Verify Line 1's mark_pair_buckets & AVL remain 100% intact across cancels and inserts.
        for m in [205_u128, 220, 234, 200] {
            cache.remove_order(&mk_ord(1, m)).unwrap();
            expected_b.remove(&(m, m));
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);
        }
        for m in [250_u128, 199, 221] {
            cache.apply_order(&mk_ord(1, m)).unwrap();
            *expected_b.entry((m, m)).or_insert(0) += 1;
            validate_mark_pair_buckets(&cache);
            validate_line_avl_state(&cache, l1, &expected_b);
        }

        // Re-insert distinct marks on Line 0, then cancel all Line 0 orders and close its
        // position completely (triggers `LineTable::remove` and slot reuse).
        for m in 101..115_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        assert_eq!(cache.lines.posless_heap_nodes[l0], 15);
        check_sync(&cache);
        for m in 101..115_u128 {
            cache.remove_order(&mk_ord(0, m)).unwrap();
        }
        for _ in 0..40 {
            cache.remove_order(&mk_ord(0, 100)).unwrap();
        }
        cache.remove_position(InstrumentId(0)).unwrap();
        assert!(cache.lines.get_idx(InstrumentId(0)).is_none());
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        validate_mark_pair_buckets(&cache);
        validate_line_avl_state(&cache, l1, &expected_b);
        check_sync(&cache);

        // Re-open InstrumentId(0) to exercise `free_slots` reuse in `LineTable`.
        cache.on_position_entry(&mk_pos(0)).unwrap();
        let l0_reused = cache.lines.get_idx(InstrumentId(0)).unwrap();
        assert_eq!(l0_reused, l0);
        assert_eq!(cache.lines.posless_heap_nodes[l0_reused], 0);
        cache.remove_position(InstrumentId(0)).unwrap();

        // Now Line 1 is the only line with mark-pair nodes, while arena.len() > 2 * line_nodes
        // (sparse arena after freeing Line 0's 40 nodes earlier). Freeing Line 1 exercises
        // Tier 3 single-line sparse fallback cleanly back to 0!
        cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
        assert!(
            cache.mark_pair_arena.len()
                > (cache.lines.posless_heap_nodes[l1] as usize).saturating_mul(2)
        );
        cache
            .on_mark_with_losses(InstrumentId(1), 200, 200, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l1], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l1], 0);
        assert_eq!(cache.mark_pair_distinct_len, 0);
        validate_mark_pair_buckets(&cache);
        check_sync(&cache);
    }

    // Tier 3 (Multi-line sparse preorder unlink even when `line_nodes * 16 >= buckets.len()`):
    // `line_nodes < mark_pair_distinct_len` and `arena.len() > 4 * line_nodes`.
    {
        let mut cache = IncrementalAccountCache::new(
            AccountId(4),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(
            &[mk_pos(0), mk_pos(1)],
            &[mk_ord(0, 100), mk_ord(1, 500)],
            1,
        );
        let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
        expected_b.insert((500, 500), 1);
        for m in 501..520_u128 {
            cache.apply_order(&mk_ord(1, m)).unwrap();
            *expected_b.entry((m, m)).or_insert(0) += 1;
        }
        // Grow arena to > 200 slots (`buckets.len() == 512`), then remove 165 distinct marks on
        // Line 0 so `l0_nodes == 35` (`35 * 4 = 140 < arena.len()`, `35 * 16 = 560 >= 512`).
        for m in 101..300_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        for m in 135..300_u128 {
            cache.remove_order(&mk_ord(0, m)).unwrap();
        }
        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
        let n0 = cache.lines.posless_heap_nodes[l0] as usize;
        assert_eq!(n0, 35);
        assert_eq!(cache.lines.posless_heap_nodes[l1], 20);
        assert_eq!(cache.mark_pair_distinct_len, 55);
        assert!(cache.mark_pair_arena.len() > n0 * 4);
        assert!(n0 * 16 >= cache.mark_pair_buckets.len());
        validate_mark_pair_buckets(&cache);

        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        assert_eq!(cache.mark_pair_distinct_len, 20);
        check_sync(&cache);
        validate_mark_pair_buckets(&cache);
        validate_line_avl_state(&cache, l1, &expected_b);

        // Verify Line 1 stays 100% intact across removes and inserts after Tier 3 preorder unlink.
        cache.remove_order(&mk_ord(1, 505)).unwrap();
        expected_b.remove(&(505, 505));
        cache.apply_order(&mk_ord(1, 600)).unwrap();
        *expected_b.entry((600, 600)).or_insert(0) += 1;
        validate_mark_pair_buckets(&cache);
        validate_line_avl_state(&cache, l1, &expected_b);
    }

    // Tier 3 (Multi-line sparse preorder unlink):
    // `line_nodes < mark_pair_distinct_len`, `arena.len() > 4 * line_nodes`, and
    // `line_nodes * 16 < mark_pair_buckets.len()`.
    {
        let mut cache = IncrementalAccountCache::new(
            AccountId(5),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers,
        )
        .unwrap();
        cache.reserve_resting_capacity_with_mark_pairs(4_096, 4_096);
        cache.rebuild(
            &[mk_pos(0), mk_pos(1)],
            &[mk_ord(0, 100), mk_ord(1, 200)],
            1,
        );
        let mut expected_b = std::collections::BTreeMap::<(u128, u128), u64>::new();
        expected_b.insert((200, 200), 1);
        for m in 201..250_u128 {
            cache.apply_order(&mk_ord(1, m)).unwrap();
            *expected_b.entry((m, m)).or_insert(0) += 1;
        }
        for m in 101..110_u128 {
            cache.apply_order(&mk_ord(0, m)).unwrap();
        }
        let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
        let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
        let n0 = cache.lines.posless_heap_nodes[l0] as usize;
        assert_eq!(n0, 10);
        assert_eq!(cache.lines.posless_heap_nodes[l1], 50);
        assert_eq!(cache.mark_pair_distinct_len, 60);
        assert!(cache.mark_pair_arena.len() > n0 * 4);
        assert!(n0 * 16 < cache.mark_pair_buckets.len());
        validate_mark_pair_buckets(&cache);

        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        assert_eq!(cache.lines.posless_heap_root[l0], EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[l0], 0);
        assert_eq!(cache.mark_pair_distinct_len, 50);
        check_sync(&cache);
        validate_mark_pair_buckets(&cache);
        validate_line_avl_state(&cache, l1, &expected_b);
    }
}

#[test]
fn issue166_bucket_head_tag_unlink_and_rehash_invariants() {
    let _read_guard = unit_perf_read_guard();
    const {
        assert!(BUCKET_HEAD_TAG == (1_u32 << 31));
        assert!(MAX_RESERVABLE_NODES <= (1_usize << 29));
        assert!(BUCKET_HEAD_TAG != EMPTY_NODE);
        assert!((BUCKET_HEAD_TAG | ((1_u32 << 30) - 1)) != EMPTY_NODE);
    }

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(10),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    let mk_pos = |inst: u64| PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 5,
        basis_quanta: 500,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let mk_ord = |inst: u64, mark: u128| RestingOrderExposure {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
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

    cache.rebuild(
        &[mk_pos(0), mk_pos(1)],
        &[mk_ord(0, 100), mk_ord(1, 200)],
        1,
    );
    // Insert 95 distinct pairs across 128 initial buckets (load < 0.75, no rehash yet),
    // guaranteeing multi-node collision chains via pigeonhole / birthday paradox.
    let mut expected_0 = std::collections::BTreeMap::<(u128, u128), u64>::new();
    expected_0.insert((100, 100), 1);
    for m in 101..155_u128 {
        cache.apply_order(&mk_ord(0, m)).unwrap();
        *expected_0.entry((m, m)).or_insert(0) += 1;
    }
    let mut expected_1 = std::collections::BTreeMap::<(u128, u128), u64>::new();
    expected_1.insert((200, 200), 1);
    for m in 201..240_u128 {
        cache.apply_order(&mk_ord(1, m)).unwrap();
        *expected_1.entry((m, m)).or_insert(0) += 1;
    }
    assert_eq!(cache.mark_pair_buckets.len(), INITIAL_RESTING_BUCKETS);

    let verify_buckets = |c: &IncrementalAccountCache| {
        let mut count = 0_usize;
        for (b_idx, &head) in c.mark_pair_buckets.iter().enumerate() {
            let mut cur = head;
            let mut prev = EMPTY_NODE;
            while cur != EMPTY_NODE {
                let n = c.mark_pair_arena[cur as usize];
                assert_ne!(n.count, 0);
                if prev == EMPTY_NODE {
                    assert_eq!(n.bucket_prev, BUCKET_HEAD_TAG | (b_idx as u32));
                } else {
                    assert_eq!(n.bucket_prev, prev);
                    assert_eq!(n.bucket_prev & BUCKET_HEAD_TAG, 0);
                }
                let h = IncrementalAccountCache::mark_pair_hash(n.line_idx(), n.mark, n.index);
                assert_eq!((h as usize) & (c.mark_pair_buckets.len() - 1), b_idx);
                assert_eq!(
                    c.find_mark_pair_node(n.line_idx(), n.mark, n.index, h),
                    Some(cur)
                );
                count += 1;
                prev = cur;
                cur = n.bucket_next;
            }
        }
        assert_eq!(count, c.mark_pair_distinct_len);
    };
    verify_buckets(&cache);

    // Find a bucket chain with >= 3 nodes and remove middle, tail, and head orders in sequence.
    let mut long_chain_keys = None;
    for &head in &cache.mark_pair_buckets {
        let mut chain = Vec::new();
        let mut cur = head;
        while cur != EMPTY_NODE {
            let n = cache.mark_pair_arena[cur as usize];
            chain.push((cur, n.line_idx(), n.mark));
            cur = n.bucket_next;
        }
        if chain.len() >= 3 {
            long_chain_keys = Some(chain);
            break;
        }
    }
    let chain = long_chain_keys.expect("95 nodes in 128 buckets must produce a >=3-node chain");
    let mid = chain[1];
    let tail = *chain.last().unwrap();
    let head = chain[0];

    let remove_and_check =
        |c: &mut IncrementalAccountCache,
         e0: &mut std::collections::BTreeMap<(u128, u128), u64>,
         e1: &mut std::collections::BTreeMap<(u128, u128), u64>,
         inst_idx: u32,
         mark: u128,
         freed_slot: u32| {
            let inst =
                c.lines.active_lines.iter().copied().find(|&id| {
                    c.lines.get_idx(InstrumentId(id as u64)) == Some(inst_idx as usize)
                });
            let _ = inst;
            let inst_id = if inst_idx == 0 { 0 } else { 1 };
            c.remove_order(&mk_ord(inst_id, mark)).unwrap();
            if inst_id == 0 {
                e0.remove(&(mark, mark));
            } else {
                e1.remove(&(mark, mark));
            }
            assert_eq!(c.mark_pair_arena[freed_slot as usize].count, 0);
            assert_eq!(
                c.mark_pair_arena[freed_slot as usize].bucket_prev,
                EMPTY_NODE
            );
            verify_buckets(c);
        };

    // 1) Unlink middle node.
    remove_and_check(
        &mut cache,
        &mut expected_0,
        &mut expected_1,
        mid.1,
        mid.2,
        mid.0,
    );
    // 2) Unlink tail node.
    remove_and_check(
        &mut cache,
        &mut expected_0,
        &mut expected_1,
        tail.1,
        tail.2,
        tail.0,
    );
    // 3) Unlink head node (new head inherits BUCKET_HEAD_TAG | bucket_idx).
    remove_and_check(
        &mut cache,
        &mut expected_0,
        &mut expected_1,
        head.1,
        head.2,
        head.0,
    );

    // Also find and unlink a sole node in a 1-node bucket.
    let sole = cache
        .mark_pair_buckets
        .iter()
        .copied()
        .find(|&h| h != EMPTY_NODE && cache.mark_pair_arena[h as usize].bucket_next == EMPTY_NODE)
        .expect("expected a single-node bucket");
    let sole_node = cache.mark_pair_arena[sole as usize];
    remove_and_check(
        &mut cache,
        &mut expected_0,
        &mut expected_1,
        sole_node.line_idx(),
        sole_node.mark,
        sole,
    );

    // Trigger rehash from 128 -> 256 -> 512 buckets and verify all BUCKET_HEAD_TAG invariants.
    for m in 1000..1220_u128 {
        cache.apply_order(&mk_ord(0, m)).unwrap();
        *expected_0.entry((m, m)).or_insert(0) += 1;
    }
    assert!(cache.mark_pair_buckets.len() >= 512);
    verify_buckets(&cache);

    let l0 = cache.lines.get_idx(InstrumentId(0)).unwrap();
    let l1 = cache.lines.get_idx(InstrumentId(1)).unwrap();
    validate_line_avl_state(&cache, l0, &expected_0);
    validate_line_avl_state(&cache, l1, &expected_1);
}
