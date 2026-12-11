//! Regression tests for PR-R2 (`fix/cache-oracle-stress-greeks`):
//! issues #7, #11, #16, #17, #23, #25, #26, #30, #33.

use risk_rs::{
    AccountId, DenseScenarioCache, DenseScenarioConfig, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearMarginTier, LinearTierTable,
    MarginOracle, MarginQuery, MarginResult, NewOrderInput, PositionEntry, RejectReason,
    RestingOrderExposure, RiskError, Side, ZeroFeeModel, compute_order_risk_terms,
    per_lot_mark_delta_and_principal,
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

fn new_cache(sem: FillSubsetSemantics, fee: FeeTreatment) -> IncrementalAccountCache {
    let mut c = IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    c.rebuild(&[], &[], 0);
    c
}

#[test]
fn pr_r2_issue7_all_orders_filled_dv_sign_and_sell_proceeds_floor() {
    // M1 probe: collateral 0, Buy 10 @ 200 (mark 100): fill loses 1_000 and needs IM 100 -> req = 1100.
    let bad = perp(1, Side::Buy, 10, 200, 100);
    let (ok_w, avail_w, req_w) = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
    )
    .evaluate_candidate(0, &[], &[], &bad, &ZeroFeeModel, None)
    .unwrap();
    let (ok_a, avail_a, req_a) =
        new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)
            .evaluate_candidate(0, &[], &[], &bad, &ZeroFeeModel, None)
            .unwrap();
    assert!(!ok_w);
    assert_eq!((avail_w, req_w), (0, 1_100));
    assert!(!ok_a);
    assert_eq!((avail_a, req_a), (0, 1_100));

    // Buy 10 @ 50 (mark 100): instant equity gain +500, IM 100 -> req = 100 - 500 = -400.
    let good = perp(1, Side::Buy, 10, 50, 100);
    let (ok_b, avail_b, req_b) =
        new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)
            .evaluate_candidate(0, &[], &[], &good, &ZeroFeeModel, None)
            .unwrap();
    assert!(ok_b);
    assert_eq!((avail_b, req_b), (0, -400));

    // Multi-order AllOrdersFilled: resting Buy 10 @ 110 (dv = -100, req = 200) + candidate Sell 5 @ 90.
    // Net lots = +5, value_new = +500, cash_buy = -1100, cash_sell = +450 => dv = -150, im(5) = 50 => req = 200.
    let rest = [resting(1, Side::Buy, 10, 110, 100, FeeTreatment::Adr0014)];
    let mut cache = new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014);
    cache.rebuild(&[], &rest, 0);
    let cand_sell = perp(1, Side::Sell, 5, 90, 100);
    let (ok_s, _, req_s) = cache
        .evaluate_candidate(200, &[], &rest, &cand_sell, &ZeroFeeModel, None)
        .unwrap();
    assert!(ok_s);
    assert_eq!(req_s, 200);

    // Sell proceeds with contract_den = 2 must floor (not ceil):
    // Sell 1 @ 3 (mark 2, den 2): proceeds = floor(1.5) = 1, value_new = -floor(1.0) = -1 => dv = 0, im = 1 => req = 1.
    // Buy 1 @ 3 (mark 2, den 2): cost = -ceil(1.5) = -2, value_new = +1 => dv = -1, im = 1 => req = 2.
    let mut sell_half = perp(1, Side::Sell, 1, 3, 2);
    sell_half.contract_den = 2;
    let (_, _, req_sell_half) =
        new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)
            .evaluate_candidate(100, &[], &[], &sell_half, &ZeroFeeModel, None)
            .unwrap();
    assert_eq!(req_sell_half, 1);

    let mut buy_half = perp(1, Side::Buy, 1, 3, 2);
    buy_half.contract_den = 2;
    let (_, _, req_buy_half) =
        new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014)
            .evaluate_candidate(100, &[], &[], &buy_half, &ZeroFeeModel, None)
            .unwrap();
    assert_eq!(req_buy_half, 2);
}

#[test]
fn pr_r2_issue11_and_17_validation_and_checked_overflow() {
    let table = LinearTierTable::flat(1_000, 500, 1).unwrap();
    assert!(matches!(
        table.margin_for_lots(1, 100, 0, 1, 1),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        table.margin_for_lots(1, 100, 1, 0, 1),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        table.margin_for_lots(1, 100, 1, 1, 0),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        per_lot_mark_delta_and_principal(Side::Buy, 100, 100, 0, 1, 1, 1),
        Err(RiskError::InvalidInput(_))
    ));

    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
    );
    // Reject zero lot_size, contract_num, contract_den, tick_size, and non-option mark == 0.
    for mutate in [
        (|o: &mut NewOrderInput| o.lot_size = 0) as fn(&mut NewOrderInput),
        |o| o.contract_num = 0,
        |o| o.contract_den = 0,
        |o| o.tick_size = 0,
        |o| o.mark_price_ticks = 0,
    ] {
        let mut o = perp(1, Side::Buy, 10, 100, 100);
        mutate(&mut o);
        assert_eq!(
            cache
                .evaluate_candidate(10_000, &[], &[], &o, &ZeroFeeModel, None)
                .unwrap_err(),
            RejectReason::InvalidState
        );
    }

    // Option with mark == 0 is allowed.
    let opt_zero_mark = NewOrderInput {
        kind: InstrumentKind::Option,
        mark_price_ticks: 0,
        ..perp(2, Side::Buy, 1, 10, 0)
    };
    let (ok_opt, _, req_opt) = cache
        .evaluate_candidate(100, &[], &[], &opt_zero_mark, &ZeroFeeModel, None)
        .unwrap();
    assert!(ok_opt);
    assert_eq!(req_opt, 10);

    // Overflow in rebuild (previously swallowed with .unwrap_or(0)) must mark the line bad.
    let overflow_rest = [RestingOrderExposure {
        instrument_id: InstrumentId(1),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 10,
        limit_price_ticks: u128::MAX / 2,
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
    }];
    cache.rebuild(&[], &overflow_rest, 0);
    let cand = perp(1, Side::Buy, 1, 100, 100);
    assert_eq!(
        cache
            .evaluate_candidate(1_000_000, &[], &overflow_rest, &cand, &ZeroFeeModel, None)
            .unwrap_err(),
        RejectReason::ArithmeticOverflow
    );
    assert_eq!(cache.stats().fallbacks, 1);

    // Zero-alloc fallback (issue #33 / a3): 1_000 fallback queries with 100 resting orders.
    struct ZeroOracle;
    impl MarginOracle for ZeroOracle {
        fn fill_subset_semantics(&self) -> FillSubsetSemantics {
            FillSubsetSemantics::WorstCaseFillSubset
        }
        fn evaluate_margin(&self, q: &MarginQuery<'_>) -> Result<MarginResult, RiskError> {
            assert_eq!(q.resting_orders.len(), 100);
            assert!(q.candidate.is_some());
            Ok(MarginResult::default())
        }
    }
    let bad_pos = [pos(1, 10, 100), pos(2, 10, u128::MAX / 2)];
    let many_rest: Vec<_> = (0..100)
        .map(|_| resting(1, Side::Buy, 5, 100, 100, FeeTreatment::RestingFeesIncluded))
        .collect();
    cache.rebuild(&bad_pos, &many_rest, 0);
    let before = cache.stats();
    for _ in 0..1_000 {
        let _ = cache
            .evaluate_candidate(
                1_000_000_000,
                &bad_pos,
                &many_rest,
                &cand,
                &ZeroFeeModel,
                Some(&ZeroOracle),
            )
            .unwrap();
    }
    let after = cache.stats();
    assert_eq!(after.fallbacks - before.fallbacks, 1_000);
    assert_eq!(after.answered - before.answered, 0);
}

#[test]
fn pr_r2_issue16_single_ceiling_contract_den_and_tiers() {
    // B31: notional = 1 * 3 / 2 = 1.5, 60% IM => exact 0.9 => single ceiling = 1.
    let tiers = vec![LinearMarginTier {
        floor_notional: 0,
        im_bps: 6_000,
        mm_bps: 6_000,
    }];
    let table = LinearTierTable::new(tiers, 1).unwrap();
    assert_eq!(table.margin_for_lots(1, 3, 1, 1, 2).unwrap(), (1, 1));
    assert_eq!(table.im_for_lots(1, 3, 1, 1, 2).unwrap(), 1);

    // Multi-tier 18-dp scale with contract_den = 3 (perf_review D scenario).
    let tiers_5 = LinearTierTable::new(
        (0..5)
            .map(|i| LinearMarginTier {
                floor_notional: (i as u128) * 10_u128.pow(24),
                im_bps: 500 + 250 * i,
                mm_bps: 250 + 125 * i,
            })
            .collect(),
        1,
    )
    .unwrap();
    let (im_full, mm_full) = tiers_5
        .margin_for_lots(1_250, 6_500_000, 1, 10_u128.pow(13), 3)
        .unwrap();
    let im_only = tiers_5
        .im_for_lots(1_250, 6_500_000, 1, 10_u128.pow(13), 3)
        .unwrap();
    assert_eq!(im_full, im_only);
    assert!(im_full > mm_full && mm_full > 0);
}

#[test]
fn pr_r2_issue23_staleness_b28_and_incremental_updates() {
    // B28: rebuild on empty book, then call evaluate_candidate with +1000 lots.
    let mut cache = new_cache(
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
    );
    cache.rebuild(&[], &[], 0);
    let pos_now = [pos(1, 1_000, 100)];
    let (ok, avail, req) = cache
        .evaluate_candidate(
            100,
            &pos_now,
            &[],
            &perp(1, Side::Buy, 1, 100, 100),
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert!(!ok);
    assert_eq!(avail, 100);
    assert_eq!(req, 10_010);
    assert!(cache.stats().deferred >= 1);

    // Mark change on existing line also triggers deferred rebuild.
    let pos_m2 = [pos(1, 1_000, 200)];
    let (ok_m2, _, req_m2) = cache
        .evaluate_candidate(
            100,
            &pos_m2,
            &[],
            &perp(1, Side::Buy, 1, 200, 200),
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert!(!ok_m2);
    assert_eq!(req_m2, 20_020);
    assert!(cache.stats().deferred >= 2);

    // Incremental single-line APIs match full rebuild across both modes.
    for (sem, fee) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        ),
        (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014),
    ] {
        let mut inc = new_cache(sem, fee);
        let mut ref_cache = new_cache(sem, fee);

        let p1 = pos(1, 10, 100);
        let p2 = pos(2, -5, 200);
        inc.rebuild(&[p1, p2], &[], 0);
        let builds_start = inc.stats().builds;

        let o1 = resting(1, Side::Buy, 4, 105, 100, fee);
        let o2 = resting(2, Side::Sell, 3, 195, 200, fee);
        inc.apply_order(&o1).unwrap();
        inc.apply_order(&o2).unwrap();

        let cand = perp(1, Side::Buy, 2, 102, 100);
        ref_cache.rebuild(&[p1, p2], &[o1, o2], 0);
        let r_inc = inc
            .evaluate_candidate(10_000, &[p1, p2], &[o1, o2], &cand, &ZeroFeeModel, None)
            .unwrap();
        let r_ref = ref_cache
            .evaluate_candidate(10_000, &[p1, p2], &[o1, o2], &cand, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(r_inc, r_ref);
        assert_eq!(
            inc.evaluate_cached(10_000, &cand, &ZeroFeeModel).unwrap(),
            r_ref
        );
        assert_eq!(inc.stats().builds, builds_start);

        // Partial fill on o1: 1 lot filled -> 3 lots remain, position 1 becomes 11.
        let o1_rem = resting(1, Side::Buy, 3, 105, 100, fee);
        inc.on_fill(&o1, Some(&o1_rem), 1).unwrap();
        let p1_after_fill = pos(1, 11, 100);
        ref_cache.rebuild(&[p1_after_fill, p2], &[o1_rem, o2], 0);
        assert_eq!(
            inc.evaluate_cached(10_000, &cand, &ZeroFeeModel).unwrap(),
            ref_cache
                .evaluate_candidate(
                    10_000,
                    &[p1_after_fill, p2],
                    &[o1_rem, o2],
                    &cand,
                    &ZeroFeeModel,
                    None
                )
                .unwrap()
        );

        // Remove o2, update position on inst 2, refresh mark on inst 1.
        inc.remove_order(&o2).unwrap();
        inc.on_position(InstrumentId(2), -8).unwrap();
        inc.on_mark(InstrumentId(1), 120, 120).unwrap();

        let p1_m = pos(1, 11, 120);
        let p2_m = pos(2, -8, 200);
        let o1_m = resting(1, Side::Buy, 3, 105, 120, fee);
        let mut ref_after = new_cache(sem, fee);
        // Mirror recomputed order risk terms at the updated mark when comparing against rebuild:
        // note `on_mark` keeps resting order `frag_loss_sum`/`raw_loss_pos_sum` as-is unless order updated.
        let mut o1_kept = o1_rem;
        o1_kept.mark_price_ticks = 120;
        o1_kept.index_price_ticks = 120;
        let _ = o1_m;
        ref_after.rebuild(&[p1_m, p2_m], &[o1_kept], 0);
        let cand_m = perp(1, Side::Buy, 2, 120, 120);
        assert_eq!(
            inc.evaluate_cached(10_000, &cand_m, &ZeroFeeModel).unwrap(),
            ref_after
                .evaluate_candidate(
                    10_000,
                    &[p1_m, p2_m],
                    &[o1_kept],
                    &cand_m,
                    &ZeroFeeModel,
                    None
                )
                .unwrap()
        );
        assert_eq!(inc.stats().builds, builds_start);
    }
}

#[test]
fn pr_r2_issue30_dense_scenario_cache_incremental_parity() {
    let cfg = DenseScenarioConfig {
        cash_dp: 8,
        product_scale_k: 16,
        num_scenarios: 5,
        short_option_floor_bps: 100,
        linear_floor_bps: 100,
        fee_treatment: FeeTreatment::RestingFeesIncluded,
        grid_moves_bps: vec![-200, -100, 0, 100, 200],
    };
    let mut inc = DenseScenarioCache::new(cfg.clone()).unwrap();
    let mut full = DenseScenarioCache::new(cfg).unwrap();

    let leg1 = [100, 50, 0, -50, -100];
    let leg2 = [-40, 20, 10, 30, 80];
    let ord1 = [10, -5, 20, 0, 15];
    let ord2 = [5, 15, -10, 25, 0];

    inc.add_leg_delta(&leg1).unwrap();
    inc.add_leg_delta(&leg2).unwrap();
    inc.add_order(&ord1, 25).unwrap();
    inc.add_order(&ord2, 40).unwrap();
    inc.set_floors(30, 20);

    let mut all_legs = Vec::new();
    all_legs.extend_from_slice(&leg1);
    all_legs.extend_from_slice(&leg2);
    let mut all_ords = Vec::new();
    all_ords.extend_from_slice(&ord1);
    all_ords.extend_from_slice(&ord2);

    let b_full = full
        .evaluate_portfolio_b(&all_legs, &all_ords, &[25, 40], 30, 20)
        .unwrap();
    assert_eq!(inc.current_b().unwrap(), b_full);

    // Candidate delta without mutation matches evaluate_portfolio_b with candidate included.
    let cand = [50, 10, 0, -5, 20];
    let cand_b_inc = inc.evaluate_candidate_delta(&cand, 35, 5, 10).unwrap();
    let mut all_ords_cand = all_ords.clone();
    all_ords_cand.extend_from_slice(&cand);
    let cand_b_full = full
        .evaluate_portfolio_b(&all_legs, &all_ords_cand, &[25, 40, 35], 35, 30)
        .unwrap();
    assert_eq!(cand_b_inc, cand_b_full);

    // Remove ord1 and sub leg1.
    inc.remove_order(&ord1, 25).unwrap();
    inc.sub_leg_delta(&leg1).unwrap();
    let b_after = full
        .evaluate_portfolio_b(&leg2, &ord2, &[40], 30, 20)
        .unwrap();
    assert_eq!(inc.current_b().unwrap(), b_after);
}

#[cfg(feature = "margin")]
mod margin_tests {
    use super::*;
    use risk_rs::MarginRsOracle;

    #[test]
    fn pr_r2_issue7_16_33_margin_rs_oracle_parity_and_safety() {
        let tiers = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 1_000,
            mm_bps: 500,
        }];

        // M2 & B19b: AllOrdersFilled differential parity.
        let oracle_aof =
            MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::AllOrdersFilled).unwrap();
        for (limit, expected_req) in [(90_u128, 0_i128), (110_u128, 200_i128)] {
            let mut cache = new_cache(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014);
            let cand = perp(7, Side::Buy, 10, limit, 100);
            let (_, _, req_cache) = cache
                .evaluate_candidate(1_000_000, &[], &[], &cand, &ZeroFeeModel, Some(&oracle_aof))
                .unwrap();
            let rest = [resting(7, Side::Buy, 10, limit, 100, FeeTreatment::Adr0014)];
            let res_oracle = oracle_aof
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 1_000_000,
                    fee_treatment: FeeTreatment::Adr0014,
                    positions: &[],
                    resting_orders: &rest,
                    candidate: Some(&cand),
                })
                .unwrap();
            assert_eq!(req_cache, expected_req);
            assert_eq!(res_oracle.required_with_orders, expected_req);
        }

        // Closing position to net_lots == 0 under AllOrdersFilled (q = 5, sell 5 @ 100, mark 100).
        let pos_q5 = [pos(7, 5, 100)];
        let rest_s5 = [resting(7, Side::Sell, 5, 100, 100, FeeTreatment::Adr0014)];
        let res_close = oracle_aof
            .evaluate_margin(&MarginQuery {
                account: AccountId(1),
                collateral_quanta: 1_000,
                fee_treatment: FeeTreatment::Adr0014,
                positions: &pos_q5,
                resting_orders: &rest_s5,
                candidate: None,
            })
            .unwrap();
        assert_eq!(res_close.initial_margin_positions_only, 50);
        assert_eq!(res_close.required_with_orders, 0);

        // B19: cash_dp 0, 2, 6, 8 all match LinearTierTable identically (including multi-tier).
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
        let table = LinearTierTable::new(multi_tiers.to_vec(), 1).unwrap();
        let (im_table, mm_table) = table.margin_for_lots(10, 100, 1, 1, 1).unwrap();
        let pos_10 = [pos(7, 10, 100)];
        for dp in [0_u32, 2, 6, 8] {
            let oracle =
                MarginRsOracle::new(&multi_tiers, dp, FillSubsetSemantics::WorstCaseFillSubset)
                    .unwrap();
            let r = oracle
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &pos_10,
                    resting_orders: &[],
                    candidate: None,
                })
                .unwrap();
            assert_eq!(r.initial_margin_positions_only, im_table, "cash_dp={dp}");
            assert_eq!(r.maintenance_margin, mm_table, "cash_dp={dp}");
        }

        // B31: MarginRsOracle matches LinearTierTable single ceiling when contract_den = 2.
        let b31_tiers = [LinearMarginTier {
            floor_notional: 0,
            im_bps: 6_000,
            mm_bps: 6_000,
        }];
        let b31_table = LinearTierTable::new(b31_tiers.to_vec(), 1).unwrap();
        let b31_oracle =
            MarginRsOracle::new(&b31_tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
        let b31_pos = [PositionEntry {
            contract_den: 2,
            ..pos(1, 1, 3)
        }];
        let (im_b31, _) = b31_table.margin_for_lots(1, 3, 1, 1, 2).unwrap();
        let res_b31 = b31_oracle
            .evaluate_margin(&MarginQuery {
                account: AccountId(1),
                collateral_quanta: 0,
                fee_treatment: FeeTreatment::RestingFeesIncluded,
                positions: &b31_pos,
                resting_orders: &[],
                candidate: None,
            })
            .unwrap();
        assert_eq!(im_b31, 1);
        assert_eq!(res_b31.initial_margin_positions_only, 1);

        // B20: no panics on cash_dp > 28, huge floor_notional, huge mark, or zero multipliers.
        assert!(MarginRsOracle::new(&tiers, 29, FillSubsetSemantics::WorstCaseFillSubset).is_err());
        let big_floor = [
            LinearMarginTier {
                floor_notional: 0,
                im_bps: 1_000,
                mm_bps: 500,
            },
            LinearMarginTier {
                floor_notional: 1_u128 << 100,
                im_bps: 2_000,
                mm_bps: 500,
            },
        ];
        assert!(
            MarginRsOracle::new(&big_floor, 0, FillSubsetSemantics::WorstCaseFillSubset).is_err()
        );
        let oracle_0 =
            MarginRsOracle::new(&tiers, 0, FillSubsetSemantics::WorstCaseFillSubset).unwrap();
        let huge_pos = [pos(7, 1, 1_u128 << 100)];
        assert!(
            oracle_0
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &huge_pos,
                    resting_orders: &[],
                    candidate: None,
                })
                .is_err()
        );
        let zero_mark_pos = [pos(7, 1, 0)];
        assert!(
            oracle_0
                .evaluate_margin(&MarginQuery {
                    account: AccountId(1),
                    collateral_quanta: 0,
                    fee_treatment: FeeTreatment::RestingFeesIncluded,
                    positions: &zero_mark_pos,
                    resting_orders: &[],
                    candidate: None,
                })
                .is_err()
        );
    }
}

#[cfg(feature = "decimal")]
mod decimal_tests {
    use std::collections::BTreeMap;

    use risk_rs::{
        Decimal, Delta, ExpiryBucket, Gamma, GreeksLimits, GreeksPosition, GreeksTotals,
        PortfolioGreeks, RhoPerRatePoint, StressEngine, StressPosition, StressScenario,
        ThetaPerDay, UnderlyingId, UnderlyingShock, UnitGreeks, Vanna, VegaPerVolPoint, Volga,
    };

    use super::*;

    #[test]
    fn pr_r2_issue26_and_30_stress_engine_empty_and_500x15_parity() {
        // B21: empty scenarios must fail check_stress_budget.
        let empty = StressEngine::new(vec![]);
        let p = [StressPosition {
            instrument_id: InstrumentId(1),
            underlying_id: UnderlyingId(1),
            contracts: Decimal::new(-1_000_000, 0),
            multiplier: Decimal::ONE,
            current_value: Decimal::ONE,
            spot_price: Decimal::new(100, 0),
            unit_greeks: UnitGreeks::default(),
        }];
        assert_eq!(
            empty.check_stress_budget(&p, Decimal::ZERO).unwrap_err(),
            RejectReason::InvalidState
        );

        // 500x15 Taylor grid: verify exact parity against naive per-position formula.
        let scenarios: Vec<StressScenario> = (0..15_u64)
            .map(|s| {
                let mut shocks = BTreeMap::new();
                for u in 0..10_u64 {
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
        let ug = UnitGreeks {
            delta: Delta(Decimal::new(55, 2)),
            gamma: Gamma(Decimal::new(12, 4)),
            vega: VegaPerVolPoint(Decimal::new(1234, 2)),
            theta: ThetaPerDay(Decimal::new(-321, 2)),
            rho: RhoPerRatePoint(Decimal::new(77, 2)),
            vanna: Vanna(Decimal::new(3, 3)),
            volga: Volga(Decimal::new(4, 3)),
        };
        let positions: Vec<StressPosition> = (0..500_u64)
            .map(|i| StressPosition {
                instrument_id: InstrumentId(i),
                underlying_id: UnderlyingId(i % 10),
                contracts: Decimal::new(if i % 2 == 0 { 10 } else { -7 }, 0),
                multiplier: Decimal::new(100, 0),
                current_value: Decimal::new(1234, 2),
                spot_price: Decimal::new(6_512_345, 2),
                unit_greeks: ug,
            })
            .collect();
        let engine = StressEngine::new(scenarios.clone());
        let report = engine.evaluate(&positions).unwrap();

        let half = Decimal::new(5, 1);
        for sc in &scenarios {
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

    #[test]
    fn pr_r2_issue30_greeks_apply_fill_parity() {
        let ug = UnitGreeks {
            delta: Delta(Decimal::new(55, 2)),
            gamma: Gamma(Decimal::new(12, 4)),
            vega: VegaPerVolPoint(Decimal::new(1234, 2)),
            theta: ThetaPerDay(Decimal::new(-321, 2)),
            rho: RhoPerRatePoint(Decimal::new(77, 2)),
            vanna: Vanna(Decimal::new(3, 3)),
            volga: Volga(Decimal::new(4, 3)),
        };
        let mut positions = vec![
            GreeksPosition {
                instrument_id: InstrumentId(1),
                underlying_id: UnderlyingId(1),
                bucket: ExpiryBucket::OneToSevenDays,
                contracts: Decimal::from(10),
                multiplier: Decimal::from(100),
                underlying_price: Decimal::new(6_500_000, 2),
                beta: Decimal::new(11, 1),
                unit_greeks: ug,
            },
            GreeksPosition {
                instrument_id: InstrumentId(2),
                underlying_id: UnderlyingId(2),
                bucket: ExpiryBucket::SevenToThirtyDays,
                contracts: Decimal::from(-5),
                multiplier: Decimal::from(100),
                underlying_price: Decimal::new(3_000_000, 2),
                beta: Decimal::ONE,
                unit_greeks: ug,
            },
        ];
        let mut pg = PortfolioGreeks::from_positions(&positions).unwrap();

        let fill_delta = GreeksTotals::from_scaled(
            Decimal::from(300),
            Decimal::new(6_500_000, 2),
            Decimal::new(11, 1),
            &ug,
        )
        .unwrap();
        pg.apply_fill(UnderlyingId(1), ExpiryBucket::OneToSevenDays, fill_delta)
            .unwrap();

        positions[0].contracts += Decimal::from(3);
        let pg_rebuilt = PortfolioGreeks::from_positions(&positions).unwrap();
        assert_eq!(pg, pg_rebuilt);

        let mut limits = GreeksLimits::default();
        limits.bucket_limits.insert(
            ExpiryBucket::OneToSevenDays,
            (Some(Decimal::from(100)), Some(Decimal::from(100_000))),
        );
        assert!(
            pg.evaluate_with_greeks(
                &limits,
                UnderlyingId(1),
                ExpiryBucket::OneToSevenDays,
                Side::Buy,
                Decimal::from(1),
                Decimal::from(100),
                Decimal::new(6_500_000, 2),
                Decimal::new(11, 1),
                &ug,
            )
            .is_ok()
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn pr_r2_issue25_greeks_serde_json_roundtrip() {
        use std::fmt;

        use serde::de::{self, IntoDeserializer, SeqAccess, Visitor};
        use serde::ser::{
            self, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple, SerializeTupleStruct,
        };
        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone)]
        enum Val {
            Bool(bool),
            I64(i64),
            U64(u64),
            F64(f64),
            Str(String),
            Option(Option<Box<Val>>),
            UnitVariant(String),
            Seq(Vec<Val>),
        }

        #[derive(Debug)]
        struct SerErr(String);
        impl fmt::Display for SerErr {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl std::error::Error for SerErr {}
        impl ser::Error for SerErr {
            fn custom<T: fmt::Display>(msg: T) -> Self {
                Self(msg.to_string())
            }
        }
        impl de::Error for SerErr {
            fn custom<T: fmt::Display>(msg: T) -> Self {
                Self(msg.to_string())
            }
        }

        struct StrictJsonSer;
        struct SeqBuf(Vec<Val>);
        struct StructBuf(Vec<Val>);
        struct MapKeyGuard;

        impl ser::Serializer for StrictJsonSer {
            type Ok = Val;
            type Error = SerErr;
            type SerializeSeq = SeqBuf;
            type SerializeTuple = SeqBuf;
            type SerializeTupleStruct = SeqBuf;
            type SerializeTupleVariant = SeqBuf;
            type SerializeMap = MapKeyGuard;
            type SerializeStruct = StructBuf;
            type SerializeStructVariant = StructBuf;

            fn serialize_bool(self, v: bool) -> Result<Val, SerErr> {
                Ok(Val::Bool(v))
            }
            fn serialize_i8(self, v: i8) -> Result<Val, SerErr> {
                Ok(Val::I64(i64::from(v)))
            }
            fn serialize_i16(self, v: i16) -> Result<Val, SerErr> {
                Ok(Val::I64(i64::from(v)))
            }
            fn serialize_i32(self, v: i32) -> Result<Val, SerErr> {
                Ok(Val::I64(i64::from(v)))
            }
            fn serialize_i64(self, v: i64) -> Result<Val, SerErr> {
                Ok(Val::I64(v))
            }
            fn serialize_u8(self, v: u8) -> Result<Val, SerErr> {
                Ok(Val::U64(u64::from(v)))
            }
            fn serialize_u16(self, v: u16) -> Result<Val, SerErr> {
                Ok(Val::U64(u64::from(v)))
            }
            fn serialize_u32(self, v: u32) -> Result<Val, SerErr> {
                Ok(Val::U64(u64::from(v)))
            }
            fn serialize_u64(self, v: u64) -> Result<Val, SerErr> {
                Ok(Val::U64(v))
            }
            fn serialize_f32(self, v: f32) -> Result<Val, SerErr> {
                Ok(Val::F64(f64::from(v)))
            }
            fn serialize_f64(self, v: f64) -> Result<Val, SerErr> {
                Ok(Val::F64(v))
            }
            fn serialize_char(self, v: char) -> Result<Val, SerErr> {
                Ok(Val::Str(v.to_string()))
            }
            fn serialize_str(self, v: &str) -> Result<Val, SerErr> {
                Ok(Val::Str(v.to_owned()))
            }
            fn serialize_bytes(self, _: &[u8]) -> Result<Val, SerErr> {
                Err(SerErr("bytes unsupported".into()))
            }
            fn serialize_none(self) -> Result<Val, SerErr> {
                Ok(Val::Option(None))
            }
            fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<Val, SerErr> {
                Ok(Val::Option(Some(Box::new(v.serialize(StrictJsonSer)?))))
            }
            fn serialize_unit(self) -> Result<Val, SerErr> {
                Ok(Val::Seq(Vec::new()))
            }
            fn serialize_unit_struct(self, _: &'static str) -> Result<Val, SerErr> {
                Ok(Val::Seq(Vec::new()))
            }
            fn serialize_unit_variant(
                self,
                _: &'static str,
                _: u32,
                variant: &'static str,
            ) -> Result<Val, SerErr> {
                Ok(Val::UnitVariant(variant.to_owned()))
            }
            fn serialize_newtype_struct<T: ?Sized + Serialize>(
                self,
                _: &'static str,
                v: &T,
            ) -> Result<Val, SerErr> {
                v.serialize(StrictJsonSer)
            }
            fn serialize_newtype_variant<T: ?Sized + Serialize>(
                self,
                _: &'static str,
                _: u32,
                _: &'static str,
                _: &T,
            ) -> Result<Val, SerErr> {
                Err(SerErr("newtype variant unsupported".into()))
            }
            fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, SerErr> {
                Ok(SeqBuf(Vec::with_capacity(len.unwrap_or(0))))
            }
            fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, SerErr> {
                Ok(SeqBuf(Vec::with_capacity(len)))
            }
            fn serialize_tuple_struct(
                self,
                _: &'static str,
                len: usize,
            ) -> Result<Self::SerializeTupleStruct, SerErr> {
                Ok(SeqBuf(Vec::with_capacity(len)))
            }
            fn serialize_tuple_variant(
                self,
                _: &'static str,
                _: u32,
                _: &'static str,
                _: usize,
            ) -> Result<Self::SerializeTupleVariant, SerErr> {
                Err(SerErr("tuple variant unsupported".into()))
            }
            fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, SerErr> {
                Ok(MapKeyGuard)
            }
            fn serialize_struct(
                self,
                _: &'static str,
                len: usize,
            ) -> Result<Self::SerializeStruct, SerErr> {
                Ok(StructBuf(Vec::with_capacity(len)))
            }
            fn serialize_struct_variant(
                self,
                _: &'static str,
                _: u32,
                _: &'static str,
                _: usize,
            ) -> Result<Self::SerializeStructVariant, SerErr> {
                Err(SerErr("struct variant unsupported".into()))
            }
        }

        impl SerializeSeq for SeqBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
                self.0.push(v.serialize(StrictJsonSer)?);
                Ok(())
            }
            fn end(self) -> Result<Val, SerErr> {
                Ok(Val::Seq(self.0))
            }
        }
        impl SerializeTuple for SeqBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
                self.0.push(v.serialize(StrictJsonSer)?);
                Ok(())
            }
            fn end(self) -> Result<Val, SerErr> {
                Ok(Val::Seq(self.0))
            }
        }
        impl SerializeTupleStruct for SeqBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
                self.0.push(v.serialize(StrictJsonSer)?);
                Ok(())
            }
            fn end(self) -> Result<Val, SerErr> {
                Ok(Val::Seq(self.0))
            }
        }
        impl ser::SerializeTupleVariant for SeqBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
                Err(SerErr("tuple variant unsupported".into()))
            }
            fn end(self) -> Result<Val, SerErr> {
                Err(SerErr("tuple variant unsupported".into()))
            }
        }
        impl SerializeStruct for StructBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                _: &'static str,
                v: &T,
            ) -> Result<(), SerErr> {
                self.0.push(v.serialize(StrictJsonSer)?);
                Ok(())
            }
            fn end(self) -> Result<Val, SerErr> {
                Ok(Val::Seq(self.0))
            }
        }
        impl ser::SerializeStructVariant for StructBuf {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                _: &'static str,
                _: &T,
            ) -> Result<(), SerErr> {
                Err(SerErr("struct variant unsupported".into()))
            }
            fn end(self) -> Result<Val, SerErr> {
                Err(SerErr("struct variant unsupported".into()))
            }
        }
        impl SerializeMap for MapKeyGuard {
            type Ok = Val;
            type Error = SerErr;
            fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
                // Enforce JSON rule: map keys must be strings (BTreeMap<K, V> without map_as_vec
                // would invoke serialize_map and fail here on enum/tuple keys).
                Err(SerErr("key must be a string".into()))
            }
            fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
                Ok(())
            }
            fn end(self) -> Result<Val, SerErr> {
                Err(SerErr("unexpected map".into()))
            }
        }

        struct ValDe(Val);
        struct SeqDe(std::vec::IntoIter<Val>);

        impl<'de> SeqAccess<'de> for SeqDe {
            type Error = SerErr;
            fn next_element_seed<T: de::DeserializeSeed<'de>>(
                &mut self,
                seed: T,
            ) -> Result<Option<T::Value>, SerErr> {
                match self.0.next() {
                    Some(v) => seed.deserialize(ValDe(v)).map(Some),
                    None => Ok(None),
                }
            }
        }

        impl<'de> de::Deserializer<'de> for ValDe {
            type Error = SerErr;
            fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
                match self.0 {
                    Val::Bool(b) => visitor.visit_bool(b),
                    Val::I64(i) => visitor.visit_i64(i),
                    Val::U64(u) => visitor.visit_u64(u),
                    Val::F64(f) => visitor.visit_f64(f),
                    Val::Str(s) => visitor.visit_string(s),
                    Val::Option(None) => visitor.visit_none(),
                    Val::Option(Some(v)) => visitor.visit_some(ValDe(*v)),
                    Val::UnitVariant(s) => visitor.visit_string(s),
                    Val::Seq(vec) => visitor.visit_seq(SeqDe(vec.into_iter())),
                }
            }
            fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerErr> {
                match self.0 {
                    Val::Option(None) => visitor.visit_none(),
                    Val::Option(Some(v)) => visitor.visit_some(ValDe(*v)),
                    other => visitor.visit_some(ValDe(other)),
                }
            }
            fn deserialize_newtype_struct<V: Visitor<'de>>(
                self,
                _: &'static str,
                visitor: V,
            ) -> Result<V::Value, SerErr> {
                visitor.visit_newtype_struct(self)
            }
            fn deserialize_enum<V: Visitor<'de>>(
                self,
                _: &'static str,
                _: &'static [&'static str],
                visitor: V,
            ) -> Result<V::Value, SerErr> {
                match self.0 {
                    Val::UnitVariant(s) | Val::Str(s) => visitor.visit_enum(s.into_deserializer()),
                    _ => Err(SerErr("expected unit variant".into())),
                }
            }
            fn deserialize_struct<V: Visitor<'de>>(
                self,
                _: &'static str,
                _: &'static [&'static str],
                visitor: V,
            ) -> Result<V::Value, SerErr> {
                self.deserialize_any(visitor)
            }
            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
                byte_buf unit unit_struct seq tuple tuple_struct map identifier ignored_any
            }
        }

        let ug = UnitGreeks {
            delta: Delta(Decimal::new(5, 1)),
            gamma: Gamma(Decimal::new(2, 2)),
            vega: VegaPerVolPoint(Decimal::new(4, 1)),
            theta: ThetaPerDay(Decimal::new(-1, 1)),
            rho: RhoPerRatePoint(Decimal::new(1, 1)),
            vanna: Vanna(Decimal::new(1, 3)),
            volga: Volga(Decimal::new(2, 3)),
        };
        let pg = PortfolioGreeks::from_positions(&[
            GreeksPosition {
                instrument_id: InstrumentId(1),
                underlying_id: UnderlyingId(10),
                bucket: ExpiryBucket::ZeroToOneDay,
                contracts: Decimal::from(10),
                multiplier: Decimal::from(100),
                underlying_price: Decimal::from(100),
                beta: Decimal::ONE,
                unit_greeks: ug,
            },
            GreeksPosition {
                instrument_id: InstrumentId(2),
                underlying_id: UnderlyingId(20),
                bucket: ExpiryBucket::OverNinetyDays,
                contracts: Decimal::from(-4),
                multiplier: Decimal::from(50),
                underlying_price: Decimal::from(250),
                beta: Decimal::new(12, 1),
                unit_greeks: ug,
            },
        ])
        .unwrap();

        let encoded = pg.serialize(StrictJsonSer).unwrap();
        let decoded = PortfolioGreeks::deserialize(ValDe(encoded)).unwrap();
        assert_eq!(decoded, pg);

        let mut limits = GreeksLimits {
            max_abs_delta: Some(Decimal::from(1_000)),
            ..GreeksLimits::default()
        };
        limits
            .bucket_limits
            .insert(ExpiryBucket::ZeroToOneDay, (Some(Decimal::from(50)), None));
        let lim_encoded = limits.serialize(StrictJsonSer).unwrap();
        let lim_decoded = GreeksLimits::deserialize(ValDe(lim_encoded)).unwrap();
        assert_eq!(lim_decoded, limits);
    }
}
