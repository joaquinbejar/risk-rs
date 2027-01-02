//! Regression tests for Round-7 `risk-rs` issue #85 (`N4-03`):
//! `IncrementalAccountCache` must NOT persist a candidate-only mark into `self.lines`;
//! candidate marks that differ from the host slices must be applied as a non-mutating
//! single-evaluation overlay so call history never diverges from a fresh cache.

use risk_rs::{
    AccountId, FeeModel, FeeTreatment, FillSubsetSemantics, IncrementalAccountCache, InstrumentId,
    InstrumentKind, LinearMarginTier, LinearTierTable, NewOrderInput, PositionEntry,
    ProportionalFeeModel, RestingOrderExposure, Side, ZeroFeeModel, compute_order_risk_terms,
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

#[allow(clippy::too_many_arguments)]
fn resting_with_fee(
    inst: u64,
    kind: InstrumentKind,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> RestingOrderExposure {
    let (fl, rl, res, _, _) = compute_order_risk_terms(
        InstrumentId(inst),
        kind,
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
        kind,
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
        res_excluded: kind == InstrumentKind::Spot && side == Side::Buy,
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

fn fresh_hashed(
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
        .evaluate_candidate(collateral, positions, resting, cand, fee_model, None)
        .unwrap()
}

fn fresh_versioned(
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

#[test]
fn issue85_scenario_a_candidate_mark_does_not_persist_across_calls() {
    // Exact #85 Scenario A (deterministic):
    // Flat 10% IM. Positions: long 10 of inst 1 @ mark 100 (IM 100). Collateral 105.
    // Candidate Buy 1 of inst 2 @ 100: rejected, requirement 110.
    // One candidate on inst 1 arrives with mark 50 (slices unchanged).
    // Repeating the first call with identical arguments MUST still return (false, 105, 110),
    // NOT (true, 105, 60)!
    for (sem, fee) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        ),
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
        ),
        (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014),
    ] {
        let mut positions = vec![pos(1, 10, 100)];
        let resting: Vec<RestingOrderExposure> = Vec::new();
        let cand_inst2 = perp(2, Side::Buy, 1, 100, 100);
        let cand_inst1_m50 = perp(1, Side::Buy, 1, 50, 50);

        // 1) Hashed `evaluate_candidate` path:
        let mut cache_h = new_cache(sem, fee);
        let first = cache_h
            .evaluate_candidate(105, &positions, &resting, &cand_inst2, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(first, (false, 105, 110));

        let mid = cache_h
            .evaluate_candidate(
                105,
                &positions,
                &resting,
                &cand_inst1_m50,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            mid,
            fresh_hashed(
                sem,
                fee,
                105,
                &positions,
                &resting,
                &cand_inst1_m50,
                &ZeroFeeModel
            )
        );
        assert_eq!(mid, (true, 105, 55));

        let repeated = cache_h
            .evaluate_candidate(105, &positions, &resting, &cand_inst2, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(
            repeated,
            (false, 105, 110),
            "candidate-only mark 50 on inst 1 must NOT persist across calls ({sem:?}, {fee:?})"
        );
        assert_eq!(
            repeated,
            fresh_hashed(
                sem,
                fee,
                105,
                &positions,
                &resting,
                &cand_inst2,
                &ZeroFeeModel
            )
        );

        // 2) Versioned `evaluate_candidate_versioned` path (same state_version):
        let mut cache_v = new_cache(sem, fee);
        let v_first = cache_v
            .evaluate_candidate_versioned(
                105,
                &positions,
                &resting,
                1,
                &cand_inst2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(v_first, (false, 105, 110));

        let v_mid = cache_v
            .evaluate_candidate_versioned(
                105,
                &positions,
                &resting,
                1,
                &cand_inst1_m50,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(v_mid, (true, 105, 55));

        let v_repeated = cache_v
            .evaluate_candidate_versioned(
                105,
                &positions,
                &resting,
                1,
                &cand_inst2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            v_repeated,
            (false, 105, 110),
            "versioned candidate-only mark must NOT persist across calls ({sem:?}, {fee:?})"
        );

        // Adding unrelated position on inst 3 matches fresh cache on both paths:
        positions.push(pos(3, 1, 10));
        let h_after = cache_h
            .evaluate_candidate(105, &positions, &resting, &cand_inst2, &ZeroFeeModel, None)
            .unwrap();
        let v_after = cache_v
            .evaluate_candidate_versioned(
                105,
                &positions,
                &resting,
                2,
                &cand_inst2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let exp_after = fresh_hashed(
            sem,
            fee,
            105,
            &positions,
            &resting,
            &cand_inst2,
            &ZeroFeeModel,
        );
        assert_eq!(exp_after, (false, 105, 111));
        assert_eq!(h_after, exp_after);
        assert_eq!(v_after, exp_after);
    }
}

#[test]
fn issue85_scenario_a_with_resting_orders_does_not_persist_overlay_losses() {
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    for (sem, fee) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        ),
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
        ),
        (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014),
    ] {
        let positions = vec![pos(1, 10, 100)];
        let resting = vec![resting_with_fee(
            1,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            5,
            105,
            100,
            fee,
            &fee_model,
        )];
        let cand_inst2 = perp(2, Side::Buy, 1, 100, 100);
        let cand_inst1_m120 = perp(1, Side::Buy, 1, 120, 120);

        let exp2 = fresh_hashed(
            sem,
            fee,
            1_000,
            &positions,
            &resting,
            &cand_inst2,
            &fee_model,
        );
        let exp1 = fresh_hashed(
            sem,
            fee,
            1_000,
            &positions,
            &resting,
            &cand_inst1_m120,
            &fee_model,
        );

        let mut cache_h = new_cache(sem, fee);
        assert_eq!(
            cache_h
                .evaluate_candidate(1_000, &positions, &resting, &cand_inst2, &fee_model, None)
                .unwrap(),
            exp2
        );
        assert_eq!(
            cache_h
                .evaluate_candidate(
                    1_000,
                    &positions,
                    &resting,
                    &cand_inst1_m120,
                    &fee_model,
                    None
                )
                .unwrap(),
            exp1
        );
        assert_eq!(
            cache_h
                .evaluate_candidate(1_000, &positions, &resting, &cand_inst2, &fee_model, None)
                .unwrap(),
            exp2
        );

        let mut cache_v = new_cache(sem, fee);
        assert_eq!(
            cache_v
                .evaluate_candidate_versioned(
                    1_000,
                    &positions,
                    &resting,
                    1,
                    &cand_inst2,
                    &fee_model,
                    None
                )
                .unwrap(),
            exp2
        );
        assert_eq!(
            cache_v
                .evaluate_candidate_versioned(
                    1_000,
                    &positions,
                    &resting,
                    1,
                    &cand_inst1_m120,
                    &fee_model,
                    None
                )
                .unwrap(),
            exp1
        );
        assert_eq!(
            cache_v
                .evaluate_candidate_versioned(
                    1_000,
                    &positions,
                    &resting,
                    1,
                    &cand_inst2,
                    &fee_model,
                    None
                )
                .unwrap(),
            exp2
        );
    }
}

#[test]
fn issue85_scenario_b_mark_round_trip_a_b_a_matches_fresh_cache() {
    // Exact #85 Scenario B (host fully consistent, mark goes A -> B -> A: 89 -> 76 -> 89):
    // resting=[(2, Buy, 2, 76, 89, 0)]
    // history:
    //   add Buy 2@76 inst 2 mark 89
    //   eval Buy 19@106 inst 2 mark 76 (candidate mark 76 while host is at 89)
    //   host catches up inst 2 -> 76
    //   mark inst 2 -> 89 (round-trip back to 89!)
    //   eval Buy 20@123 inst 3 mark 100 -> MUST return (true, 1000, 678), NOT 676!
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee = FeeTreatment::RestingFeesIncluded;

    let positions: Vec<PositionEntry> = Vec::new();
    let mut resting = vec![resting_with_fee(
        2,
        InstrumentKind::LinearFutureOrPerp,
        Side::Buy,
        2,
        76,
        89,
        fee,
        &ZeroFeeModel,
    )];

    let cand_inst2_m76 = perp(2, Side::Buy, 19, 106, 76);
    let cand_inst2_m89 = perp(2, Side::Buy, 1, 89, 89);
    let cand_inst3_m100 = perp(3, Side::Buy, 20, 123, 100);

    // 1) Hashed `evaluate_candidate` path (A -> B -> A with and without an intermediate eval at B):
    for eval_at_b in [false, true] {
        let mut cache_h = new_cache(sem, fee);
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            89,
            fee,
            &ZeroFeeModel,
        );
        cache_h.rebuild(&positions, &resting, 1);

        // Candidate on inst 2 carries mark 76 while host slice is at 89.
        let r_overlay = cache_h
            .evaluate_candidate(
                1_000,
                &positions,
                &resting,
                &cand_inst2_m76,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            r_overlay,
            fresh_hashed(
                sem,
                fee,
                1_000,
                &positions,
                &resting,
                &cand_inst2_m76,
                &ZeroFeeModel
            )
        );

        // Host catches up inst 2 -> 76.
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            76,
            fee,
            &ZeroFeeModel,
        );
        if eval_at_b {
            let r_b = cache_h
                .evaluate_candidate(
                    1_000,
                    &positions,
                    &resting,
                    &cand_inst2_m76,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap();
            assert_eq!(
                r_b,
                fresh_hashed(
                    sem,
                    fee,
                    1_000,
                    &positions,
                    &resting,
                    &cand_inst2_m76,
                    &ZeroFeeModel
                )
            );
        }

        // Host marks inst 2 back -> 89 (hash matches initial state!).
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            89,
            fee,
            &ZeroFeeModel,
        );

        let got = cache_h
            .evaluate_candidate(
                1_000,
                &positions,
                &resting,
                &cand_inst3_m100,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let expected = fresh_hashed(
            sem,
            fee,
            1_000,
            &positions,
            &resting,
            &cand_inst3_m100,
            &ZeroFeeModel,
        );
        assert_eq!(expected, (true, 1_000, 678));
        assert_eq!(
            got, expected,
            "hashed A->B->A round-trip (eval_at_b={eval_at_b}) must return 678, not 676"
        );
    }

    // 2) Versioned `evaluate_candidate_versioned` path:
    for eval_at_b in [false, true] {
        let mut cache_v = new_cache(sem, fee);
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            89,
            fee,
            &ZeroFeeModel,
        );
        cache_v.rebuild(&positions, &resting, 1);

        let r_overlay = cache_v
            .evaluate_candidate_versioned(
                1_000,
                &positions,
                &resting,
                1,
                &cand_inst2_m76,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            r_overlay,
            fresh_versioned(
                sem,
                fee,
                1_000,
                &positions,
                &resting,
                &cand_inst2_m76,
                &ZeroFeeModel
            )
        );

        // Host catches up inst 2 -> 76 (version 2).
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            76,
            fee,
            &ZeroFeeModel,
        );
        if eval_at_b {
            let r_b = cache_v
                .evaluate_candidate_versioned(
                    1_000,
                    &positions,
                    &resting,
                    2,
                    &cand_inst2_m76,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap();
            assert_eq!(
                r_b,
                fresh_versioned(
                    sem,
                    fee,
                    1_000,
                    &positions,
                    &resting,
                    &cand_inst2_m76,
                    &ZeroFeeModel
                )
            );
        }

        // Host marks inst 2 back -> 89 (version 3).
        resting[0] = resting_with_fee(
            2,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            2,
            76,
            89,
            fee,
            &ZeroFeeModel,
        );
        let got = cache_v
            .evaluate_candidate_versioned(
                1_000,
                &positions,
                &resting,
                3,
                &cand_inst3_m100,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let expected = fresh_versioned(
            sem,
            fee,
            1_000,
            &positions,
            &resting,
            &cand_inst3_m100,
            &ZeroFeeModel,
        );
        assert_eq!(expected, (true, 1_000, 678));
        assert_eq!(
            got, expected,
            "versioned A->B->A round-trip (eval_at_b={eval_at_b}) must return 678"
        );

        // Also check same-version follow-up with inst 2 at 89:
        let got_2 = cache_v
            .evaluate_candidate_versioned(
                1_000,
                &positions,
                &resting,
                3,
                &cand_inst2_m89,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            got_2,
            fresh_versioned(
                sem,
                fee,
                1_000,
                &positions,
                &resting,
                &cand_inst2_m89,
                &ZeroFeeModel
            )
        );
    }
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi_excl: u64) -> u64 {
        lo + (self.next_u64() % (hi_excl - lo))
    }

    fn side(&mut self) -> Side {
        if self.next_u64() & 1 == 0 {
            Side::Buy
        } else {
            Side::Sell
        }
    }
}

fn kind_for_inst(inst: u64) -> InstrumentKind {
    match inst {
        1..=3 => InstrumentKind::LinearFutureOrPerp,
        4 => InstrumentKind::Spot,
        _ => InstrumentKind::Option,
    }
}

fn set_position(positions: &mut Vec<PositionEntry>, inst: u64, lots: i64, mark: u128) {
    let kind = kind_for_inst(inst);
    if let Some(p) = positions.iter_mut().find(|p| p.instrument_id.0 == inst) {
        p.position_lots = lots;
        p.mark_price_ticks = mark;
        p.index_price_ticks = mark;
    } else {
        positions.push(PositionEntry {
            instrument_id: InstrumentId(inst),
            kind,
            position_lots: lots,
            basis_quanta: 0,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        });
    }
}

fn sync_inst_mark(
    positions: &mut [PositionEntry],
    resting: &mut [RestingOrderExposure],
    inst: u64,
    mark: u128,
    fee: FeeTreatment,
    fee_model: &dyn FeeModel,
) {
    for p in positions.iter_mut() {
        if p.instrument_id.0 == inst {
            p.mark_price_ticks = mark;
            p.index_price_ticks = mark;
        }
    }
    for r in resting.iter_mut() {
        if r.instrument_id.0 == inst {
            *r = resting_with_fee(
                inst,
                r.kind,
                r.side,
                r.qty_lots,
                r.limit_price_ticks,
                mark,
                fee,
                fee_model,
            );
        }
    }
}

#[test]
fn issue85_fuzz_2000_seeds_lagging_and_consistent_host_zero_divergences() {
    let fee_model_prop = ProportionalFeeModel {
        max_rate_bps: 15,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    let configs = [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
        ),
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
        ),
        (FillSubsetSemantics::AllOrdersFilled, FeeTreatment::Adr0014),
    ];

    for seed in 0..2_000_u64 {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_0000_u64 ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (sem, fee) = configs[(seed as usize) % configs.len()];
        let fee_model: &dyn FeeModel = if seed % 3 == 0 {
            &fee_model_prop
        } else {
            &ZeroFeeModel
        };

        let mut positions: Vec<PositionEntry> = Vec::new();
        let mut resting: Vec<RestingOrderExposure> = Vec::new();
        let mut inst_marks = [100_u128; 6]; // index 1..=5

        // Three caches under test per seed:
        // - cache_a: `evaluate_candidate` (hashed, host slices may lag)
        // - cache_c: `evaluate_candidate_versioned` (versioned, host slices may lag)
        // - cache_e: `evaluate_candidate` + `evaluate_candidate_versioned` with consistent host slices
        let mut cache_a = new_cache(sem, fee);
        let mut cache_c = new_cache(sem, fee);
        let mut cache_e_h = new_cache(sem, fee);
        let mut cache_e_v = new_cache(sem, fee);
        let mut host_version = 1_u64;
        let mut prev_c_pos: Vec<PositionEntry> = Vec::new();
        let mut prev_c_rest: Vec<RestingOrderExposure> = Vec::new();
        let mut consistent_ver = 1_u64;
        let mut prev_e_pos: Vec<PositionEntry> = Vec::new();
        let mut prev_e_rest: Vec<RestingOrderExposure> = Vec::new();

        let steps = 16_usize;
        for step in 0..steps {
            let op = rng.range(0, 10);
            let inst = rng.range(1, 6);
            let kind = kind_for_inst(inst);

            match op {
                0..=2 => {
                    // Add/update position
                    let lots = if kind == InstrumentKind::Spot {
                        rng.range(0, 15) as i64
                    } else {
                        (rng.range(0, 31) as i64) - 15
                    };
                    let m = u128::from(rng.range(60, 140));
                    inst_marks[inst as usize] = m;
                    set_position(&mut positions, inst, lots, m);
                    sync_inst_mark(&mut positions, &mut resting, inst, m, fee, fee_model);
                    host_version += 1;
                }
                3..=5 => {
                    // Add resting order (possibly at stale or current mark)
                    let side = rng.side();
                    let qty = rng.range(1, 10);
                    let limit = u128::from(rng.range(60, 140));
                    let m = if rng.range(0, 3) == 0 {
                        u128::from(rng.range(60, 140))
                    } else {
                        inst_marks[inst as usize]
                    };
                    resting.push(resting_with_fee(
                        inst, kind, side, qty, limit, m, fee, fee_model,
                    ));
                    host_version += 1;
                }
                6 if !resting.is_empty() => {
                    // Remove a resting order
                    let idx = rng.range(0, resting.len() as u64) as usize;
                    resting.remove(idx);
                    host_version += 1;
                }
                7 | 8 => {
                    // Host updates mark on `inst` (sometimes A -> B -> A round-trip!)
                    let m = u128::from(rng.range(60, 140));
                    inst_marks[inst as usize] = m;
                    sync_inst_mark(&mut positions, &mut resting, inst, m, fee, fee_model);
                    host_version += 1;
                }
                _ => {
                    // Leave host slices unchanged (same version!)
                }
            }

            // Candidate may carry a mark different from host slices (`lagging` mode)!
            let cand_inst = rng.range(1, 6);
            let cand_kind = kind_for_inst(cand_inst);
            let cand_side = rng.side();
            let cand_qty = rng.range(1, 20);
            let cand_limit = u128::from(rng.range(60, 140));
            let cand_mark = if rng.range(0, 2) == 0 {
                u128::from(rng.range(60, 140))
            } else {
                inst_marks[cand_inst as usize]
            };
            let cand = NewOrderInput {
                instrument_id: InstrumentId(cand_inst),
                kind: cand_kind,
                side: cand_side,
                qty_lots: cand_qty,
                limit_price_ticks: cand_limit,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                mark_price_ticks: cand_mark,
                index_price_ticks: cand_mark,
                tick_size: 1,
                is_cancel: false,
                reduce_only: false,
                trigger: false,
            };
            let collateral = 1_000_i128;

            if positions != prev_c_pos || resting != prev_c_rest {
                host_version += 1;
                prev_c_pos.clone_from(&positions);
                prev_c_rest.clone_from(&resting);
            }

            // Lagging host slices (`cache_a` hashed, `cache_c` versioned) vs fresh cache:
            let exp_lag_h =
                fresh_hashed(sem, fee, collateral, &positions, &resting, &cand, fee_model);
            let exp_lag_v =
                fresh_versioned(sem, fee, collateral, &positions, &resting, &cand, fee_model);
            assert_eq!(exp_lag_h, exp_lag_v);

            let got_a = cache_a
                .evaluate_candidate(collateral, &positions, &resting, &cand, fee_model, None)
                .unwrap();
            assert_eq!(
                got_a, exp_lag_h,
                "cache_a (hashed, lagging host) diverged at seed={seed} step={step}"
            );

            let got_c = cache_c
                .evaluate_candidate_versioned(
                    collateral,
                    &positions,
                    &resting,
                    host_version,
                    &cand,
                    fee_model,
                    None,
                )
                .unwrap();
            assert_eq!(
                got_c, exp_lag_v,
                "cache_c (versioned, lagging host) diverged at seed={seed} step={step}"
            );

            // Consistent host (`cache_e`): host slices catch up to `cand_mark` before next step
            // (so slices always equal the latest mark before the next call, including A -> B -> A).
            let mut consistent_pos = positions.clone();
            let mut consistent_rest = resting.clone();
            sync_inst_mark(
                &mut consistent_pos,
                &mut consistent_rest,
                cand_inst,
                cand_mark,
                fee,
                fee_model,
            );
            if consistent_pos != prev_e_pos || consistent_rest != prev_e_rest {
                consistent_ver += 1;
                prev_e_pos.clone_from(&consistent_pos);
                prev_e_rest.clone_from(&consistent_rest);
            }

            let exp_e = fresh_hashed(
                sem,
                fee,
                collateral,
                &consistent_pos,
                &consistent_rest,
                &cand,
                fee_model,
            );
            let got_e_h = cache_e_h
                .evaluate_candidate(
                    collateral,
                    &consistent_pos,
                    &consistent_rest,
                    &cand,
                    fee_model,
                    None,
                )
                .unwrap();
            assert_eq!(
                got_e_h, exp_e,
                "cache_e (hashed, consistent host) diverged at seed={seed} step={step}"
            );
            let got_e_v = cache_e_v
                .evaluate_candidate_versioned(
                    collateral,
                    &consistent_pos,
                    &consistent_rest,
                    consistent_ver,
                    &cand,
                    fee_model,
                    None,
                )
                .unwrap();
            assert_eq!(
                got_e_v, exp_e,
                "cache_e (versioned, consistent host) diverged at seed={seed} step={step}"
            );

            // Mutate host slices for next step in consistent-host mode as well on alternating seeds:
            if seed % 2 == 1 {
                positions = consistent_pos;
                resting = consistent_rest;
                inst_marks[cand_inst as usize] = cand_mark;
            }
        }
    }
}

#[test]
fn issue85_mutators_with_lagging_candidate_marks_and_spot_buy_overlay() {
    let tiers = LinearTierTable::new(
        vec![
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
        ],
        1,
    )
    .unwrap();
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee = FeeTreatment::RestingFeesIncluded;

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, fee, tiers.clone()).unwrap();
    let mut positions = vec![
        pos(1, 10, 100),
        PositionEntry {
            instrument_id: InstrumentId(4),
            kind: InstrumentKind::Spot,
            position_lots: 5,
            basis_quanta: 500,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        },
        PositionEntry {
            instrument_id: InstrumentId(5),
            kind: InstrumentKind::Option,
            position_lots: -4,
            basis_quanta: 0,
            mark_price_ticks: 20,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        },
    ];
    let mut resting = vec![
        resting_with_fee(
            1,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            3,
            105,
            100,
            fee,
            &fee_model,
        ),
        resting_with_fee(
            4,
            InstrumentKind::Spot,
            Side::Buy,
            2,
            90,
            100,
            fee,
            &fee_model,
        ),
    ];
    cache.rebuild(&positions, &resting, 1);

    // Evaluate Spot Buy candidate with a different mark (overlay on Spot line) and Option mark=0:
    let cand_spot_buy = NewOrderInput {
        instrument_id: InstrumentId(4),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 80,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 80,
        index_price_ticks: 80,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    let cand_opt_zero = NewOrderInput {
        instrument_id: InstrumentId(5),
        kind: InstrumentKind::Option,
        side: Side::Buy,
        qty_lots: 2,
        limit_price_ticks: 5,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 0,
        index_price_ticks: 95,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    let cand_perp_lag = perp(1, Side::Buy, 2, 130, 130);

    let mut truth_spot =
        IncrementalAccountCache::new(AccountId(1), sem, fee, tiers.clone()).unwrap();
    truth_spot.rebuild(&positions, &resting, 1);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_spot_buy,
                &fee_model,
                None
            )
            .unwrap(),
        truth_spot
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_spot_buy,
                &fee_model,
                None
            )
            .unwrap()
    );
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_opt_zero,
                &fee_model,
                None
            )
            .unwrap(),
        truth_spot
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_opt_zero,
                &fee_model,
                None
            )
            .unwrap()
    );
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_perp_lag,
                &fee_model,
                None
            )
            .unwrap(),
        truth_spot
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                1,
                &cand_perp_lag,
                &fee_model,
                None
            )
            .unwrap()
    );

    // Apply mutator updates on inst 1 (position + mark_with_losses + ack_state_version):
    // Previous candidate overlays (Spot@80, Option@0, Perp@130) must NOT have polluted self.lines!
    positions[0].position_lots = 12;
    positions[0].mark_price_ticks = 95;
    positions[0].index_price_ticks = 95;
    resting[0] = resting_with_fee(
        1,
        InstrumentKind::LinearFutureOrPerp,
        Side::Buy,
        3,
        105,
        95,
        fee,
        &fee_model,
    );
    cache.on_position(InstrumentId(1), 12).unwrap();
    cache
        .on_mark_with_losses(
            InstrumentId(1),
            95,
            95,
            resting[0].frag_loss_quanta,
            resting[0].raw_loss_quanta.max(0),
        )
        .unwrap();
    cache.ack_state_version(2);

    let cand_inst5_normal = NewOrderInput {
        mark_price_ticks: 20,
        index_price_ticks: 100,
        ..cand_opt_zero
    };
    let mut truth_after = IncrementalAccountCache::new(AccountId(1), sem, fee, tiers).unwrap();
    truth_after.rebuild(&positions, &resting, 2);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                2,
                &cand_inst5_normal,
                &fee_model,
                None,
            )
            .unwrap(),
        truth_after
            .evaluate_candidate_versioned(
                2_000,
                &positions,
                &resting,
                2,
                &cand_inst5_normal,
                &fee_model,
                None,
            )
            .unwrap()
    );
    assert_eq!(cache.stats().builds, 1);
}

#[cfg(feature = "margin")]
#[test]
fn issue85_oracle_fallback_with_candidate_mark_overlay_does_not_mutate_lines() {
    use risk_rs::{LinearMarginTier, MarginRsOracle};

    let tiers = vec![LinearMarginTier {
        floor_notional: 0,
        im_bps: 1_000,
        mm_bps: 500,
    }];
    let table = LinearTierTable::new(tiers.clone(), 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee = FeeTreatment::RestingFeesIncluded;
    let oracle = MarginRsOracle::new(&tiers, 1, sem).unwrap();

    let positions = vec![pos(1, 10, 100)];
    let resting: Vec<RestingOrderExposure> = Vec::new();
    let huge_coll = 1_i128 << 126; // forces ABS_GUARD_LIMIT fallback
    let cand1_m50 = perp(1, Side::Buy, 1, 50, 50);
    let cand2_m100 = perp(2, Side::Buy, 1, 100, 100);

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, fee, table).unwrap();
    let _ = cache
        .evaluate_candidate(
            huge_coll,
            &positions,
            &resting,
            &cand1_m50,
            &ZeroFeeModel,
            Some(&oracle),
        )
        .unwrap();
    assert_eq!(cache.stats().fallbacks, 1);

    // Normal collateral subsequent call on inst 2 MUST still see inst 1 at mark 100 (req = 110)!
    let res = cache
        .evaluate_candidate(105, &positions, &resting, &cand2_m100, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(res, (false, 105, 110));
}
