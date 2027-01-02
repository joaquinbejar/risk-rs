//! Regression tests for Round-6 `risk-rs` issue #81 (`R4P-05`):
//! `IncrementalAccountCache::evaluate_candidate_versioned` patches a single
//! instrument's mark/index/resting-loss move across `state_version` bumps
//! without triggering a full `O(P + R)` rebuild.

use risk_rs::{
    AccountId, FeeModel, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
    InstrumentKind, LinearTierTable, NewOrderInput, PositionEntry, ProportionalFeeModel,
    RestingOrderExposure, Side, ZeroFeeModel, compute_order_risk_terms,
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

fn new_cache(sem: FillSubsetSemantics, fee: FeeTreatment) -> IncrementalAccountCache {
    IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap()
}

fn fresh_eval(
    sem: FillSubsetSemantics,
    fee: FeeTreatment,
    collateral: i128,
    positions: &[PositionEntry],
    resting: &[RestingOrderExposure],
    cand: &NewOrderInput,
    fee_model: &dyn FeeModel,
) -> (bool, i128, i128) {
    let mut truth = new_cache(sem, fee);
    truth.rebuild(positions, resting, 1);
    truth
        .evaluate_candidate_versioned(collateral, positions, resting, 1, cand, fee_model, None)
        .unwrap()
}

fn run_oscillating_mark_scenario(
    count: usize,
    steps: u64,
    sem: FillSubsetSemantics,
    fee: FeeTreatment,
    fee_model: &dyn FeeModel,
    update_resting_slice: bool,
) {
    let mut positions: Vec<PositionEntry> = (0..count as u64).map(|i| pos(i, 10, 100)).collect();
    let mut resting: Vec<RestingOrderExposure> = (0..count as u64)
        .map(|i| resting_with_fee(i, Side::Buy, 5, 105, 100, fee, fee_model))
        .collect();

    let mut cache = new_cache(sem, fee);
    let cand_init = perp(0, Side::Buy, 3, 105, 100);
    let first = cache
        .evaluate_candidate_versioned(
            10_000_000, &positions, &resting, 1, &cand_init, fee_model, None,
        )
        .unwrap();
    assert_eq!(
        first,
        fresh_eval(
            sem, fee, 10_000_000, &positions, &resting, &cand_init, fee_model
        )
    );
    assert_eq!(cache.stats().builds, 1);

    for step in 1..=steps {
        let m = if step % 2 == 1 { 101 } else { 100 };
        let version = step + 1;
        positions[0].mark_price_ticks = m;
        positions[0].index_price_ticks = m;
        if update_resting_slice {
            resting[0] = resting_with_fee(0, Side::Buy, 5, 105, m, fee, fee_model);
        }
        let cand = perp(0, Side::Buy, 3, 105, m);
        let got = cache
            .evaluate_candidate_versioned(
                10_000_000, &positions, &resting, version, &cand, fee_model, None,
            )
            .unwrap();
        let expected = fresh_eval(sem, fee, 10_000_000, &positions, &resting, &cand, fee_model);
        assert_eq!(
            got, expected,
            "parity mismatch at count={count} step={step} mark={m}"
        );
    }
    assert_eq!(
        cache.stats().builds,
        1,
        "versioned single-instrument mark oscillation must not rebuild (count={count})"
    );
}

#[test]
fn issue81_versioned_single_instrument_mark_move_avoids_rebuild_p_r_100_and_1000() {
    // Exact #81 scenarios: P = R = 100 and P = R = 1000, mark of inst 0 alternating 100/101
    // with state_version bumped on every call -> builds == 1 (+0 rebuilds).
    run_oscillating_mark_scenario(
        100,
        50,
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        &ZeroFeeModel,
        true,
    );
    run_oscillating_mark_scenario(
        1000,
        20,
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        &ZeroFeeModel,
        true,
    );

    // Also verify AllOrdersFilled + Adr0014 with proportional fees, both when host updates
    // resting[0] and when host leaves resting[0] at the old mark (repricing in-place).
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    run_oscillating_mark_scenario(
        100,
        20,
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        &fee_model,
        true,
    );
    run_oscillating_mark_scenario(
        100,
        20,
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        &fee_model,
        false,
    );
}

#[test]
fn issue81_versioned_non_candidate_lot_term_and_resting_changes_still_rebuild() {
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee = FeeTreatment::RestingFeesIncluded;
    let mut positions: Vec<PositionEntry> = (0..100_u64).map(|i| pos(i, 10, 100)).collect();
    let mut resting: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|i| resting_with_fee(i, Side::Buy, 5, 100, 100, fee, &ZeroFeeModel))
        .collect();

    let mut cache = new_cache(sem, fee);
    let cand0 = perp(0, Side::Buy, 2, 100, 100);
    let mut ver = 1_u64;
    let _ = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(cache.stats().builds, 1);

    // 1) Non-candidate instrument (inst 1) position mark changes -> MUST rebuild.
    ver += 1;
    positions[1].mark_price_ticks = 105;
    positions[1].index_price_ticks = 105;
    let got_non_cand_pos = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_non_cand_pos,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 2);

    // 2) Non-candidate instrument (inst 2) resting order mark/losses change -> MUST rebuild.
    ver += 1;
    resting[2] = resting_with_fee(2, Side::Buy, 5, 100, 108, fee, &ZeroFeeModel);
    let got_non_cand_rest = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_non_cand_rest,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 3);

    // 3) Candidate instrument (inst 0) position_lots changes -> MUST rebuild.
    ver += 1;
    positions[0].position_lots = 25;
    let got_lots = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_lots,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 4);

    // 4) Candidate instrument (inst 0) resting order qty_lots changes -> MUST rebuild.
    ver += 1;
    resting[0] = resting_with_fee(0, Side::Buy, 8, 100, 100, fee, &ZeroFeeModel);
    let got_rest_qty = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_rest_qty,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 5);

    // 5) Adding a resting order on inst 0 -> MUST rebuild.
    ver += 1;
    resting.push(resting_with_fee(
        0,
        Side::Sell,
        3,
        102,
        100,
        fee,
        &ZeroFeeModel,
    ));
    let got_rest_add = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_rest_add,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 6);

    // 6) Removing a resting order on inst 0 -> MUST rebuild.
    ver += 1;
    resting.pop();
    let got_rest_rm = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand0,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_rest_rm,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand0,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 7);

    // 7) Candidate instrument contract terms differ -> MUST rebuild.
    ver += 1;
    let mut cand_diff_terms = cand0;
    cand_diff_terms.contract_num = 2;
    let got_terms = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand_diff_terms,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_terms,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand_diff_terms,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 8);
}

#[test]
fn issue81_alternating_versioned_and_hashed_evaluate_candidate_interop() {
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee = FeeTreatment::RestingFeesIncluded;
    let mut positions: Vec<PositionEntry> = (0..100_u64).map(|i| pos(i, 10, 100)).collect();
    let mut resting: Vec<RestingOrderExposure> = (0..100_u64)
        .map(|i| resting_with_fee(i, Side::Buy, 5, 105, 100, fee, &ZeroFeeModel))
        .collect();

    let mut cache = new_cache(sem, fee);
    let mut ver = 1_u64;

    // Initial versioned call builds once.
    let cand100 = perp(0, Side::Buy, 2, 105, 100);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting,
                ver,
                &cand100,
                &ZeroFeeModel,
                None,
            )
            .unwrap(),
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand100,
            &ZeroFeeModel
        )
    );
    assert_eq!(cache.stats().builds, 1);

    // Interleave versioned (version bump) and hashed `evaluate_candidate` calls across mark moves.
    for step in 1..=20_u128 {
        let m = 100 + step;
        positions[0].mark_price_ticks = m;
        positions[0].index_price_ticks = m;
        resting[0] = resting_with_fee(0, Side::Buy, 5, 105, m, fee, &ZeroFeeModel);
        let cand = perp(0, Side::Buy, 2, 105, m);

        let expected = fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand,
            &ZeroFeeModel,
        );
        let got = if step % 2 == 1 {
            ver += 1;
            cache
                .evaluate_candidate_versioned(
                    1_000_000,
                    &positions,
                    &resting,
                    ver,
                    &cand,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap()
        } else {
            cache
                .evaluate_candidate(1_000_000, &positions, &resting, &cand, &ZeroFeeModel, None)
                .unwrap()
        };
        assert_eq!(got, expected, "interop mismatch at step={step}");
    }

    // Also follow a hashed `evaluate_candidate` call with a versioned call at the next version
    // where host slices match the hashed update (no new mark move).
    ver += 1;
    let cand_last = perp(0, Side::Buy, 2, 105, 120);
    let got_tail = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand_last,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_tail,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand_last,
            &ZeroFeeModel
        )
    );

    // And follow with `on_mark_with_losses` + `ack_state_version` + `evaluate_candidate_versioned`.
    ver += 1;
    positions[0].mark_price_ticks = 121;
    positions[0].index_price_ticks = 121;
    resting[0] = resting_with_fee(0, Side::Buy, 5, 105, 121, fee, &ZeroFeeModel);
    cache
        .on_mark_with_losses(
            InstrumentId(0),
            121,
            121,
            resting[0].frag_loss_quanta,
            resting[0].raw_loss_quanta.max(0),
        )
        .unwrap();
    cache.ack_state_version(ver);
    let cand_ack = perp(0, Side::Buy, 2, 105, 121);
    let got_ack = cache
        .evaluate_candidate_versioned(
            1_000_000,
            &positions,
            &resting,
            ver,
            &cand_ack,
            &ZeroFeeModel,
            None,
        )
        .unwrap();
    assert_eq!(
        got_ack,
        fresh_eval(
            sem,
            fee,
            1_000_000,
            &positions,
            &resting,
            &cand_ack,
            &ZeroFeeModel
        )
    );
    assert_eq!(
        cache.stats().builds,
        1,
        "interleaved versioned/hashed/on_mark_with_losses+ack calls must stay at 1 build"
    );
}
