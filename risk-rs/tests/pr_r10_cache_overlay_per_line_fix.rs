//! Regression tests for Round-10 `risk-rs` issues #45 (`R6P-01`) and #107 (`R6P-02`):
//! - Per-line `LineOverlayMemo` keyed by per-line `rev` survives mutations on unrelated
//!   instruments (Flow C) and alternating differing-mark queries across instruments (Flow D).
//! - Per-line intrusive resting-order index makes differing-mark memo misses `O(R_line)` instead
//!   of `O(R_total)` (Flow E), with 0 warm allocations.
//! - Under `FeeTreatment::Adr0014`, resting-order repricing never calls `FeeModel` and memoizes in
//!   `O(1)` even when `FeeModel::schedule_identity()` returns `None` (`#107`).
//! - Under `FeeTreatment::RestingFeesIncluded`, `schedule_identity() == None` scans only `R_line`,
//!   increments `CacheStats::overlay_unmemoizable_misses`, and preserves `#105` soundness.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use risk_rs::{
    AccountId, FeeModel, FeeScheduleIdentity, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput,
    PositionEntry, ProportionalFeeModel, RestingOrderExposure, RiskError, SellFeeBound, Side,
    compute_order_risk_terms,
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

    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        self.inner.schedule_identity()
    }
}

/// Wrapper returning `None` from `FeeModel::schedule_identity()`, simulating a custom `FeeModel`
/// without a custom identity implementation.
struct NoId<F> {
    inner: F,
    calls: AtomicU64,
}

impl<F> NoId<F> {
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

impl<F: FeeModel> FeeModel for NoId<F> {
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
}

struct MutableThresholdFeeModel {
    threshold: Cell<u128>,
    fee_quanta: i128,
}

impl MutableThresholdFeeModel {
    fn new(threshold: u128, fee_quanta: i128) -> Self {
        Self {
            threshold: Cell::new(threshold),
            fee_quanta,
        }
    }
}

impl FeeModel for MutableThresholdFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        let per_lot = if price_ticks >= self.threshold.get() {
            self.fee_quanta
        } else {
            0
        };
        Ok(per_lot * i128::from(qty_lots))
    }

    fn max_fee_per_lot_index_independent(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(if price_ticks >= self.threshold.get() {
            self.fee_quanta
        } else {
            0
        })
    }

    fn max_fee_per_lot_at_index(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        Ok(if price_ticks >= self.threshold.get() {
            self.fee_quanta
        } else {
            0
        })
    }

    fn sell_fee_bound(&self, _instrument: InstrumentId) -> SellFeeBound {
        SellFeeBound::NonIncreasing
    }

    fn certified_max_loss_plus_fee_per_lot(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        _limit_ticks: u128,
        _mark_ticks: u128,
        _index_ticks: u128,
    ) -> Result<Option<i128>, RiskError> {
        Ok(None)
    }
}

fn default_prop_fee() -> ProportionalFeeModel {
    ProportionalFeeModel {
        max_rate_bps: 10,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    }
}

fn build_p_r_distinct_limits(
    p_count: usize,
    r_count: usize,
    fee_treatment: FeeTreatment,
    fee_model: &dyn FeeModel,
) -> (Vec<PositionEntry>, Vec<RestingOrderExposure>) {
    let positions: Vec<PositionEntry> = (0..p_count).map(|i| perp_pos(i as u64, 10, 100)).collect();
    let mut resting = Vec::with_capacity(r_count);
    for idx in 0..r_count {
        let inst = (idx % p_count) as u64;
        let order_within_line = idx / p_count;
        // Distinct limit per order within each line so per-scan (side, limit) caching cannot hide O(R_total) scans.
        let limit = 100 + (order_within_line as u128);
        resting.push(make_resting(
            inst,
            Side::Buy,
            1,
            limit,
            100,
            fee_treatment,
            fee_model,
        ));
    }
    (positions, resting)
}

#[test]
fn issue45_flow_c_unrelated_mutators_preserve_line0_memo_o1() {
    let prop = default_prop_fee();
    let fee_model = CountingFeeModel::new(prop);
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let p_count = 1_000_usize;
    let r_count = 100_000_usize;
    let (mut positions, mut resting) = build_p_r_distinct_limits(p_count, r_count, ft, &fee_model);
    let _ = fee_model.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let cand0_m101 = perp_cand(0, Side::Buy, 3, 101, 101);
    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth.rebuild(&positions, &resting, 1);
    let expected0 = truth
        .evaluate_candidate_versioned(
            10_000_000,
            &positions,
            &resting,
            1,
            &cand0_m101,
            &prop,
            None,
        )
        .unwrap();

    // Warm line 0 memo: R_line = 100 orders + 1 candidate = 101 fee calls (NEVER 100_000!).
    let got0 = cache
        .evaluate_candidate_versioned(
            10_000_000,
            &positions,
            &resting,
            1,
            &cand0_m101,
            &fee_model,
            None,
        )
        .unwrap();
    assert_eq!(got0, expected0);
    assert_eq!(fee_model.take_calls(), 101);

    // Interleave evaluate on line 0 with apply_order + remove_order, on_fill, and on_mark on instruments 1..:
    let mut state_ver = 1_u64;
    let extra_inst1 = make_resting(1, Side::Buy, 2, 105, 100, ft, &prop);
    let fill_old_inst2 = resting[2];
    let fill_rem_inst2 = make_resting(
        2,
        Side::Buy,
        1,
        fill_old_inst2.limit_price_ticks,
        100,
        ft,
        &prop,
    );
    let mut expected_baseline = expected0;
    for step in 0..40_u64 {
        // 1) apply_order on inst 1
        cache.apply_order(&extra_inst1).unwrap();
        resting.push(extra_inst1);
        state_ver += 1;
        cache.ack_state_version(state_ver);

        let got_after_apply = cache
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                state_ver,
                &cand0_m101,
                &fee_model,
                None,
            )
            .unwrap();
        assert_eq!(
            fee_model.take_calls(),
            1,
            "Flow C apply_order on inst 1 evicted line 0 memo at step {step}"
        );

        // 2) remove_order on inst 1
        resting.pop();
        cache.remove_order(&extra_inst1).unwrap();
        state_ver += 1;
        cache.ack_state_version(state_ver);

        let got_after_remove = cache
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                state_ver,
                &cand0_m101,
                &fee_model,
                None,
            )
            .unwrap();
        assert_eq!(got_after_remove, expected_baseline);
        assert_eq!(
            fee_model.take_calls(),
            1,
            "Flow C remove_order on inst 1 evicted line 0 memo at step {step}"
        );

        // Check apply_order branch matched a fresh truth cache on the first few iterations.
        if step < 3 {
            let mut truth_apply =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            let mut resting_with_extra = resting.clone();
            resting_with_extra.push(extra_inst1);
            truth_apply.rebuild(&positions, &resting_with_extra, state_ver);
            let exp_apply = truth_apply
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting_with_extra,
                    state_ver,
                    &cand0_m101,
                    &prop,
                    None,
                )
                .unwrap();
            assert_eq!(got_after_apply, exp_apply);
        }

        // 3) on_position on inst 3
        let new_q = 10 + (step as i64) + 1;
        positions[3].position_lots = new_q;
        cache.on_position(InstrumentId(3), new_q).unwrap();
        state_ver += 1;
        cache.ack_state_version(state_ver);

        let got_after_pos = cache
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                state_ver,
                &cand0_m101,
                &fee_model,
                None,
            )
            .unwrap();
        assert_eq!(
            fee_model.take_calls(),
            1,
            "Flow C on_position on inst 3 evicted line 0 memo at step {step}"
        );
        expected_baseline = got_after_pos;
        if step == 0 {
            let mut truth_pos =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            truth_pos.rebuild(&positions, &resting, state_ver);
            assert_eq!(
                got_after_pos,
                truth_pos
                    .evaluate_candidate_versioned(
                        10_000_000,
                        &positions,
                        &resting,
                        state_ver,
                        &cand0_m101,
                        &prop,
                        None,
                    )
                    .unwrap()
            );
        }
    }

    // 4) on_mark on an unrelated instrument (inst 1_000 added via on_position_entry) leaves line 0 memo intact:
    let mut pos_extra = perp_pos(1_000, 15, 100);
    positions.push(pos_extra);
    cache.on_position_entry(&pos_extra).unwrap();
    pos_extra.mark_price_ticks = 112;
    pos_extra.index_price_ticks = 112;
    *positions.last_mut().unwrap() = pos_extra;
    cache.on_mark(InstrumentId(1_000), 112, 112).unwrap();
    state_ver += 1;
    cache.ack_state_version(state_ver);
    let _ = cache
        .evaluate_candidate_versioned(
            10_000_000,
            &positions,
            &resting,
            state_ver,
            &cand0_m101,
            &fee_model,
            None,
        )
        .unwrap();
    assert_eq!(fee_model.take_calls(), 1);

    // 5) on_fill on inst 2 also leaves line 0 memo intact:
    cache
        .on_fill(&fill_old_inst2, Some(&fill_rem_inst2), 0)
        .ok();
    cache.on_fill(&fill_old_inst2, None, 1).unwrap();
    resting.remove(2);
    positions[2].position_lots += 1;
    state_ver += 1;
    cache.ack_state_version(state_ver);
    let got_after_fill = cache
        .evaluate_candidate_versioned(
            10_000_000,
            &positions,
            &resting,
            state_ver,
            &cand0_m101,
            &fee_model,
            None,
        )
        .unwrap();
    assert_eq!(fee_model.take_calls(), 1);
    let mut truth_fill = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth_fill.rebuild(&positions, &resting, state_ver);
    assert_eq!(
        got_after_fill,
        truth_fill
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                state_ver,
                &cand0_m101,
                &prop,
                None,
            )
            .unwrap()
    );
    assert_eq!(cache.stats().builds, 1);
    assert_eq!(cache.stats().overlay_unmemoizable_misses, 0);
}

#[test]
fn issue45_flow_d_alternating_instruments_remain_memoized_simultaneously() {
    let prop = default_prop_fee();
    let fee_model = CountingFeeModel::new(prop);
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let (positions, resting) = build_p_r_distinct_limits(1_000, 100_000, ft, &fee_model);
    let _ = fee_model.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth.rebuild(&positions, &resting, 1);

    let cand0 = perp_cand(0, Side::Buy, 2, 101, 101);
    let cand1 = perp_cand(1, Side::Buy, 3, 102, 102);
    let exp0 = truth
        .evaluate_candidate_versioned(10_000_000, &positions, &resting, 1, &cand0, &prop, None)
        .unwrap();
    let exp1 = truth
        .evaluate_candidate_versioned(10_000_000, &positions, &resting, 1, &cand1, &prop, None)
        .unwrap();

    // First query per instrument scans only R_line = 100 (+1 candidate = 101 calls):
    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                10_000_000, &positions, &resting, 1, &cand0, &fee_model, None
            )
            .unwrap(),
        exp0
    );
    assert_eq!(fee_model.take_calls(), 101);

    assert_eq!(
        cache
            .evaluate_candidate_versioned(
                10_000_000, &positions, &resting, 1, &cand1, &fee_model, None
            )
            .unwrap(),
        exp1
    );
    assert_eq!(fee_model.take_calls(), 101);

    // Alternating 0 / 1 for 500 steps: both lines stay memoized simultaneously (1 call each)!
    for step in 0..500 {
        let (cand, exp) = if step % 2 == 0 {
            (&cand0, exp0)
        } else {
            (&cand1, exp1)
        };
        let got = cache
            .evaluate_candidate_versioned(
                10_000_000, &positions, &resting, 1, cand, &fee_model, None,
            )
            .unwrap();
        assert_eq!(got, exp, "Flow D diverged at step {step}");
    }
    assert_eq!(fee_model.take_calls(), 500);
    assert_eq!(cache.stats().builds, 1);
    assert_eq!(cache.stats().overlay_unmemoizable_misses, 0);
}

#[test]
fn issue45_flow_e_mark_ticking_misses_scan_only_r_line_across_all_mutators() {
    let prop = default_prop_fee();
    let fee_model = CountingFeeModel::new(prop);
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let (mut positions, mut resting) = build_p_r_distinct_limits(1_000, 100_000, ft, &fee_model);
    let _ = fee_model.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let assert_parity = |cache: &mut IncrementalAccountCache,
                         positions: &[PositionEntry],
                         resting: &[RestingOrderExposure],
                         ver: u64,
                         cand: &NewOrderInput,
                         max_calls: u64| {
        let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        truth.rebuild(positions, resting, ver);
        let exp = truth
            .evaluate_candidate_versioned(10_000_000, positions, resting, ver, cand, &prop, None)
            .unwrap();
        let got = cache
            .evaluate_candidate_versioned(
                10_000_000, positions, resting, ver, cand, &fee_model, None,
            )
            .unwrap();
        assert_eq!(got, exp);
        let calls = fee_model.take_calls();
        assert!(
            calls <= max_calls,
            "expected O(R_line) <= {max_calls} fee calls, got {calls}"
        );
    };

    // 1) Initial rebuild: alternate mark 101 / 102 on line 0 (R_line = 100 => <= 101 calls):
    let cand_101 = perp_cand(0, Side::Buy, 2, 101, 101);
    let cand_102 = perp_cand(0, Side::Buy, 2, 102, 102);
    assert_parity(&mut cache, &positions, &resting, 1, &cand_101, 101);
    assert_parity(&mut cache, &positions, &resting, 1, &cand_102, 101);
    assert_parity(&mut cache, &positions, &resting, 1, &cand_101, 101);

    // 2) apply_order on line 0 (now R_line = 101 => <= 102 calls, repeat = 1 call):
    let extra = make_resting(0, Side::Sell, 3, 95, 100, ft, &prop);
    resting.push(extra);
    cache.apply_order(&extra).unwrap();
    cache.ack_state_version(2);
    assert_parity(&mut cache, &positions, &resting, 2, &cand_101, 102);
    assert_parity(&mut cache, &positions, &resting, 2, &cand_101, 1);

    // 3) on_fill (partial fill on `extra` on line 0 => still R_line = 101 => <= 102 calls):
    let rem = make_resting(0, Side::Sell, 1, 95, 100, ft, &prop);
    cache.on_fill(&extra, Some(&rem), 2).unwrap();
    *resting.last_mut().unwrap() = rem;
    positions[0].position_lots -= 2;
    cache.ack_state_version(3);
    assert_parity(&mut cache, &positions, &resting, 3, &cand_102, 102);
    assert_parity(&mut cache, &positions, &resting, 3, &cand_102, 1);

    // 4) remove_order on line 0 (back to R_line = 100 => <= 101 calls):
    resting.pop();
    cache.remove_order(&rem).unwrap();
    cache.ack_state_version(4);
    assert_parity(&mut cache, &positions, &resting, 4, &cand_101, 101);
    assert_parity(&mut cache, &positions, &resting, 4, &cand_101, 1);

    // 5) on_mark on an order-free line (inst 2_000 added via on_position_entry) preserves index,
    //    while on_mark on line 0 + version bump via try_patch_candidate_from_slices repopulates index:
    let pos_empty = perp_pos(2_000, 5, 100);
    positions.push(pos_empty);
    cache.on_position_entry(&pos_empty).unwrap();
    cache.on_mark(InstrumentId(2_000), 103, 103).unwrap();
    positions.last_mut().unwrap().mark_price_ticks = 103;
    positions.last_mut().unwrap().index_price_ticks = 103;
    cache.ack_state_version(5);
    assert_parity(&mut cache, &positions, &resting, 5, &cand_102, 101);

    // 6) Simulate single-line host slice mark update (line 0 moves 100 -> 104) via version bump,
    //    then evaluate differing mark 105 on line 0: try_patch_candidate_from_slices repopulated
    //    line 0's resting index, so differing mark 105 STILL scans <= 101 calls!
    positions[0].mark_price_ticks = 104;
    positions[0].index_price_ticks = 104;
    for ord in &mut resting {
        if ord.instrument_id == InstrumentId(0) {
            *ord = make_resting(
                0,
                ord.side,
                ord.qty_lots,
                ord.limit_price_ticks,
                104,
                ft,
                &prop,
            );
        }
    }
    let cand_104 = perp_cand(0, Side::Buy, 2, 104, 104);
    assert_parity(&mut cache, &positions, &resting, 6, &cand_104, 1);
    let cand_105 = perp_cand(0, Side::Buy, 2, 105, 105);
    assert_parity(&mut cache, &positions, &resting, 6, &cand_105, 101);
    assert_parity(&mut cache, &positions, &resting, 6, &cand_105, 1);
    assert_eq!(cache.stats().builds, 1);
}

#[test]
fn issue107_adr0014_memoizes_in_o1_even_when_schedule_identity_is_none() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let no_id = NoId::new(default_prop_fee());
    assert!(no_id.schedule_identity().is_none());

    let (positions, resting) = build_p_r_distinct_limits(100, 10_000, ft, &no_id);
    let _ = no_id.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth.rebuild(&positions, &resting, 1);

    let cand = perp_cand(0, Side::Buy, 3, 102, 101);
    let expected = truth
        .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand, &no_id, None)
        .unwrap();
    let _ = no_id.take_calls();

    // First differing-mark call under Adr0014: resting orders do NOT touch fee_model!
    // Only the candidate's 2 calls (`max_fee_order` + `max_fee_per_lot_at_index`) occur.
    assert_eq!(
        cache
            .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand, &no_id, None)
            .unwrap(),
        expected
    );
    assert_eq!(no_id.take_calls(), 2);
    assert_eq!(cache.stats().overlay_unmemoizable_misses, 0);

    // Subsequent calls hit O(1) memo with 0 unmemoizable misses:
    for _ in 0..50 {
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    1_000_000, &positions, &resting, 1, &cand, &no_id, None
                )
                .unwrap(),
            expected
        );
    }
    assert_eq!(no_id.take_calls(), 100);
    assert_eq!(cache.stats().overlay_unmemoizable_misses, 0);
}

#[test]
fn issue107_resting_fees_included_none_identity_scans_r_line_counts_misses_and_preserves_issue105()
{
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;
    let no_id = NoId::new(default_prop_fee());
    assert!(no_id.schedule_identity().is_none());

    // 1) Under RestingFeesIncluded with P=100, R=10_000 (R_line=100 distinct limits):
    //    each differing-mark evaluation scans ONLY R_line (101 calls, NEVER 10_000) and
    //    increments `overlay_unmemoizable_misses`.
    let (positions, resting) = build_p_r_distinct_limits(100, 10_000, ft, &no_id);
    let _ = no_id.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth.rebuild(&positions, &resting, 1);

    let cand = perp_cand(0, Side::Buy, 2, 101, 101);
    let expected = truth
        .evaluate_candidate_versioned(1_000_000, &positions, &resting, 1, &cand, &no_id, None)
        .unwrap();
    let _ = no_id.take_calls();

    for iter in 1..=5_u64 {
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    1_000_000, &positions, &resting, 1, &cand, &no_id, None
                )
                .unwrap(),
            expected
        );
        assert_eq!(no_id.take_calls(), 101);
        assert_eq!(cache.stats().overlay_unmemoizable_misses, iter);
    }

    // 2) Exact #105 reproducer: unidentifiable threshold model 125 -> 115 with [110, 120, 130]
    //    must still reject with (false, 160, 168) and increment `overlay_unmemoizable_misses`.
    let fm = MutableThresholdFeeModel::new(125, 10);
    let pos105 = vec![perp_pos(0, 5, 100)];
    let rest105: Vec<RestingOrderExposure> = [110_u128, 120, 130]
        .into_iter()
        .map(|limit| make_resting(0, Side::Buy, 1, limit, 100, ft, &fm))
        .collect();
    let cand105 = perp_cand(0, Side::Buy, 1, 101, 101);

    let mut cache105 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    cache105.rebuild(&pos105, &rest105, 1);

    assert_eq!(
        cache105
            .evaluate_candidate_versioned(160, &pos105, &rest105, 1, &cand105, &fm, None)
            .unwrap(),
        (true, 160, 158)
    );
    assert_eq!(cache105.stats().overlay_unmemoizable_misses, 1);

    fm.threshold.set(115);
    assert_eq!(
        cache105
            .evaluate_candidate_versioned(160, &pos105, &rest105, 1, &cand105, &fm, None)
            .unwrap(),
        (false, 160, 168)
    );
    assert_eq!(cache105.stats().overlay_unmemoizable_misses, 2);
}

#[test]
fn issue45_release_timings_flows_c_d_e_1000p_100000r() {
    let fee_model = default_prop_fee();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let (positions, mut resting) = build_p_r_distinct_limits(1_000, 100_000, ft, &fee_model);

    // Flow C: inst 0 memoized evaluate interleaved with apply_order/remove_order on inst 1
    let mut cache_c = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_c.rebuild(&positions, &resting, 1);
    let cand0 = perp_cand(0, Side::Buy, 1, 101, 101);
    let extra1 = make_resting(1, Side::Buy, 1, 105, 100, ft, &fee_model);
    let _ = cache_c
        .evaluate_candidate_versioned(
            10_000_000, &positions, &resting, 1, &cand0, &fee_model, None,
        )
        .unwrap();

    let iters_cd = 10_000_u32;
    let mut sink = 0_i128;
    // Warmup pass for Flow C.
    for _ in 0..1_000_u32 {
        cache_c.apply_order(&extra1).unwrap();
        let res = cache_c
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                1,
                std::hint::black_box(&cand0),
                &fee_model,
                None,
            )
            .unwrap();
        sink ^= res.2;
        cache_c.remove_order(&extra1).unwrap();
    }
    let mut flow_c_ns = f64::INFINITY;
    for _ in 0..7_usize {
        let t_c0 = Instant::now();
        for _ in 0..iters_cd {
            cache_c.apply_order(&extra1).unwrap();
            let res = cache_c
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting,
                    1,
                    std::hint::black_box(&cand0),
                    &fee_model,
                    None,
                )
                .unwrap();
            sink ^= res.2;
            cache_c.remove_order(&extra1).unwrap();
        }
        flow_c_ns = flow_c_ns.min(t_c0.elapsed().as_nanos() as f64 / f64::from(iters_cd));
    }

    // Flow D: alternating differing-mark evaluates between inst 0 and inst 1
    let mut cache_d = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_d.rebuild(&positions, &resting, 1);
    let cand1 = perp_cand(1, Side::Buy, 1, 102, 102);
    let _ = cache_d
        .evaluate_candidate_versioned(
            10_000_000, &positions, &resting, 1, &cand0, &fee_model, None,
        )
        .unwrap();
    let _ = cache_d
        .evaluate_candidate_versioned(
            10_000_000, &positions, &resting, 1, &cand1, &fee_model, None,
        )
        .unwrap();

    for step in 0..1_000_u32 {
        let c = if step % 2 == 0 { &cand0 } else { &cand1 };
        let res = cache_d
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                1,
                std::hint::black_box(c),
                &fee_model,
                None,
            )
            .unwrap();
        sink ^= res.2;
    }
    let mut flow_d_ns = f64::INFINITY;
    for _ in 0..7_usize {
        let t_d0 = Instant::now();
        for step in 0..iters_cd {
            let c = if step % 2 == 0 { &cand0 } else { &cand1 };
            let res = cache_d
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting,
                    1,
                    std::hint::black_box(c),
                    &fee_model,
                    None,
                )
                .unwrap();
            sink ^= res.2;
        }
        flow_d_ns = flow_d_ns.min(t_d0.elapsed().as_nanos() as f64 / f64::from(iters_cd));
    }

    // Flow E: mark ticking 101 / 102 (memo miss every call, scanning R_line=100 of R=100_000)
    let mut cache_e = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    cache_e.rebuild(&positions, &resting, 1);
    let cand0_102 = perp_cand(0, Side::Buy, 1, 102, 102);
    let iters_e = 5_000_u32;
    for step in 0..500_u32 {
        let c = if step % 2 == 0 { &cand0 } else { &cand0_102 };
        let res = cache_e
            .evaluate_candidate_versioned(
                10_000_000,
                &positions,
                &resting,
                1,
                std::hint::black_box(c),
                &fee_model,
                None,
            )
            .unwrap();
        sink ^= res.2;
    }
    let mut flow_e_ns = f64::INFINITY;
    for _ in 0..7_usize {
        let t_e0 = Instant::now();
        for step in 0..iters_e {
            let c = if step % 2 == 0 { &cand0 } else { &cand0_102 };
            let res = cache_e
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting,
                    1,
                    std::hint::black_box(c),
                    &fee_model,
                    None,
                )
                .unwrap();
            sink ^= res.2;
        }
        flow_e_ns = flow_e_ns.min(t_e0.elapsed().as_nanos() as f64 / f64::from(iters_e));
    }
    std::hint::black_box((sink, &mut resting));

    eprintln!(
        "R6P-01 timing (P=1_000, R=100_000, R_line=100): FlowC(apply+eval+remove)={flow_c_ns:.2} ns, \
         FlowD(alternating_memo)={flow_d_ns:.2} ns, FlowE(miss_R_line)={flow_e_ns:.2} ns"
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            flow_c_ns < 1_500.0,
            "Flow C (apply+eval+remove) took {flow_c_ns:.2} ns (expected < 1500 ns)"
        );
        assert!(
            flow_d_ns < 1_500.0,
            "Flow D (alternating memo) took {flow_d_ns:.2} ns (expected < 1500 ns)"
        );
        assert!(
            flow_e_ns < 10_000.0,
            "Flow E (O(R_line=100) miss) took {flow_e_ns:.2} ns (expected < 10000 ns vs ~52 us O(R_total))"
        );
    }
}

#[test]
fn issue45_on_mark_with_losses_fallback_and_adr0014_all_orders_filled_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;
    let prop = default_prop_fee();
    let fm = CountingFeeModel::new(prop);

    let mut positions = vec![perp_pos(0, 10, 100), perp_pos(1, 10, 100)];
    let ord0_a = make_resting(0, Side::Buy, 2, 105, 100, ft, &prop);
    let ord0_b = make_resting(0, Side::Buy, 3, 110, 100, ft, &prop);
    let ord1 = make_resting(1, Side::Buy, 1, 102, 100, ft, &prop);
    let mut resting = vec![ord0_a, ord0_b, ord1];

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    // Warm line 1 memo before invalidating line 0's resting index:
    let cand1 = perp_cand(1, Side::Buy, 1, 103, 103);
    let _ = cache
        .evaluate_candidate_versioned(100_000, &positions, &resting, 1, &cand1, &fm, None)
        .unwrap();
    assert_eq!(fm.take_calls(), 2);

    // Move line 0 via on_mark_with_losses -> marks line 0 resting_marks_dirty = true in O(1), keeps line 1 intact.
    let ord0_a_102 = make_resting(0, Side::Buy, 2, 105, 102, ft, &prop);
    let ord0_b_102 = make_resting(0, Side::Buy, 3, 110, 102, ft, &prop);
    positions[0].mark_price_ticks = 102;
    positions[0].index_price_ticks = 102;
    resting[0] = ord0_a_102;
    resting[1] = ord0_b_102;
    cache
        .on_mark_with_losses(
            InstrumentId(0),
            102,
            102,
            ord0_a_102.frag_loss_quanta + ord0_b_102.frag_loss_quanta,
            ord0_a_102.raw_loss_quanta.max(0) + ord0_b_102.raw_loss_quanta.max(0),
        )
        .unwrap();
    cache.ack_state_version(2);

    // Line 1 memo STILL hits O(1) after line 0 on_mark_with_losses!
    let _ = cache
        .evaluate_candidate_versioned(100_000, &positions, &resting, 2, &cand1, &fm, None)
        .unwrap();
    assert_eq!(fm.take_calls(), 1);

    // Line 0 differing-mark reprices via per-line resting index in O(R_line) and matches fresh cache:
    let cand0_105 = perp_cand(0, Side::Buy, 1, 105, 105);
    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth.rebuild(&positions, &resting, 2);
    let exp0 = truth
        .evaluate_candidate_versioned(100_000, &positions, &resting, 2, &cand0_105, &prop, None)
        .unwrap();
    let got0 = cache
        .evaluate_candidate_versioned(100_000, &positions, &resting, 2, &cand0_105, &fm, None)
        .unwrap();
    assert_eq!(got0, exp0);
    assert_eq!(fm.take_calls(), 3); // 2 resting on line 0 + 1 cand

    // Repeat on line 0 hits O(1) memo:
    assert_eq!(
        cache
            .evaluate_candidate_versioned(100_000, &positions, &resting, 2, &cand0_105, &fm, None)
            .unwrap(),
        exp0
    );
    assert_eq!(fm.take_calls(), 1);

    // Remove all orders on line 0 -> clears index cleanly and resets resting_marks_dirty = false:
    cache.remove_order(&ord0_a_102).unwrap();
    cache.remove_order(&ord0_b_102).unwrap();
    resting.retain(|o| o.instrument_id != InstrumentId(0));
    let ord0_new = make_resting(0, Side::Buy, 4, 106, 102, ft, &prop);
    resting.push(ord0_new);
    cache.apply_order(&ord0_new).unwrap();
    cache.ack_state_version(3);

    truth.rebuild(&positions, &resting, 3);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(100_000, &positions, &resting, 3, &cand0_105, &fm, None)
            .unwrap(),
        truth
            .evaluate_candidate_versioned(100_000, &positions, &resting, 3, &cand0_105, &prop, None)
            .unwrap()
    );
    assert_eq!(fm.take_calls(), 2); // 1 resting on line 0 + 1 cand (using restored index!)

    // Also verify AllOrdersFilled + Adr0014 with NoId memoizes in O(1):
    let no_id = NoId::new(prop);
    let (aof_pos, aof_rest) = build_p_r_distinct_limits(50, 1_000, FeeTreatment::Adr0014, &no_id);
    let _ = no_id.take_calls();
    let mut aof_cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    aof_cache.rebuild(&aof_pos, &aof_rest, 1);
    let mut aof_truth = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    aof_truth.rebuild(&aof_pos, &aof_rest, 1);

    let aof_cand = perp_cand(0, Side::Buy, 2, 101, 101);
    let exp_aof = aof_truth
        .evaluate_candidate_versioned(1_000_000, &aof_pos, &aof_rest, 1, &aof_cand, &no_id, None)
        .unwrap();
    let _ = no_id.take_calls();
    assert_eq!(
        aof_cache
            .evaluate_candidate_versioned(
                1_000_000, &aof_pos, &aof_rest, 1, &aof_cand, &no_id, None
            )
            .unwrap(),
        exp_aof
    );
    assert_eq!(no_id.take_calls(), 2);
    for _ in 0..10 {
        assert_eq!(
            aof_cache
                .evaluate_candidate_versioned(
                    1_000_000, &aof_pos, &aof_rest, 1, &aof_cand, &no_id, None
                )
                .unwrap(),
            exp_aof
        );
    }
    assert_eq!(no_id.take_calls(), 20);
    assert_eq!(aof_cache.stats().overlay_unmemoizable_misses, 0);
}
