//! Regression tests for Round-3 `risk-rs` cache, oracle, and tier-table fixes:
//! - #33: `MarginRsOracle` zero-alloc per-line tiered evaluation matching `TieredLinearIm`.
//! - #45: `IncrementalAccountCache` candidate mark move on lines with resting orders patches only that line.
//! - #62: `ack_state_version` + incremental `tracked_positions_hash` across mutators.
//! - #63: `LinearTierTable::compute_margins_inner` fast single-division `u128` path + split/u256 fallback parity.

use risk_rs::{
    AccountId, FeeModel, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
    InstrumentKind, LinearMarginTier, LinearTierTable, NewOrderInput, PositionEntry,
    ProportionalFeeModel, RejectReason, RestingOrderExposure, Side, ZeroFeeModel,
    compute_order_risk_terms,
};

fn perp(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
    NewOrderInput {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    }
}

fn pos(inst: u64, lots: i64, mark: u128) -> PositionEntry {
    PositionEntry {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: lots,
        basis_quanta: 0,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }
}

fn resting_with_fee(
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> RestingOrderExposure {
    let (fl, rl, res, _, _) = compute_order_risk_terms(
        InstrumentId(inst),
        InstrumentKind::LinearFutureOrPerp,
        side,
        qty,
        limit,
        mark,
        mark,
        1,
        1,
        1,
        1,
        fee_treatment,
        fee_model,
    )
    .unwrap();
    RestingOrderExposure {
        instrument_id: InstrumentId(inst),
        kind: InstrumentKind::LinearFutureOrPerp,
        side,
        qty_lots: qty,
        limit_price_ticks: limit,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: fl,
        raw_loss_quanta: rl,
        res_excluded: false,
        res_quanta: res,
    }
}

fn resting(
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    fee_treatment: FeeTreatment,
) -> RestingOrderExposure {
    resting_with_fee(inst, side, qty, limit, mark, fee_treatment, &ZeroFeeModel)
}

fn new_cache(
    sem: FillSubsetSemantics,
    fee: FeeTreatment,
    cash_quantum: u128,
) -> IncrementalAccountCache {
    IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee,
        LinearTierTable::flat(1_000, 500, cash_quantum).unwrap(),
    )
    .unwrap()
}

#[test]
fn issue45_p5b_candidate_mark_move_on_line_with_resting_orders_patches_single_line() {
    // Exact R3P-04 / P5b scenario:
    // 100 positions (10 lots, mark 100), 100 resting buys (5 @ 100, one per instrument),
    // host slices and state_version unchanged; candidate buy 5 @ 100 on inst 0 carrying mark 101.
    let positions: Vec<PositionEntry> = (0..100_u64).map(|i| pos(i, 10, 100)).collect();
    let resting_orders: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|i| resting(i, Side::Buy, 5, 100, 100, FeeTreatment::RestingFeesIncluded))
        .collect();

    // Reference at mark 101 on inst 0:
    // inst 0 has (10 + 5 + 5) * 101 * 10% = 202; 99 other lines have 15 * 100 * 10% = 150.
    // Total = 99 * 150 + 202 = 15_052.
    let mut truth_positions = positions.clone();
    truth_positions[0].mark_price_ticks = 101;
    truth_positions[0].index_price_ticks = 101;
    let mut truth_resting = resting_orders.clone();
    truth_resting[0] = resting(0, Side::Buy, 5, 100, 101, FeeTreatment::RestingFeesIncluded);
    let cand_101 = perp(0, Side::Buy, 5, 100, 101);
    let mut truth_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let expected_101 = truth_cache
        .evaluate_candidate(
            1_000_000,
            &truth_positions,
            &truth_resting,
            &cand_101,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(expected_101, (true, 1_000_000, 15_052));

    // 1) Non-versioned `evaluate_candidate`:
    // Even on the very first call (before explicit rebuild), candidate mark 101 must win.
    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let first = cache
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand_101,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(first, expected_101);
    assert_eq!(cache.stats().builds, 1);

    // Repeating with mark 101 (host slices still at mark 100) must be an O(1) hit (0 builds, 0 deferred).
    let builds_after_first = cache.stats().builds;
    let deferred_after_first = cache.stats().deferred;
    let second = cache
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand_101,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(second, expected_101);
    assert_eq!(cache.stats().builds, builds_after_first);
    assert_eq!(cache.stats().deferred, deferred_after_first);

    // Oscillating candidate mark 100 <-> 101 on inst 0 with resting orders (slices unchanged)
    // must NEVER trigger a full rebuild.
    for step in 0..200_u128 {
        let m = if step % 2 == 0 { 100 } else { 101 };
        let cand = perp(0, Side::Buy, 5, 100, m);
        let res = cache
            .evaluate_candidate(
                1_000_000,
                &positions,
                &resting_orders,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let exp_req = if m == 100 { 15_050 } else { 15_052 };
        assert_eq!(res, (true, 1_000_000, exp_req));
    }
    assert_eq!(
        cache.stats().builds,
        builds_after_first,
        "candidate mark move with resting orders must patch single line without full rebuild"
    );

    // 2) Non-versioned `evaluate_candidate` when host slices ALSO update inst 0's mark & losses (n3d):
    let mut slice_positions = positions.clone();
    let mut slice_resting = resting_orders.clone();
    let mut n3d_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    n3d_cache.rebuild(&slice_positions, &slice_resting, 0);
    for step in 0..200_u128 {
        let m = if step % 2 == 0 { 101 } else { 100 };
        slice_positions[0].mark_price_ticks = m;
        slice_positions[0].index_price_ticks = m;
        slice_resting[0] = resting(0, Side::Buy, 5, 100, m, FeeTreatment::RestingFeesIncluded);
        let cand = perp(0, Side::Buy, 5, 100, m);
        let res = n3d_cache
            .evaluate_candidate(
                1_000_000,
                &slice_positions,
                &slice_resting,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let exp_req = if m == 100 { 15_050 } else { 15_052 };
        assert_eq!(res, (true, 1_000_000, exp_req));
    }
    assert_eq!(
        n3d_cache.stats().builds,
        1,
        "host slice single-line mark+resting update must not trigger full rebuild"
    );

    // 3) Versioned `evaluate_candidate_versioned` with resting orders on inst 0:
    let mut v_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let v_first = v_cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            7,
            &cand_101,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(v_first, expected_101);
    assert_eq!(v_cache.stats().builds, 1);

    for step in 0..200_u128 {
        let m = if step % 2 == 0 { 100 } else { 101 };
        let cand = perp(0, Side::Buy, 5, 100, m);
        let res = v_cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting_orders,
                7,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let exp_req = if m == 100 { 15_050 } else { 15_052 };
        assert_eq!(res, (true, 1_000_000, exp_req));
    }
    assert_eq!(
        v_cache.stats().builds,
        1,
        "versioned candidate mark move with resting orders must not rebuild"
    );
}

#[test]
fn issue45_reprices_adverse_resting_order_losses_with_fees_and_all_orders_filled() {
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    // Inst 0: q = 10 @ mark 100, resting Buy 5 @ limit 105 (adverse loss + fee at mark 100).
    // When candidate moves mark to 102, resting buy's loss shrinks (5*(105-102)=15 instead of 25).
    let positions = vec![pos(0, 10, 100), pos(1, 10, 100)];
    let resting_orders = vec![
        resting_with_fee(
            0,
            Side::Buy,
            5,
            105,
            100,
            FeeTreatment::RestingFeesIncluded,
            &fee_model,
        ),
        resting_with_fee(
            1,
            Side::Sell,
            5,
            95,
            100,
            FeeTreatment::RestingFeesIncluded,
            &fee_model,
        ),
    ];

    let mut truth_pos = positions.clone();
    truth_pos[0].mark_price_ticks = 102;
    truth_pos[0].index_price_ticks = 102;
    let mut truth_rest = resting_orders.clone();
    truth_rest[0] = resting_with_fee(
        0,
        Side::Buy,
        5,
        105,
        102,
        FeeTreatment::RestingFeesIncluded,
        &fee_model,
    );
    let cand = perp(0, Side::Buy, 2, 102, 102);

    let mut truth = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    truth.rebuild(&truth_pos, &truth_rest, 1);
    let exp = truth
        .evaluate_candidate_versioned(
            1_000_000,
            &truth_pos,
            &truth_rest,
            1,
            &cand,
            &fee_model,
            None,
        )
        .unwrap();

    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    cache.rebuild(&positions, &resting_orders, 1);
    let got_v = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            1,
            &cand,
            &fee_model,
            None,
        )
        .unwrap();
    assert_eq!(got_v, exp);
    assert_eq!(cache.stats().builds, 1);

    let mut cache_h = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    cache_h.rebuild(&positions, &resting_orders, 1);
    let got_h = cache_h
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand,
            &fee_model,
            None,
        )
        .unwrap();
    assert_eq!(got_h, exp);
    assert_eq!(cache_h.stats().builds, 1);

    // Also verify AllOrdersFilled + Adr0014 parity when candidate moves mark on a line with resting orders.
    let mut aof_pos = positions.clone();
    let aof_rest = vec![resting_with_fee(
        0,
        Side::Buy,
        5,
        105,
        100,
        FeeTreatment::Adr0014,
        &fee_model,
    )];
    let mut aof_truth_pos = aof_pos.clone();
    aof_truth_pos[0].mark_price_ticks = 102;
    aof_truth_pos[0].index_price_ticks = 102;
    let aof_truth_rest = vec![resting_with_fee(
        0,
        Side::Buy,
        5,
        105,
        102,
        FeeTreatment::Adr0014,
        &fee_model,
    )];
    let mut aof_truth = new_cache(
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        1,
    );
    let exp_aof = aof_truth
        .evaluate_candidate_versioned(
            1_000_000,
            &aof_truth_pos,
            &aof_truth_rest,
            1,
            &cand,
            &fee_model,
            None,
        )
        .unwrap();

    let mut aof_cache = new_cache(
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        1,
    );
    aof_cache.rebuild(&aof_pos, &aof_rest, 1);
    let got_aof = aof_cache
        .evaluate_candidate_versioned(1_000_000, &aof_pos, &aof_rest, 1, &cand, &fee_model, None)
        .unwrap();
    assert_eq!(got_aof, exp_aof);
    assert_eq!(aof_cache.stats().builds, 1);
    aof_pos[0].mark_price_ticks = 102;
    aof_pos[0].index_price_ticks = 102;
    let mut aof_h = new_cache(
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        1,
    );
    aof_h.rebuild(&positions, &aof_rest, 1);
    let got_aof_h = aof_h
        .evaluate_candidate(1_000_000, &aof_pos, &aof_rest, &cand, &fee_model, None)
        .unwrap();
    assert_eq!(got_aof_h, exp_aof);
    assert_eq!(aof_h.stats().builds, 1);
}

#[test]
fn issue62_p5c_p5d_mutators_preserve_version_ack_and_incremental_pos_hash() {
    // P5c: 100 positions, 100 resting orders; apply_order / remove_order + evaluate_candidate_versioned.
    let mut positions: Vec<PositionEntry> = (0..100_u64).map(|i| pos(i, 10, 100)).collect();
    let mut resting_orders: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|i| resting(i, Side::Buy, 5, 100, 100, FeeTreatment::RestingFeesIncluded))
        .collect();

    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    cache.rebuild(&positions, &resting_orders, 1);
    assert_eq!(cache.stats().builds, 1);
    assert_eq!(cache.stats().deferred, 0);

    let cand = perp(0, Side::Buy, 1, 100, 100);
    let extra_ord = resting(0, Side::Buy, 2, 100, 100, FeeTreatment::RestingFeesIncluded);

    // 1) Same state_version across apply_order + evaluate_candidate_versioned + remove_order: 0 rebuilds.
    for _ in 0..100 {
        cache.apply_order(&extra_ord).unwrap();
        let res_with = cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting_orders,
                1,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(res_with, (true, 1_000_000, 15_030));

        cache.remove_order(&extra_ord).unwrap();
        let res_without = cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting_orders,
                1,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(res_without, (true, 1_000_000, 15_010));
    }
    assert_eq!(cache.stats().builds, 1);
    assert_eq!(cache.stats().deferred, 0);

    // 2) Host bumps state_version per mutation and calls `ack_state_version(v)`: 0 rebuilds.
    let mut ver = 1_u64;
    for step in 0..50_i64 {
        ver += 1;
        let new_lots = 10 + (step % 5);
        positions[0].position_lots = new_lots;
        cache.on_position(InstrumentId(0), new_lots).unwrap();
        cache.ack_state_version(ver);

        let res_v = cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting_orders,
                ver,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();

        let mut truth = new_cache(
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            1,
        );
        let expected = truth
            .evaluate_candidate(
                1_000_000,
                &positions,
                &resting_orders,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(res_v, expected);

        // Also verify P5d hashed path (`evaluate_candidate` after `on_position`): 0 rebuilds!
        let res_h = cache
            .evaluate_candidate(
                1_000_000,
                &positions,
                &resting_orders,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(res_h, expected);
    }
    assert_eq!(cache.stats().builds, 1);
    assert_eq!(cache.stats().deferred, 0);

    // 3) `on_position_entry`, `on_fill`, `on_mark` (no resting orders), `on_mark_with_losses`
    // all preserve version and update `tracked_positions_hash` incrementally.
    let mut pos_200 = pos(200, 7, 100);
    positions.push(pos_200);
    cache.on_position_entry(&pos_200).unwrap();
    ver += 1;
    cache.ack_state_version(ver);
    let r_pe_v = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            ver,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    let r_pe_h = cache
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(r_pe_v, r_pe_h);
    assert_eq!(cache.stats().builds, 1);

    // `on_mark` on instrument 200 (no resting orders) -> 0 rebuilds in both paths.
    pos_200.mark_price_ticks = 110;
    pos_200.index_price_ticks = 110;
    *positions.last_mut().unwrap() = pos_200;
    cache.on_mark(InstrumentId(200), 110, 110).unwrap();
    ver += 1;
    cache.ack_state_version(ver);
    let r_m_v = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            ver,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    let r_m_h = cache
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(r_m_v, r_m_h);
    assert_eq!(cache.stats().builds, 1);

    // `on_fill` partial fill on instrument 0 (5 -> 3 remaining, position increases by 2).
    let old_ord = resting_orders[0];
    let rem_ord = resting(0, Side::Buy, 3, 100, 100, FeeTreatment::RestingFeesIncluded);
    resting_orders[0] = rem_ord;
    positions[0].position_lots += 2;
    cache.on_fill(&old_ord, Some(&rem_ord), 2).unwrap();
    ver += 1;
    cache.ack_state_version(ver);
    let r_f_v = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            ver,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    let r_f_h = cache
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(r_f_v, r_f_h);
    assert_eq!(cache.stats().builds, 1);

    // `on_mark_with_losses` on instrument 1 (has resting order).
    positions[1].mark_price_ticks = 90;
    positions[1].index_price_ticks = 90;
    let updated_rest_1 = resting(1, Side::Buy, 5, 100, 90, FeeTreatment::RestingFeesIncluded);
    resting_orders[1] = updated_rest_1;
    cache
        .on_mark_with_losses(
            InstrumentId(1),
            90,
            90,
            updated_rest_1.frag_loss_quanta,
            updated_rest_1.raw_loss_quanta.max(0),
        )
        .unwrap();
    ver += 1;
    cache.ack_state_version(ver);
    let r_mwl_v = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            ver,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    let mut truth_end = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let exp_end = truth_end
        .evaluate_candidate(
            1_000_000,
            &positions,
            &resting_orders,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(r_mwl_v, exp_end);
    assert_eq!(cache.stats().builds, 1);

    // Unacked state_version bump MUST still trigger rebuild cleanly.
    let _ = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting_orders,
            ver + 1,
            &cand,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(cache.stats().builds, 2);

    // `on_mark` on a line with resting orders (stale_lines_count > 0) still fails closed on
    // `evaluate_cached` until `on_mark_with_losses` clears staleness.
    cache.on_mark(InstrumentId(1), 95, 95).unwrap();
    assert_eq!(
        cache.evaluate_cached(1_000_000, &cand, &ZeroFeeModel),
        Err(RejectReason::InvalidState)
    );
}

#[test]
fn issue63_linear_tier_table_fast_u128_and_split_u256_exact_parity() {
    // 5-tier 18-dp schedule matching BENCHMARKS / R3P-09 p7 shape.
    let scale_18 = 10_u128.pow(18);
    let tiers_5 = vec![
        LinearMarginTier {
            floor_notional: 0,
            im_bps: 500,
            mm_bps: 250,
        },
        LinearMarginTier {
            floor_notional: 100_000,
            im_bps: 1_000,
            mm_bps: 500,
        },
        LinearMarginTier {
            floor_notional: 500_000,
            im_bps: 1_500,
            mm_bps: 750,
        },
        LinearMarginTier {
            floor_notional: 2_000_000,
            im_bps: 2_000,
            mm_bps: 1_000,
        },
        LinearMarginTier {
            floor_notional: 10_000_000,
            im_bps: 3_000,
            mm_bps: 1_500,
        },
    ];
    let table_q1 = LinearTierTable::new(tiers_5.clone(), 1).unwrap();
    let table_q100 = LinearTierTable::new(tiers_5.clone(), 100).unwrap();
    let flat_q1 = LinearTierTable::flat(1_000, 500, 1).unwrap();

    // 1) Flat den=1 fast path:
    assert_eq!(
        flat_q1.margin_for_lots(10, 105, 1, 1, 1).unwrap(),
        (105, 53)
    );
    assert_eq!(flat_q1.im_for_lots(10, 105, 1, 1, 1).unwrap(), 105);

    // 2) 5 tiers, den=3, raw ~ 6.5e22 (in fast u128 path):
    // 1_000_000 * 65_000_000 * 1 / 3 = 21_666_666_666_666.666... (crosses all 5 tiers).
    let (im_fast, mm_fast) = table_q1
        .margin_for_lots(1_000_000, 65_000_000_000_000_000, 1, 1, 3)
        .unwrap();
    assert_eq!(
        table_q1
            .im_for_lots(1_000_000, 65_000_000_000_000_000, 1, 1, 3)
            .unwrap(),
        im_fast
    );
    // Exact manual check:
    // raw = 6.5e22, q_n = 21_666_666_666_666, r_n = 2.
    // slices (times 3):
    //   [0, 100_000] @ 500 -> 100_000 * 3 * 500 = 150_000_000
    //   [100_000, 500_000] @ 1000 -> 400_000 * 3 * 1000 = 1_200_000_000
    //   [500_000, 2_000_000] @ 1500 -> 1_500_000 * 3 * 1500 = 6_750_000_000
    //   [2_000_000, 10_000_000] @ 2000 -> 8_000_000 * 3 * 2000 = 48_000_000_000
    //   [10_000_000, 6.5e22/3] @ 3000 -> (6.5e22 - 30_000_000) * 3000 = 195e24 - 90_000_000_000
    // Sum im_num = 195_000_000_000_000_000_000_000_000 - 33_900_000_000
    //   = 194_999_999_999_999_966_100_000_000
    // / 30_000 -> 6_499_999_999_999_998_870_000 / 1 -> exact!
    assert_eq!(im_fast, 6_499_999_999_999_998_870_000);
    assert_eq!(mm_fast, 3_249_999_999_999_999_435_000);

    // 3) 5 tiers, den = 3 * 10^18, raw ~ 6.5e34 (overflows slice_num * bps in u128 -> enters split path):
    // 10_000_000 lots * 6_500_000_000_000_000_000_000_000_000 = 6.5e34, den = 3 * 10^18
    // => exact notional = 21_666_666_666_666_666.666... * 10^? wait: 6.5e34 / (3e18) = 21_666_666_666_666_666 + 2e18/(3e18).
    let raw_split_mark = 6_500_000_000_000_000_000_000_000_000_u128;
    let den_split = 3 * scale_18;
    let (im_split, mm_split) = table_q1
        .margin_for_lots(10_000_000, raw_split_mark, 1, 1, den_split)
        .unwrap();
    // Same notional via den=3 (6.5e34 / 10^18 = 6.5e16, mark = 6.5e15, lots = 10 -> raw = 6.5e16 -> not huge):
    // Verify via exact split formula:
    // q_n = 21_666_666_666_666_666, r_n = 2_000_000_000_000_000_000.
    // Wait: floor sums match; top slice_q = 21_666_666_656_666_666, slice_r = 2e18.
    // im = ceil(((21_666_666_656_666_666*3000 + ...)*den_split + 2e18*3000) / (den_split * 10_000))
    assert_eq!(im_split, 6_499_999_998_870_000);
    assert_eq!(mm_split, 3_249_999_999_435_000);

    // 4) Non-unit cash_quantum = 100 across fast u128, split, and u256:
    let (im_q100_fast, mm_q100_fast) = table_q100.margin_for_lots(100, 1_500_000, 1, 1, 3).unwrap();
    let (im_q1_ref, mm_q1_ref) = table_q1.margin_for_lots(100, 1_500_000, 1, 1, 3).unwrap();
    let round_up_100 = |v: i128| ((v + 99) / 100) * 100;
    assert_eq!(im_q100_fast, round_up_100(im_q1_ref));
    assert_eq!(mm_q100_fast, round_up_100(mm_q1_ref));

    // 5) Truly wide U256 path (raw_num = 10^35, den = 1, cash_quantum = 1):
    let (im_wide, mm_wide) = table_q1
        .margin_for_lots(10_000_000, 10_000_000_000_000_000_000_000_000_000, 1, 1, 1)
        .unwrap();
    assert_eq!(im_wide, 29_999_999_999_999_999_999_999_999_998_870_000);
    assert_eq!(mm_wide, 14_999_999_999_999_999_999_999_999_999_435_000);

    // 6) Large floor_notional * contract_den overflowing u128 in fast path -> falls back to split cleanly:
    let huge_floor_tiers = vec![
        LinearMarginTier {
            floor_notional: 0,
            im_bps: 500,
            mm_bps: 250,
        },
        LinearMarginTier {
            floor_notional: u128::MAX / 2,
            im_bps: 1_000,
            mm_bps: 500,
        },
    ];
    let huge_floor_table = LinearTierTable::new(huge_floor_tiers, 1).unwrap();
    let (im_hf, mm_hf) = huge_floor_table.margin_for_lots(100, 100, 1, 1, 7).unwrap();
    // Notional = 10_000 / 7 < u128::MAX / 2 => only tier 0 applies: ceil(10_000 * 500 / 70_000) = ceil(500 / 7) = 72.
    assert_eq!((im_hf, mm_hf), (72, 36));
}

#[cfg(feature = "margin")]
mod margin_oracle_tests {
    use super::*;
    use margin_rs::Decimal;
    use margin_rs::ids::{
        AccountId as MrAccountId, Asset as MrAsset, InstrumentId as MrInstrumentId,
        VenueId as MrVenueId,
    };
    use margin_rs::initial_margin::{
        ExposurePosition, ExposureView, InitialMarginModel, ProductKind, RuleId,
    };
    use margin_rs::instrument::ContractSize;
    use margin_rs::rules::{MarginTier, TieredLinearIm};
    use risk_rs::{MarginOracle, MarginQuery, MarginRsOracle};

    fn mr_rule(tiers: &[LinearMarginTier], cash_dp: u32) -> TieredLinearIm {
        let mr_tiers = tiers
            .iter()
            .map(|t| MarginTier {
                floor: Decimal::try_from_i128_with_scale(t.floor_notional as i128, cash_dp)
                    .unwrap(),
                initial_rate: Decimal::try_from_i128_with_scale(i128::from(t.im_bps), 4).unwrap(),
                maintenance_rate: Decimal::try_from_i128_with_scale(i128::from(t.mm_bps), 4)
                    .unwrap(),
            })
            .collect();
        TieredLinearIm::new(
            RuleId::new("test-rule", 1),
            MrAsset::new("USDC").unwrap(),
            cash_dp,
            mr_tiers,
        )
        .unwrap()
    }

    fn decimal_to_quanta_ref(val: Decimal, cash_dp: u32) -> i128 {
        let mut v = val;
        if v.scale() > cash_dp {
            v.rescale(cash_dp);
            v.mantissa()
        } else {
            v.mantissa() * 10_i128.pow(cash_dp - v.scale())
        }
    }

    fn ceil_q_ref(v: i128, q: u128) -> i128 {
        if q == 1 || v == 0 {
            v
        } else {
            let vu = v as u128;
            (vu.div_ceil(q) * q) as i128
        }
    }

    #[test]
    fn issue33_margin_rs_oracle_matches_tiered_linear_im_and_incremental_cache_exactly() {
        let tiers = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 500,
                mm_bps: 250,
            },
            LinearMarginTier {
                floor_notional: 1_000,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 10_000,
                im_bps: 2_500,
                mm_bps: 1_250,
            },
        ];

        for cash_dp in [0_u32, 2, 6, 18] {
            for cash_quantum in [1_u128, 25, 100] {
                let oracle = MarginRsOracle::new_with_quantum(
                    tiers,
                    cash_dp,
                    cash_quantum,
                    FillSubsetSemantics::WorstCaseFillSubset,
                )
                .unwrap();
                let rule = mr_rule(&tiers, cash_dp);
                let table = LinearTierTable::new(tiers.to_vec(), cash_quantum).unwrap();

                // 100 position lines across varying contract_den (1, 2, 3, 7, 10^18) & signs.
                let dens = [1_u128, 2, 3, 7, 1_000_000_000_000_000_000];
                let mut positions = Vec::with_capacity(100);
                let mut mr_positions = Vec::with_capacity(100);
                for i in 0..100_u64 {
                    let den = dens[(i as usize) % dens.len()];
                    let lots = if i % 3 == 0 {
                        -((i as i64) + 1) * 7
                    } else {
                        ((i as i64) + 1) * 11
                    };
                    let mark = 100 + u128::from(i) * 13;
                    let lot_size = 1 + u128::from(i % 4);
                    let contract_num = 1 + u128::from(i % 5);
                    positions.push(PositionEntry {
                        instrument_id: InstrumentId(i),
                        kind: InstrumentKind::LinearFutureOrPerp,
                        position_lots: lots,
                        basis_quanta: 0,
                        mark_price_ticks: mark,
                        index_price_ticks: mark,
                        lot_size,
                        contract_num,
                        contract_den: den,
                        tick_size: 1,
                    });

                    // Match compute_contracts_mult_mark for reference TieredLinearIm call:
                    let scale = lot_size * contract_num;
                    let (c_dec, m_dec, mk_dec) = if scale % den == 0 {
                        (
                            Decimal::try_from_i128_with_scale(i128::from(lots), 0).unwrap(),
                            Decimal::try_from_i128_with_scale((scale / den) as i128, 0).unwrap(),
                            Decimal::try_from_i128_with_scale(mark as i128, cash_dp).unwrap(),
                        )
                    } else if (u128::from(lots.unsigned_abs()) * mark * scale) % den == 0 {
                        let sign = if lots < 0 { -1_i128 } else { 1_i128 };
                        (
                            Decimal::try_from_i128_with_scale(sign, 0).unwrap(),
                            Decimal::ONE,
                            Decimal::try_from_i128_with_scale(
                                (u128::from(lots.unsigned_abs()) * mark * scale / den) as i128,
                                cash_dp,
                            )
                            .unwrap(),
                        )
                    } else {
                        let mult = Decimal::try_from_i128_with_scale(scale as i128, 0)
                            .unwrap()
                            .checked_div(Decimal::try_from_i128_with_scale(den as i128, 0).unwrap())
                            .unwrap();
                        (
                            Decimal::try_from_i128_with_scale(i128::from(lots), 0).unwrap(),
                            mult,
                            Decimal::try_from_i128_with_scale(mark as i128, cash_dp).unwrap(),
                        )
                    };
                    mr_positions.push(ExposurePosition {
                        instrument: MrInstrumentId::new(format!("i-{i}")).unwrap(),
                        product: ProductKind::LinearPerpetual,
                        settlement: MrAsset::new("USDC").unwrap(),
                        contracts: c_dec,
                        size: ContractSize::Multiplier(m_dec),
                        mark: mk_dec,
                    });
                }

                let view = ExposureView {
                    account: MrAccountId::new("acc-0").unwrap(),
                    venue: MrVenueId::new("VENUE").unwrap(),
                    positions: mr_positions,
                };
                let mr_req = rule.requirement(&view).unwrap();
                let exp_im: i128 = mr_req
                    .positions
                    .iter()
                    .map(|p| ceil_q_ref(decimal_to_quanta_ref(p.initial, cash_dp), cash_quantum))
                    .sum();
                let exp_mm: i128 = mr_req
                    .positions
                    .iter()
                    .map(|p| {
                        ceil_q_ref(decimal_to_quanta_ref(p.maintenance, cash_dp), cash_quantum)
                    })
                    .sum();

                let res = oracle
                    .evaluate_margin(&MarginQuery {
                        account: AccountId(1),
                        collateral_quanta: 10_000_000,
                        fee_treatment: FeeTreatment::RestingFeesIncluded,
                        positions: &positions,
                        resting_orders: &[],
                        candidate: None,
                        ..MarginQuery::default()
                    })
                    .unwrap();
                assert_eq!(
                    res.initial_margin_positions_only, exp_im,
                    "cash_dp={cash_dp}, cash_quantum={cash_quantum}"
                );
                assert_eq!(
                    res.maintenance_margin, exp_mm,
                    "cash_dp={cash_dp}, cash_quantum={cash_quantum}"
                );

                // Also check cache parity on clean-den positions (den=1, 2):
                let clean_pos: Vec<PositionEntry> = positions
                    .iter()
                    .copied()
                    .filter(|p| p.contract_den <= 2)
                    .collect();
                let mut cache = IncrementalAccountCache::new(
                    AccountId(1),
                    FillSubsetSemantics::WorstCaseFillSubset,
                    FeeTreatment::RestingFeesIncluded,
                    table,
                )
                .unwrap();
                let cand = perp(clean_pos[0].instrument_id.0, Side::Buy, 3, 100, 100);
                cache.rebuild(&clean_pos, &[], 0);
                let (_, _, cache_req) = cache
                    .evaluate_candidate(
                        1_000_000_000,
                        &clean_pos,
                        &[],
                        &cand,
                        &ZeroFeeModel,
                        Some(&oracle),
                    )
                    .unwrap();
                let cand_rest = resting(
                    cand.instrument_id.0,
                    cand.side,
                    cand.qty_lots,
                    cand.limit_price_ticks,
                    cand.mark_price_ticks,
                    FeeTreatment::RestingFeesIncluded,
                );
                let oracle_with_cand = oracle
                    .evaluate_margin(&MarginQuery {
                        account: AccountId(1),
                        collateral_quanta: 1_000_000_000,
                        fee_treatment: FeeTreatment::RestingFeesIncluded,
                        positions: &clean_pos,
                        resting_orders: &[cand_rest],
                        candidate: Some(&cand),
                        ..MarginQuery::default()
                    })
                    .unwrap();
                assert_eq!(cache_req, oracle_with_cand.required_with_orders);
            }
        }
    }

    #[test]
    fn issue33_margin_rs_oracle_wide_u768_and_overflow_boundary_parity() {
        // Test case hitting the U768 fallback (cash_dp=18 + den=3 fractional mult of scale 28 -> common scale 50 > u128),
        // AND huge notional whose IM overflows Decimal (2^96) vs fits after trailing-zero stripping.
        let tiers = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 100,
                im_bps: 2_000,
                mm_bps: 1_000,
            },
        ];
        let oracle_18 =
            MarginRsOracle::new(&tiers, 18, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
        let rule_18 = mr_rule(&tiers, 18);

        // den=3 with mark=10^18+1, lots=7 => raw_num % 3 != 0 => mult has scale 28, mark has scale 18 => common scale 50.
        let p_wide = [PositionEntry {
            instrument_id: InstrumentId(1),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 7,
            basis_quanta: 0,
            mark_price_ticks: 1_000_000_000_000_000_001,
            index_price_ticks: 1_000_000_000_000_000_001,
            lot_size: 1,
            contract_num: 1,
            contract_den: 3,
            tick_size: 1,
        }];
        let res_wide = oracle_18
            .evaluate_margin(&MarginQuery {
                account: AccountId(1),
                collateral_quanta: 0,
                fee_treatment: FeeTreatment::RestingFeesIncluded,
                positions: &p_wide,
                resting_orders: &[],
                candidate: None,
                ..MarginQuery::default()
            })
            .unwrap();

        let mult_dec = Decimal::ONE.checked_div(Decimal::new(3, 0)).unwrap();
        let mr_res = rule_18
            .requirement(&ExposureView {
                account: MrAccountId::new("acc-0").unwrap(),
                venue: MrVenueId::new("VENUE").unwrap(),
                positions: vec![ExposurePosition {
                    instrument: MrInstrumentId::new("i-1").unwrap(),
                    product: ProductKind::LinearPerpetual,
                    settlement: MrAsset::new("USDC").unwrap(),
                    contracts: Decimal::new(7, 0),
                    size: ContractSize::Multiplier(mult_dec),
                    mark: Decimal::try_from_i128_with_scale(1_000_000_000_000_000_001_i128, 18)
                        .unwrap(),
                }],
            })
            .unwrap();
        assert_eq!(
            res_wide.initial_margin_positions_only,
            decimal_to_quanta_ref(mr_res.initial, 18)
        );
        assert_eq!(
            res_wide.maintenance_margin,
            decimal_to_quanta_ref(mr_res.maintenance, 18)
        );

        // Overflow boundary at cash_dp = 0:
        // lots = 10^15, lot_size = 10^15, mark = 1 => notional = 10^30, IM (20%) = 2*10^29 > 2^96 -> Err!
        let oracle_0 =
            MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
        let p_overflow = [PositionEntry {
            instrument_id: InstrumentId(2),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 1_000_000_000_000_000,
            basis_quanta: 0,
            mark_price_ticks: 1,
            index_price_ticks: 1,
            lot_size: 1_000_000_000_000_000,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        }];
        assert!(
            oracle_0
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &p_overflow,
                    resting_orders: &[],
                    candidate: None,
                    ..MarginQuery::default()
                })
                .is_err()
        );
    }
}
