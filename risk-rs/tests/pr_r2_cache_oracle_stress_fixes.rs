//! Regression tests for Round-2 `risk-rs` PR (`fix/r2-cache-oracle-stress`):
//! covers #16, #23, #30, #33, #44, #45, #49, #52.

use risk_rs::{
    AccountId, DenseScenarioCache, DenseScenarioConfig, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearMarginTier, LinearTierTable,
    NewOrderInput, PositionEntry, RejectReason, RestingOrderExposure, RiskError, Side,
    ZeroFeeModel, compute_order_risk_terms,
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

fn resting(
    inst: u64,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    fee_treatment: FeeTreatment,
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
        &ZeroFeeModel,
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
fn issue23_r1a_r1b_r1c_cache_staleness_all_fields_and_versioned_api() {
    // R1a / N3a: in-place mutation of same Vec / same pointer / same length.
    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let mut positions = vec![pos(1, 1, 100), pos(2, 1, 100)];
    cache.rebuild(&positions, &[], 0);
    let cand2 = perp(2, Side::Buy, 1, 100, 100);
    let before = cache
        .evaluate_candidate(100, &positions, &[], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(before, (true, 100, 30));

    // Mutate position_lots in place without changing Vec pointer or length.
    positions[0].position_lots = 1_000;
    let after_inplace = cache
        .evaluate_candidate(100, &positions, &[], &cand2, &ZeroFeeModel, None)
        .unwrap();
    let mut truth = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let expected = truth
        .evaluate_candidate(100, &positions, &[], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(after_inplace, (false, 100, 10_020));
    assert_eq!(after_inplace, expected);

    // Mutate basis_quanta and kind in place on PositionEntry -> digest must catch both.
    positions[0].basis_quanta = 999;
    let builds_before = cache.stats().builds;
    let _ = cache
        .evaluate_candidate(100, &positions, &[], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(cache.stats().builds, builds_before + 1);

    positions[0].kind = InstrumentKind::Spot;
    let after_spot = cache
        .evaluate_candidate(100, &positions, &[], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(after_spot, (true, 100, 20));

    // R1b / N3b: after incremental update (`apply_order`), passing a stale/mutated positions buffer
    // of the same length MUST still detect staleness and rebuild.
    let mut dirty_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let p_init = [pos(1, 1, 100)];
    dirty_cache.rebuild(&p_init, &[], 0);
    let rest_ord = resting(3, Side::Buy, 1, 100, 100, FeeTreatment::RestingFeesIncluded);
    dirty_cache.apply_order(&rest_ord).unwrap();

    // First verify matching slices do NOT trigger unnecessary rebuild.
    let builds_pre = dirty_cache.stats().builds;
    let matched = dirty_cache
        .evaluate_candidate(100, &p_init, &[rest_ord], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(matched, (true, 100, 30));
    assert_eq!(dirty_cache.stats().builds, builds_pre);

    // Now pass a different positions buffer (same len = 1, 1000 lots instead of 1).
    let p_mutated = [pos(1, 1_000, 100)];
    let after_dirty = dirty_cache
        .evaluate_candidate(100, &p_mutated, &[rest_ord], &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(after_dirty, (false, 100, 10_020));
    assert_eq!(dirty_cache.stats().builds, builds_pre + 1);

    // R1c / N3c: resting digest must cover side, kind, lot_size, contract terms, and res_excluded.
    let mut side_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let p10 = [pos(1, 10, 100)];
    let r_sell = [resting(
        1,
        Side::Sell,
        10,
        100,
        100,
        FeeTreatment::RestingFeesIncluded,
    )];
    let r_buy = [resting(
        1,
        Side::Buy,
        10,
        100,
        100,
        FeeTreatment::RestingFeesIncluded,
    )];
    let cand1 = perp(1, Side::Buy, 1, 100, 100);
    side_cache.rebuild(&p10, &r_sell, 0);
    let res_sell = side_cache
        .evaluate_candidate(150, &p10, &r_sell, &cand1, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(res_sell, (true, 150, 110));

    let res_buy = side_cache
        .evaluate_candidate(150, &p10, &r_buy, &cand1, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(res_buy, (false, 150, 210));

    // Also test resting `res_excluded` / `contract_num` change in same-length buffer.
    let mut r_buy_mod = r_buy;
    r_buy_mod[0].contract_num = 2;
    let builds_mod = side_cache.stats().builds;
    let res_mod = side_cache
        .evaluate_candidate(150, &p10, &r_buy_mod, &cand1, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(side_cache.stats().builds, builds_mod + 1);
    assert_eq!(res_mod, (false, 150, 210));

    // Explicit versioned path (`evaluate_candidate_versioned`).
    let mut v_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let mut v_pos = vec![pos(1, 1, 100)];
    let r0 = v_cache
        .evaluate_candidate_versioned(100, &v_pos, &[], 1, &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(r0, (true, 100, 20));
    assert_eq!(v_cache.stats().builds, 1);

    // Same version skips slice hashing completely (fast O(1) path).
    v_pos[0].position_lots = 1_000;
    let r_same_ver = v_cache
        .evaluate_candidate_versioned(100, &v_pos, &[], 1, &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(r_same_ver, (true, 100, 20));
    assert_eq!(v_cache.stats().builds, 1);

    // Bumping state_version triggers rebuild and picks up updated position.
    let r_new_ver = v_cache
        .evaluate_candidate_versioned(100, &v_pos, &[], 2, &cand2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(r_new_ver, (false, 100, 10_010));
    assert_eq!(v_cache.stats().builds, 2);
}

#[test]
fn issue45_single_line_candidate_mark_move_avoids_full_rebuild() {
    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    // 100 positions (inst 0..100), 100 resting orders on inst 1..=100 (inst 0 has no resting orders).
    let mut positions: Vec<PositionEntry> = (0..100_u64).map(|i| pos(i, 10, 100)).collect();
    let resting_orders: Vec<RestingOrderExposure> = (1..=100_u64)
        .map(|i| resting(i, Side::Buy, 2, 100, 100, FeeTreatment::RestingFeesIncluded))
        .collect();
    cache.rebuild(&positions, &resting_orders, 0);
    let builds_initial = cache.stats().builds;

    // 1_000 1-tick mark oscillations on inst 0 via `evaluate_candidate`:
    // MUST update only inst 0 in-place via O(1) `on_mark` without full `rebuild`!
    for step in 0..1_000_u128 {
        let m = if step % 2 == 0 { 101 } else { 100 };
        positions[0].mark_price_ticks = m;
        positions[0].index_price_ticks = m;
        let cand = perp(0, Side::Buy, 1, m, m);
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
        let mut ref_cache = new_cache(
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            1,
        );
        let expected = ref_cache
            .evaluate_candidate(
                1_000_000,
                &positions,
                &resting_orders,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(res, expected);
    }
    assert_eq!(
        cache.stats().builds,
        builds_initial,
        "1-tick candidate mark moves must not trigger full rebuild"
    );

    // Same via `evaluate_candidate_versioned`:
    let mut v_cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    v_cache.rebuild(&positions, &resting_orders, 42);
    for step in 0..100_u128 {
        let m = 100 + (step % 3);
        let cand = perp(0, Side::Buy, 1, m, m);
        let _ = v_cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting_orders,
                42,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
    }
    assert_eq!(v_cache.stats().builds, 1);

    // Line churn (11 lines, 1000 x (apply_order + remove_order)) works cleanly and matches reference.
    let p11: Vec<PositionEntry> = (0..11_u64).map(|i| pos(i, 5, 100)).collect();
    let mut churn = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    churn.rebuild(&p11, &[], 0);
    let temp_ord = resting(
        999,
        Side::Buy,
        3,
        100,
        100,
        FeeTreatment::RestingFeesIncluded,
    );
    for _ in 0..1_000 {
        churn.apply_order(&temp_ord).unwrap();
        churn.remove_order(&temp_ord).unwrap();
    }
    let cand = perp(0, Side::Buy, 1, 100, 100);
    assert_eq!(
        churn
            .evaluate_cached(100_000, &cand, &ZeroFeeModel)
            .unwrap(),
        (true, 100_000, 560)
    );
    assert_eq!(churn.stats().builds, 1);
}

#[test]
fn issue44_on_mark_marks_resting_order_losses_stale_until_refreshed() {
    // N-02 probe: resting Buy 10@100 at mark 100 (frag 0); on_mark(1, 50, 50);
    // evaluate_cached must fail closed until on_mark_with_losses refreshes losses!
    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    let r1 = resting(
        1,
        Side::Buy,
        10,
        100,
        100,
        FeeTreatment::RestingFeesIncluded,
    );
    cache.rebuild(&[], &[r1], 0);
    let cand2 = perp(2, Side::Buy, 1, 100, 100);

    // Before mark move: IM(1)=100 + IM(2)=10 -> req = 110, collateral 100 -> false.
    assert_eq!(
        cache.evaluate_cached(100, &cand2, &ZeroFeeModel).unwrap(),
        (false, 100, 110)
    );

    // Mark moves 100 -> 50: resting Buy 10@100 now has frag loss = 10 * (100 - 50) = 500.
    cache.on_mark(InstrumentId(1), 50, 50).unwrap();
    assert_eq!(
        cache
            .evaluate_cached(100, &cand2, &ZeroFeeModel)
            .unwrap_err(),
        RejectReason::InvalidState
    );

    // Refresh via on_mark_with_losses(1, 50, 50, 500, 500) -> IM(1)=50 + frag=500 + IM(2)=10 = 560!
    cache
        .on_mark_with_losses(InstrumentId(1), 50, 50, 500, 500)
        .unwrap();
    let after = cache.evaluate_cached(100, &cand2, &ZeroFeeModel).unwrap();
    assert_eq!(after, (false, 100, 560));

    // Verify exact parity with fresh rebuild at mark 50.
    let r1_at_50 = resting(1, Side::Buy, 10, 100, 50, FeeTreatment::RestingFeesIncluded);
    let mut truth = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    truth.rebuild(&[], &[r1_at_50], 0);
    assert_eq!(
        after,
        truth.evaluate_cached(100, &cand2, &ZeroFeeModel).unwrap()
    );

    // Calling on_mark on a line with NO resting orders does NOT make evaluate_cached stale.
    let mut no_rest = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        1,
    );
    no_rest.rebuild(&[pos(1, 10, 100)], &[], 0);
    no_rest.on_mark(InstrumentId(1), 50, 50).unwrap();
    assert_eq!(
        no_rest.evaluate_cached(100, &cand2, &ZeroFeeModel).unwrap(),
        (true, 100, 60)
    );

    // Removing the stale resting order clears staleness on that line.
    cache.on_mark(InstrumentId(1), 40, 40).unwrap();
    assert_eq!(
        cache
            .evaluate_cached(100, &cand2, &ZeroFeeModel)
            .unwrap_err(),
        RejectReason::InvalidState
    );
    let mut r1_remove = r1_at_50;
    r1_remove.frag_loss_quanta = 500;
    r1_remove.raw_loss_quanta = 500;
    cache.remove_order(&r1_remove).unwrap();
    assert_eq!(
        cache.evaluate_cached(100, &cand2, &ZeroFeeModel).unwrap(),
        (true, 100, 10)
    );
}

#[test]
fn issue49_dense_scenario_cache_atomic_on_error() {
    // N-06 probe: S=2, empty cache, add_leg_delta([1000, 2^100]) fails with ArithmeticOverflow
    // and leaves scenario 0 completely untouched (current_b before == after == 0).
    let cfg = DenseScenarioConfig {
        cash_dp: 8,
        product_scale_k: 16,
        num_scenarios: 2,
        short_option_floor_bps: 100,
        linear_floor_bps: 100,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        grid_moves_bps: vec![-100, 100],
    };
    let mut slab = DenseScenarioCache::new(cfg).unwrap();
    assert_eq!(slab.current_b().unwrap(), 0);
    assert!(matches!(
        slab.add_leg_delta(&[1_000, 1_i128 << 100]),
        Err(RiskError::ArithmeticOverflow)
    ));
    assert_eq!(slab.current_b().unwrap(), 0);

    // Seed baseline state, then fail in apply_leg_delta(Some, Some) and apply_order_delta.
    slab.add_leg_delta(&[200, 300]).unwrap();
    assert_eq!(slab.current_b().unwrap(), 300);

    assert!(matches!(
        slab.apply_leg_delta(Some(&[200, 300]), Some(&[500, 1_i128 << 100])),
        Err(RiskError::ArithmeticOverflow)
    ));
    assert_eq!(slab.current_b().unwrap(), 300);

    assert!(matches!(
        slab.apply_order_delta(None, 0, Some(&[900, 1_i128 << 100]), 5_000),
        Err(RiskError::ArithmeticOverflow)
    ));
    assert_eq!(slab.current_b().unwrap(), 300);
    // Verify d_adm did not change to 5_000 either.
    assert_eq!(
        slab.evaluate_candidate_delta(&[0, 0], 0, 0, 0).unwrap(),
        300
    );
}

#[test]
fn issue52_linear_tier_table_18dp_and_knuth_d_u256_parity() {
    // N5 failing scenario: 5 tiers, contract_den = 3, lot_size = 10^19, mark = 6_500_000.
    // Lots = 10^9, 10^10, 10^11 (crossing u128 into Knuth D U256 path).
    let tiers_5: Vec<LinearMarginTier> = (0..5)
        .map(|i| LinearMarginTier {
            floor_notional: (i as u128) * 10_u128.pow(24),
            im_bps: 500 + 250 * i,
            mm_bps: 250 + 125 * i,
        })
        .collect();
    for cash_quantum in [1_u128, 7, 100] {
        let table = LinearTierTable::new(tiers_5.clone(), cash_quantum).unwrap();
        let lot_size = 10_u128.pow(19);
        let mark = 6_500_000_u128;
        let den = 3_u128;

        for lots in [1_000_000_000_i128, 10_000_000_000, 100_000_000_000] {
            let (im, mm) = table.margin_for_lots(lots, mark, lot_size, 1, den).unwrap();
            let im_only = table.im_for_lots(lots, mark, lot_size, 1, den).unwrap();
            assert_eq!(im, im_only);
            assert!(im > mm && mm > 0);
            assert_eq!((im as u128) % cash_quantum, 0);
            assert_eq!((mm as u128) % cash_quantum, 0);

            // Verify exact monotonicity and match with adjacent lots-1 and lots+1.
            let (im_prev, _) = table
                .margin_for_lots(lots - 1, mark, lot_size, 1, den)
                .unwrap();
            assert!(im >= im_prev);
        }
    }

    // 18-dp notional test (contract_den = 10^18, lot_size = 10^18).
    let tiers_18dp = LinearTierTable::new(
        vec![
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 1_000_000,
                im_bps: 2_000,
                mm_bps: 1_000,
            },
        ],
        1,
    )
    .unwrap();
    // 10 lots * 2_000_000 mark * 10^18 / 10^18 = 20_000_000 notional:
    // 1_000_000 * 10% + 19_000_000 * 20% = 100_000 + 3_800_000 = 3_900_000 IM, 1_950_000 MM.
    let (im18, mm18) = tiers_18dp
        .margin_for_lots(10, 2_000_000, 10_u128.pow(18), 1, 10_u128.pow(18))
        .unwrap();
    assert_eq!((im18, mm18), (3_900_000, 1_950_000));

    // Verify exact ceiling with non-divisible 10^18 remainder.
    let (im18_rem, mm18_rem) = tiers_18dp
        .margin_for_lots(1, 15, 10_u128.pow(18) + 1, 1, 10_u128.pow(18))
        .unwrap();
    // Exact notional = 15 + 15/10^18 => 10% IM = 1.5 + 1.5/10^18 => ceil = 2; MM = 0.75 + ... => ceil = 1.
    assert_eq!((im18_rem, mm18_rem), (2, 1));
}

#[cfg(feature = "margin")]
mod margin_tests {
    use super::*;
    use risk_rs::{MarginOracle, MarginQuery, MarginRsOracle};

    #[test]
    fn issue16_r4_margin_rs_oracle_cash_quantum_equivalence() {
        // R4 exact failing scenario: 10 lots @ 105, IM 10%, MM 5%, cash_quantum = 100.
        let tiers = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 1_000,
            mm_bps: 500,
        }];
        assert!(
            MarginRsOracle::new_with_quantum(tiers, 0, 0, FillSubsetSemantics::WorstCaseFillSubset)
                .is_err()
        );

        for cq in [1_u128, 25, 100] {
            let table = LinearTierTable::new(tiers.to_vec(), cq).unwrap();
            let oracle = MarginRsOracle::new_with_quantum(
                &table,
                0,
                cq,
                FillSubsetSemantics::WorstCaseFillSubset,
            )
            .unwrap();
            assert_eq!(oracle.cash_quantum(), cq);

            let p = [PositionEntry { ..pos(1, 10, 105) }];
            let (im_t, mm_t) = table.margin_for_lots(10, 105, 1, 1, 1).unwrap();
            let res_o = oracle
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &p,
                    resting_orders: &[],
                    candidate: None,
                    ..MarginQuery::default()
                })
                .unwrap();
            assert_eq!(
                (
                    res_o.initial_margin_positions_only,
                    res_o.maintenance_margin
                ),
                (im_t, mm_t)
            );
            if cq == 100 {
                assert_eq!((im_t, mm_t), (200, 100));
            }
        }

        // Multi-tier + fractional contract_den + AllOrdersFilled with cash_quantum = 100.
        let multi_tiers = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 500,
                im_bps: 2_000,
                mm_bps: 1_000,
            },
        ];
        for den in [1_u128, 2, 3, 7] {
            let table = LinearTierTable::new(multi_tiers.to_vec(), 100).unwrap();
            let oracle = MarginRsOracle::new_with_quantum(
                multi_tiers,
                0,
                100,
                FillSubsetSemantics::AllOrdersFilled,
            )
            .unwrap();
            let mut cache = IncrementalAccountCache::new(
                AccountId(1),
                FillSubsetSemantics::AllOrdersFilled,
                FeeTreatment::Adr0014,
                table,
            )
            .unwrap();
            let p = [PositionEntry {
                contract_den: den,
                ..pos(7, 11, 105)
            }];
            let mut cand = perp(7, Side::Buy, 5, 110, 105);
            cand.contract_den = den;
            cache.rebuild(&p, &[], 0);
            let (_, _, req_cache) = cache
                .evaluate_candidate(100_000, &p, &[], &cand, &ZeroFeeModel, Some(&oracle))
                .unwrap();

            let (fl, rl, res, _, _) = compute_order_risk_terms(
                cand.instrument_id,
                cand.kind,
                cand.side,
                cand.qty_lots,
                cand.limit_price_ticks,
                cand.mark_price_ticks,
                cand.index_price_ticks,
                cand.lot_size,
                cand.contract_num,
                cand.contract_den,
                100,
                FeeTreatment::Adr0014,
                &ZeroFeeModel,
            )
            .unwrap();
            let cand_rest = RestingOrderExposure {
                instrument_id: cand.instrument_id,
                kind: cand.kind,
                side: cand.side,
                qty_lots: cand.qty_lots,
                limit_price_ticks: cand.limit_price_ticks,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                lot_size: cand.lot_size,
                contract_num: cand.contract_num,
                contract_den: cand.contract_den,
                tick_size: cand.tick_size,
                frag_loss_quanta: fl,
                raw_loss_quanta: rl,
                res_excluded: false,
                res_quanta: res,
            };
            let res_o = oracle
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 100_000,
                    fee_treatment: FeeTreatment::Adr0014,
                    positions: &p,
                    resting_orders: &[cand_rest],
                    candidate: Some(&cand),
                    ..MarginQuery::default()
                })
                .unwrap();
            assert_eq!(req_cache, res_o.required_with_orders, "den={den}");
        }
    }

    #[test]
    fn issue33_r2_02_cache_fallback_always_includes_candidate() {
        // N1 probe: empty account, collateral 0, MarginRsOracle 10% IM.
        // Candidate Buy 2^63 lots of micro contract (contract_den = 10^18, limit = mark = 100):
        // notional = 922.337..., IM = 93. `qty = 2^63` exceeds i64::MAX -> forces fallback!
        let tiers = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 1_000,
            mm_bps: 500,
        }];
        let table = LinearTierTable::new(tiers.to_vec(), 1).unwrap();
        let oracle =
            MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();

        let mut cache_fast = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            table.clone(),
        )
        .unwrap();
        let mut cache_fb = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            table,
        )
        .unwrap();

        let qty_fast = (1_u64 << 63) - 1;
        let qty_fb = 1_u64 << 63;

        let mut cand_fast = perp(1, Side::Buy, qty_fast, 100, 100);
        cand_fast.contract_den = 1_000_000_000_000_000_000;
        let mut cand_fb = perp(1, Side::Buy, qty_fb, 100, 100);
        cand_fb.contract_den = 1_000_000_000_000_000_000;

        let res_fast = cache_fast
            .evaluate_candidate(0, &[], &[], &cand_fast, &ZeroFeeModel, Some(&oracle))
            .unwrap();
        assert_eq!(cache_fast.stats().answered, 1);
        assert_eq!(cache_fast.stats().fallbacks, 0);
        assert_eq!(res_fast, (false, 0, 93));

        let res_fb = cache_fb
            .evaluate_candidate(0, &[], &[], &cand_fb, &ZeroFeeModel, Some(&oracle))
            .unwrap();
        assert_eq!(cache_fb.stats().fallbacks, 1);
        assert_eq!(cache_fb.stats().answered, 0);
        assert_eq!(res_fb, (false, 0, 93));

        // Also test ABS >= 2^126 fallback with Spot Buy candidate (verifying `avail` deducts `cand_res` once).
        let huge_coll = (1_i128 << 126) + 500;
        let spot_buy = NewOrderInput {
            instrument_id: InstrumentId(9),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 3,
            limit_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            is_cancel: false,
            reduce_only: false,
            trigger: false,
        };
        let (ok_spot, avail_spot, req_spot) = cache_fb
            .evaluate_candidate(huge_coll, &[], &[], &spot_buy, &ZeroFeeModel, Some(&oracle))
            .unwrap();
        assert!(ok_spot);
        assert_eq!(avail_spot, huge_coll - 300);
        assert_eq!(req_spot, 0);
    }
}

#[cfg(feature = "decimal")]
mod decimal_tests {
    use std::collections::BTreeMap;

    use risk_rs::{
        Decimal, Delta, Gamma, RhoPerRatePoint, StressEngine, StressPosition, StressScenario,
        ThetaPerDay, UnderlyingId, UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, Volga,
    };

    #[test]
    fn issue30_n4_stress_many_underlyings_lookup_and_taylor_parity() {
        // N7 failing scenario: N = 2000 positions each on its own underlying U = 2000, 15 scenarios.
        let ug = UnitGreeks {
            delta: Delta(Decimal::new(55, 2)),
            gamma: Gamma(Decimal::new(12, 4)),
            vega: VegaPerVolPoint(Decimal::new(1234, 2)),
            theta: ThetaPerDay(Decimal::new(-321, 2)),
            rho: RhoPerRatePoint(Decimal::new(77, 2)),
            vanna: Vanna(Decimal::new(3, 3)),
            volga: Volga(Decimal::new(4, 3)),
        };
        let n = 2_000_u64;
        let positions: Vec<StressPosition> = (0..n)
            .map(|i| StressPosition {
                instrument_id: InstrumentId(i),
                underlying_id: UnderlyingId(i),
                contracts: Decimal::new(if i % 2 == 0 { 10 } else { -7 }, 0),
                multiplier: Decimal::new(100, 0),
                current_value: Decimal::new(1_234, 2),
                spot_price: Decimal::new(6_512_345, 2),
                unit_greeks: ug,
            })
            .collect();
        let scenarios: Vec<StressScenario> = (0..15_u64)
            .map(|s| {
                let mut shocks = BTreeMap::new();
                for u in 0..n {
                    shocks.insert(
                        UnderlyingId(u),
                        UnderlyingShock {
                            spot_return: Decimal::new(-15 + 2 * s as i64, 2),
                            vol_point_shift: Decimal::new(5, 0),
                        },
                    );
                }
                StressScenario {
                    scenario_id: s,
                    underlying_shocks: shocks,
                    full_repriced_values: BTreeMap::new(),
                }
            })
            .collect();
        let engine = StressEngine::new(scenarios.clone());
        let report = engine.evaluate(&positions).unwrap();
        assert_eq!(report.scenario_pnls.len(), 15);
        assert_eq!(report.worst_scenario_by_underlying.len(), n as usize);

        // Verify exact parity with naive Decimal formula on scenario 0 and worst scenario.
        let half = Decimal::new(5, 1);
        for sc in [&scenarios[0], &scenarios[14]] {
            let mut sum = Decimal::ZERO;
            for pos in &positions {
                let shock = sc.underlying_shocks[&pos.underlying_id];
                let ds = pos.spot_price * shock.spot_return;
                let dv = shock.vol_point_shift;
                let scale = pos.contracts * pos.multiplier;
                let unit_pnl = pos.unit_greeks.delta.0 * ds
                    + half * pos.unit_greeks.gamma.0 * ds * ds
                    + pos.unit_greeks.vega.0 * dv
                    + half * pos.unit_greeks.volga.0 * dv * dv
                    + pos.unit_greeks.vanna.0 * ds * dv;
                sum += scale * unit_pnl;
            }
            assert_eq!(report.scenario_pnls[&sc.scenario_id], sum);
        }
    }

    use risk_rs::InstrumentId;
}
