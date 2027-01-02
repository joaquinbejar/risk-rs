//! Regression tests for Round-8 `risk-rs` issue #45 (`R5P-02`):
//! `IncrementalAccountCache` equal-mark fast path avoids by-value `LineAggregate` copies,
//! and differing-mark overlays are memoized per line `(line_rev, mark, index, fee_model)`
//! in `O(1)` while remaining 100% history-free (`#85`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use risk_rs::{
    AccountId, FeeModel, FeeScheduleIdentity, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput,
    PositionEntry, ProportionalFeeModel, RestingOrderExposure, RiskError, SellFeeBound, Side,
    ZeroFeeModel, compute_order_risk_terms,
};

fn perp_pos(inst: u64, lots: i64, mark: u128) -> PositionEntry {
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

fn perp_cand(inst: u64, side: Side, qty: u64, limit: u128, mark: u128) -> NewOrderInput {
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

fn make_resting(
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

struct CountingFeeModel<F> {
    inner: F,
    calls: AtomicU64,
}

impl<F> CountingFeeModel<F> {
    fn new(inner: F) -> Self {
        Self {
            inner,
            calls: AtomicU64::new(0),
        }
    }

    fn take_calls(&self) -> u64 {
        self.calls.swap(0, Ordering::Relaxed)
    }
}

impl<F: FeeModel> FeeModel for CountingFeeModel<F> {
    fn max_fee_order(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        qty_lots: u64,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner
            .max_fee_order(instrument, side, price_ticks, qty_lots, index_ticks)
    }

    fn max_fee_per_lot_index_independent(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner
            .max_fee_per_lot_index_independent(instrument, side, price_ticks)
    }

    fn max_fee_per_lot_at_index(
        &self,
        instrument: InstrumentId,
        side: Side,
        price_ticks: u128,
        index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner
            .max_fee_per_lot_at_index(instrument, side, price_ticks, index_ticks)
    }

    fn sell_fee_bound(&self, instrument: InstrumentId) -> SellFeeBound {
        self.inner.sell_fee_bound(instrument)
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        instrument: InstrumentId,
        side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.certified_max_loss_plus_fee_per_lot(
            instrument,
            side,
            limit_ticks,
            mark_ticks,
            index_ticks,
        )
    }

    // Metadata query (like `sell_fee_bound`): forwards inner identity without incrementing `calls`.
    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        self.inner.schedule_identity()
    }
}

struct CertifiedSellFeeModel {
    per_lot_fee: i128,
    extra_certified_loss: i128,
}

impl FeeModel for CertifiedSellFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
        qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(self.per_lot_fee * i128::from(qty_lots))
    }

    fn max_fee_per_lot_index_independent(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(self.per_lot_fee)
    }

    fn max_fee_per_lot_at_index(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _price_ticks: u128,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(self.per_lot_fee)
    }

    fn sell_fee_bound(&self, _instrument: InstrumentId) -> SellFeeBound {
        SellFeeBound::RequiresCertifiedIntervalBound
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        limit_ticks: u128,
        mark_ticks: u128,
        _index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        let base_loss = mark_ticks as i128 - limit_ticks as i128;
        Ok(Some(
            base_loss + self.per_lot_fee + self.extra_certified_loss,
        ))
    }
}

fn build_100p_10000r(
    line0_has_resting: bool,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> (Vec<PositionEntry>, Vec<RestingOrderExposure>) {
    let p_count = 100_usize;
    let r_count = 10_000_usize;
    let positions: Vec<PositionEntry> = (0..p_count).map(|i| perp_pos(i as u64, 10, 100)).collect();
    let mut resting = Vec::with_capacity(r_count);
    for idx in 0..r_count {
        let inst = if line0_has_resting {
            (idx % p_count) as u64
        } else {
            1 + (idx % (p_count - 1)) as u64
        };
        resting.push(make_resting(
            inst,
            Side::Buy,
            1,
            100,
            100,
            fee_treatment,
            fee_model,
        ));
    }
    (positions, resting)
}

#[test]
fn issue45_r5p02_overlay_memo_is_o1_on_repeat_calls_with_and_without_resting_orders() {
    let fee_inner = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee_treatment = FeeTreatment::RestingFeesIncluded;

    for line0_has_resting in [false, true] {
        let fee_model = CountingFeeModel::new(fee_inner);
        let (positions, resting) = build_100p_10000r(line0_has_resting, fee_treatment, &fee_model);
        let _ = fee_model.take_calls();

        let mut cache =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        cache.rebuild(&positions, &resting, 1);

        let mut truth =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        truth.rebuild(&positions, &resting, 1);

        let cand_diff = perp_cand(0, Side::Buy, 5, 101, 101);
        let expected = truth
            .evaluate_candidate_versioned(
                1_000_000, &positions, &resting, 1, &cand_diff, &fee_inner, None,
            )
            .unwrap();

        // First evaluation with differing mark 101 vs cached 100:
        let first = cache
            .evaluate_candidate_versioned(
                1_000_000, &positions, &resting, 1, &cand_diff, &fee_model, None,
            )
            .unwrap();
        assert_eq!(first, expected);
        let first_calls = fee_model.take_calls();
        if line0_has_resting {
            // 100 resting orders on line 0 (same `(Side::Buy, 100)` deduplicates to 1 fee call) + 1 candidate
            assert!(
                (2..=101).contains(&first_calls),
                "expected O(R_line) scan (<= 101 fee calls, never O(R_total)), got {first_calls} fee calls"
            );
        } else {
            // No resting orders on line 0 => never scans resting or calls fee_model for overlay!
            assert_eq!(
                first_calls, 1,
                "line without resting orders must only call fee_model once for candidate"
            );
        }

        // Subsequent 200 calls at the same (instrument 0, mark 101, index 101) MUST hit O(1) memo:
        for iter in 0..200 {
            let got = cache
                .evaluate_candidate_versioned(
                    1_000_000, &positions, &resting, 1, &cand_diff, &fee_model, None,
                )
                .unwrap();
            assert_eq!(got, expected, "repeat call {iter} diverged");
        }
        let repeat_calls = fee_model.take_calls();
        let max_expected_per_call = 1;
        assert!(
            repeat_calls <= 200 * max_expected_per_call,
            "expected O(1) memoized fee calls (<= {}), got {repeat_calls}",
            200 * max_expected_per_call
        );

        // Also verify equal-mark call on inst 1 does NOT read or clobber the memo for inst 0:
        let cand_eq_inst1 = perp_cand(1, Side::Buy, 5, 100, 100);
        let exp_eq1 = truth
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting,
                1,
                &cand_eq_inst1,
                &fee_inner,
                None,
            )
            .unwrap();
        let got_eq1 = cache
            .evaluate_candidate_versioned(
                1_000_000,
                &positions,
                &resting,
                1,
                &cand_eq_inst1,
                &fee_model,
                None,
            )
            .unwrap();
        assert_eq!(got_eq1, exp_eq1);
        assert_eq!(fee_model.take_calls(), 1);

        // Repeat inst 0 @ 101 STILL hits memo (O(1)) after unrelated inst 1 equal-mark call:
        let got_after = cache
            .evaluate_candidate_versioned(
                1_000_000, &positions, &resting, 1, &cand_diff, &fee_model, None,
            )
            .unwrap();
        assert_eq!(got_after, expected);
        assert!(fee_model.take_calls() <= max_expected_per_call);
        assert_eq!(cache.stats().builds, 1);
    }
}

#[test]
fn issue45_alternating_fee_models_at_same_mark_return_exact_distinct_answers() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee_treatment = FeeTreatment::RestingFeesIncluded;

    let fee_a = ZeroFeeModel;
    let fee_b = ProportionalFeeModel {
        max_rate_bps: 50,
        flat_per_fill_quanta: 3,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let fee_c = ProportionalFeeModel {
        max_rate_bps: 200,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    // Build P=100, R=10_000 with resting orders on line 0 at two distinct limit prices (100, 1_000)
    // and cached mark 100.
    let p_count = 100_usize;
    let r_count = 10_000_usize;
    let positions: Vec<PositionEntry> = (0..p_count).map(|i| perp_pos(i as u64, 10, 100)).collect();
    let mut resting = Vec::with_capacity(r_count);
    for idx in 0..r_count {
        let inst = (idx % p_count) as u64;
        let limit = if idx % 2 == 0 { 100 } else { 1_000 };
        resting.push(make_resting(
            inst,
            Side::Buy,
            1,
            limit,
            100,
            fee_treatment,
            &fee_a,
        ));
    }

    let cand_m101 = perp_cand(0, Side::Buy, 2, 101, 101);

    let mut truth_a =
        IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
    truth_a.rebuild(&positions, &resting, 1);
    let exp_a = truth_a
        .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand_m101, &fee_a, None)
        .unwrap();

    let mut truth_b =
        IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
    truth_b.rebuild(&positions, &resting, 1);
    let exp_b = truth_b
        .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand_m101, &fee_b, None)
        .unwrap();

    let mut truth_c =
        IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
    truth_c.rebuild(&positions, &resting, 1);
    let exp_c = truth_c
        .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand_m101, &fee_c, None)
        .unwrap();

    assert_ne!(exp_a, exp_b);
    assert_ne!(exp_b, exp_c);
    assert_ne!(exp_a, exp_c);

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers).unwrap();
    cache.rebuild(&positions, &resting, 1);

    for step in 0..12 {
        let (fm, exp): (&dyn FeeModel, (bool, i128, i128)) = match step % 3 {
            0 => (&fee_a, exp_a),
            1 => (&fee_b, exp_b),
            _ => (&fee_c, exp_c),
        };
        let got = cache
            .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand_m101, fm, None)
            .unwrap();
        assert_eq!(
            got, exp,
            "alternating FeeModel at same mark 101 diverged at step {step}"
        );
    }

    // Also test alternating SellFeeBound::RequiresCertifiedIntervalBound models on Sell resting orders:
    let cert_a = CertifiedSellFeeModel {
        per_lot_fee: 1,
        extra_certified_loss: 2,
    };
    let cert_b = CertifiedSellFeeModel {
        per_lot_fee: 1,
        extra_certified_loss: 15,
    };
    let sell_positions = vec![perp_pos(0, 5, 100)];
    let sell_resting = vec![make_resting(
        0,
        Side::Sell,
        4,
        95,
        100,
        fee_treatment,
        &cert_a,
    )];
    let cand_sell_m110 = perp_cand(0, Side::Sell, 1, 95, 110);
    let mut cert_cache = IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee_treatment,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    cert_cache.rebuild(&sell_positions, &sell_resting, 1);

    let mut cert_truth_a = IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee_treatment,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    cert_truth_a.rebuild(&sell_positions, &sell_resting, 1);
    let exp_cert_a = cert_truth_a
        .evaluate_candidate_versioned(
            10_000,
            &sell_positions,
            &sell_resting,
            1,
            &cand_sell_m110,
            &cert_a,
            None,
        )
        .unwrap();

    let mut cert_truth_b = IncrementalAccountCache::new(
        AccountId(1),
        sem,
        fee_treatment,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    cert_truth_b.rebuild(&sell_positions, &sell_resting, 1);
    let exp_cert_b = cert_truth_b
        .evaluate_candidate_versioned(
            10_000,
            &sell_positions,
            &sell_resting,
            1,
            &cand_sell_m110,
            &cert_b,
            None,
        )
        .unwrap();
    assert_ne!(exp_cert_a, exp_cert_b);

    for step in 0..6 {
        let (fm, exp): (&dyn FeeModel, _) = if step % 2 == 0 {
            (&cert_a, exp_cert_a)
        } else {
            (&cert_b, exp_cert_b)
        };
        assert_eq!(
            cert_cache
                .evaluate_candidate_versioned(
                    10_000,
                    &sell_positions,
                    &sell_resting,
                    1,
                    &cand_sell_m110,
                    fm,
                    None
                )
                .unwrap(),
            exp
        );
    }
}

#[test]
fn issue45_every_mutator_invalidates_overlay_memo() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee_treatment = FeeTreatment::RestingFeesIncluded;
    let fm = ZeroFeeModel;

    let mut positions = vec![perp_pos(0, 10, 100), perp_pos(1, 10, 100)];
    let ord0 = make_resting(0, Side::Buy, 5, 105, 100, fee_treatment, &fm);
    let ord_extra = make_resting(0, Side::Buy, 3, 110, 100, fee_treatment, &fm);
    let mut resting = vec![ord0];

    let cand_m101 = perp_cand(0, Side::Buy, 2, 101, 101);
    let mut cache =
        IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    // Warm memo at (inst 0, mark 101):
    let _ = cache
        .evaluate_candidate_versioned(10_000, &positions, &resting, 1, &cand_m101, &fm, None)
        .unwrap();

    // 1) apply_order invalidates memo:
    resting.push(ord_extra);
    cache.apply_order(&ord_extra).unwrap();
    cache.ack_state_version(2);
    let mut truth =
        IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
    truth.rebuild(&positions, &resting, 2);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 2, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 2, &cand_m101, &fm, None)
            .unwrap()
    );

    // 2) remove_order invalidates memo:
    resting.pop();
    cache.remove_order(&ord_extra).unwrap();
    cache.ack_state_version(3);
    truth.rebuild(&positions, &resting, 3);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 3, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 3, &cand_m101, &fm, None)
            .unwrap()
    );

    // 3) on_position invalidates memo:
    positions[0].position_lots = 25;
    cache.on_position(InstrumentId(0), 25).unwrap();
    cache.ack_state_version(4);
    truth.rebuild(&positions, &resting, 4);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 4, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 4, &cand_m101, &fm, None)
            .unwrap()
    );

    // 4) on_position_entry invalidates memo:
    positions[0].position_lots = 30;
    cache.on_position_entry(&positions[0]).unwrap();
    cache.ack_state_version(5);
    truth.rebuild(&positions, &resting, 5);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 5, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 5, &cand_m101, &fm, None)
            .unwrap()
    );

    // 5) on_fill invalidates memo:
    let partial_rem = make_resting(0, Side::Buy, 3, 105, 100, fee_treatment, &fm);
    cache.on_fill(&resting[0], Some(&partial_rem), 2).unwrap();
    resting[0] = partial_rem;
    positions[0].position_lots += 2;
    cache.ack_state_version(6);
    truth.rebuild(&positions, &resting, 6);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 6, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 6, &cand_m101, &fm, None)
            .unwrap()
    );

    // 6) on_mark_with_losses invalidates memo:
    let repriced = make_resting(0, Side::Buy, 3, 105, 98, fee_treatment, &fm);
    positions[0].mark_price_ticks = 98;
    positions[0].index_price_ticks = 98;
    resting[0] = repriced;
    cache
        .on_mark_with_losses(
            InstrumentId(0),
            98,
            98,
            repriced.frag_loss_quanta,
            repriced.raw_loss_quanta.max(0),
        )
        .unwrap();
    cache.ack_state_version(7);
    truth.rebuild(&positions, &resting, 7);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 7, &cand_m101, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(10_000, &positions, &resting, 7, &cand_m101, &fm, None)
            .unwrap()
    );

    // 7) on_mark on an instrument without resting orders invalidates memo:
    let cand_inst1_m105 = perp_cand(1, Side::Buy, 2, 105, 105);
    let _ = cache
        .evaluate_candidate_versioned(10_000, &positions, &resting, 7, &cand_inst1_m105, &fm, None)
        .unwrap();
    positions[1].mark_price_ticks = 90;
    positions[1].index_price_ticks = 90;
    cache.on_mark(InstrumentId(1), 90, 90).unwrap();
    cache.ack_state_version(8);
    truth.rebuild(&positions, &resting, 8);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                10_000,
                &positions,
                &resting,
                8,
                &cand_inst1_m105,
                &fm,
                None
            )
            .unwrap(),
        truth
            .evaluate_candidate_versioned(
                10_000,
                &positions,
                &resting,
                8,
                &cand_inst1_m105,
                &fm,
                None
            )
            .unwrap()
    );
}

#[test]
fn issue45_hashed_evaluate_candidate_and_adr0014_memoize_without_staleness() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let fee_inner = ProportionalFeeModel {
        max_rate_bps: 20,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    for (sem, fee_treatment) in [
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
        let fee_model = CountingFeeModel::new(fee_inner);
        let (positions, mut resting) = build_100p_10000r(true, fee_treatment, &fee_model);
        let _ = fee_model.take_calls();

        let mut cache =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        cache.rebuild(&positions, &resting, 1);

        let cand = perp_cand(0, Side::Buy, 3, 102, 101);
        let mut truth =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        truth.rebuild(&positions, &resting, 1);
        let expected = truth
            .evaluate_candidate(1_000_000, &positions, &resting, &cand, &fee_inner, None)
            .unwrap();

        // First call on hashed evaluate_candidate populates memo:
        assert_eq!(
            cache
                .evaluate_candidate(1_000_000, &positions, &resting, &cand, &fee_model, None)
                .unwrap(),
            expected
        );
        let _ = fee_model.take_calls();

        // Repeat calls with unchanged slices hit memo (O(1) fee calls):
        for _ in 0..10 {
            assert_eq!(
                cache
                    .evaluate_candidate(1_000_000, &positions, &resting, &cand, &fee_model, None)
                    .unwrap(),
                expected
            );
        }
        let repeat_calls = fee_model.take_calls();
        assert!(
            repeat_calls <= 50,
            "expected O(1) memoized fee calls on repeat hashed evaluate_candidate ({sem:?}, {fee_treatment:?}), got {repeat_calls}"
        );

        // Mutate a resting order in host slice: hashed evaluate_candidate must detect and invalidate memo!
        resting[0] = make_resting(0, Side::Buy, 5, 110, 100, fee_treatment, &fee_inner);
        let mut truth2 =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        truth2.rebuild(&positions, &resting, 1);
        let expected2 = truth2
            .evaluate_candidate(1_000_000, &positions, &resting, &cand, &fee_inner, None)
            .unwrap();
        assert_eq!(
            cache
                .evaluate_candidate(1_000_000, &positions, &resting, &cand, &fee_model, None)
                .unwrap(),
            expected2
        );
    }
}

#[test]
fn issue45_r5p02_release_timing_equal_mark_vs_memoized_differing_mark_100p_10000r() {
    let fee_model = ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee_treatment = FeeTreatment::RestingFeesIncluded;
    let iters = 20_000_u32;

    let measure = |line0_has_resting: bool, cand_mark: u128| -> (f64, i128) {
        let (positions, resting) = build_100p_10000r(line0_has_resting, fee_treatment, &fee_model);
        let mut cache =
            IncrementalAccountCache::new(AccountId(1), sem, fee_treatment, tiers.clone()).unwrap();
        cache.rebuild(&positions, &resting, 1);

        let cand = perp_cand(0, Side::Buy, 1, 100, cand_mark);
        // Warm up once (first differing-mark overlay runs O(R) and populates the memo).
        let warm = cache
            .evaluate_candidate_versioned(
                1_000_000, &positions, &resting, 1, &cand, &fee_model, None,
            )
            .unwrap();
        let mut sink = warm.2;
        let t0 = Instant::now();
        for _ in 0..iters {
            let res = cache
                .evaluate_candidate_versioned(
                    1_000_000,
                    &positions,
                    &resting,
                    1,
                    std::hint::black_box(&cand),
                    &fee_model,
                    None,
                )
                .unwrap();
            sink ^= res.2;
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64 / f64::from(iters);
        (elapsed_ns, std::hint::black_box(sink))
    };

    let (eq_with_r_ns, _) = measure(true, 100);
    let (diff_with_r_ns, _) = measure(true, 101);
    let (eq_no_r_ns, _) = measure(false, 100);
    let (diff_no_r_ns, _) = measure(false, 101);

    eprintln!(
        "R5P-02 timing (P=100, R=10_000): eq_with_r={eq_with_r_ns:.2} ns, \
         memo_diff_with_r={diff_with_r_ns:.2} ns, eq_no_r={eq_no_r_ns:.2} ns, \
         memo_diff_no_r={diff_no_r_ns:.2} ns"
    );

    #[cfg(not(debug_assertions))]
    {
        // In release builds, memoized differing-mark at P=100, R=10_000 must be O(1)
        // (far below the unmemoized ~8,116 ns O(R) scan).
        assert!(
            diff_with_r_ns < 500.0,
            "memoized differing-mark with resting orders took {diff_with_r_ns:.2} ns (expected O(1) < 500 ns)"
        );
        assert!(
            diff_no_r_ns < 500.0,
            "memoized differing-mark without resting orders took {diff_no_r_ns:.2} ns (expected O(1) < 500 ns)"
        );
    }
}
