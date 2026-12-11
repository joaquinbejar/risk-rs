//! Regression tests for Round-11 `risk-rs` `IncrementalAccountCache` fixes:
//! - `#116`: Reject missing/duplicate `remove_order` and `on_fill` before mutating aggregates,
//!   hashes, or index; preserve true multiplicity of identical orders and enforce shape membership
//!   even after `on_mark_with_losses`.
//! - `#117` (`R7P-01`): O(1) doubly-linked multiset resting-order index makes FIFO oldest-order
//!   `remove_order` and `on_fill` O(1) instead of `O(R_line)`.
//! - `#45` (`R7P-02`): `on_mark_with_losses` and version-bumped single-line mark patches keep
//!   the per-line resting index intact in O(1) so Flow E stays `O(R_line)` instead of `O(R_total)`.
//! - `#118` (`R7P-03`): `reserve_resting_capacity` preallocates arena & buckets and is retained
//!   across `rebuild`.
//! - `#120` (`R7-01`): `resting_snapshot_dirty` invalidates stale `rest_entry_hash` after
//!   `on_mark_with_losses` so reverting marks never keep intermediate resting losses.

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

#[test]
fn issue116_exact_repro_duplicate_remove_and_on_fill_rejected_before_mutation() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    for ft in [FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        let positions = vec![perp_pos(1, 1, 100)];
        let buy_95 = make_resting(1, Side::Buy, 10, 95, 100, ft, &ZeroFeeModel);
        let buy_96 = make_resting(1, Side::Buy, 10, 96, 100, ft, &ZeroFeeModel);
        let resting = vec![buy_95, buy_96];

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&positions, &resting, 1);

        // First removal succeeds.
        cache.remove_order(&buy_95).unwrap();
        // Second removal of already-removed order must fail BEFORE any mutation.
        assert!(matches!(
            cache.remove_order(&buy_95),
            Err(RiskError::InvalidInput(_))
        ));

        let cand = perp_cand(1, Side::Buy, 1, 100, 100);
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&positions, &[buy_96], 1);
        let expected = fresh
            .evaluate_candidate_versioned(50, &positions, &[buy_96], 1, &cand, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(expected, (false, 50, 120));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    50,
                    &positions,
                    &[buy_96],
                    1,
                    &cand,
                    &ZeroFeeModel,
                    None
                )
                .unwrap(),
            expected
        );
        assert_eq!(
            cache.evaluate_cached(50, &cand, &ZeroFeeModel).unwrap(),
            expected
        );

        // Duplicate on_fill rejection before mutation (even when replacement is provided).
        let mut fill_cache =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fill_cache.rebuild(&positions, &resting, 1);
        fill_cache.on_fill(&buy_95, None, 10).unwrap();
        let rem_95 = make_resting(1, Side::Buy, 5, 95, 100, ft, &ZeroFeeModel);
        assert!(matches!(
            fill_cache.on_fill(&buy_95, None, 10),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            fill_cache.on_fill(&buy_95, Some(&rem_95), 5),
            Err(RiskError::InvalidInput(_))
        ));
        let pos_after_fill = vec![perp_pos(1, 11, 100)];
        let mut fresh_fill =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_fill.rebuild(&pos_after_fill, &[buy_96], 1);
        assert_eq!(
            fill_cache
                .evaluate_cached(50, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh_fill
                .evaluate_cached(50, &cand, &ZeroFeeModel)
                .unwrap()
        );
    }
}

#[test]
fn issue116_true_multiplicity_and_dirty_mark_membership_check() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let positions = vec![perp_pos(1, 1, 100)];
    let buy_95 = make_resting(1, Side::Buy, 10, 95, 100, ft, &ZeroFeeModel);
    let buy_96 = make_resting(1, Side::Buy, 10, 96, 100, ft, &ZeroFeeModel);

    // 1) True multiplicity: two identical orders in rebuild allow two removals and reject 3rd.
    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &[buy_95, buy_95, buy_96], 1);
    cache.remove_order(&buy_95).unwrap();
    cache.remove_order(&buy_95).unwrap();
    assert!(matches!(
        cache.remove_order(&buy_95),
        Err(RiskError::InvalidInput(_))
    ));
    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh.rebuild(&positions, &[buy_96], 1);
    let cand = perp_cand(1, Side::Buy, 1, 100, 100);
    assert_eq!(
        cache.evaluate_cached(50, &cand, &ZeroFeeModel).unwrap(),
        fresh.evaluate_cached(50, &cand, &ZeroFeeModel).unwrap()
    );

    // 2) Duplicate removal rejection AFTER on_mark_with_losses (shape check still rejects buy_95).
    let mut dirty_cache =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    dirty_cache.rebuild(&positions, &[buy_95, buy_96], 1);
    dirty_cache.remove_order(&buy_95).unwrap();
    let buy_96_at_90 = make_resting(1, Side::Buy, 10, 96, 90, ft, &ZeroFeeModel);
    dirty_cache
        .on_mark_with_losses(
            InstrumentId(1),
            90,
            90,
            buy_96_at_90.frag_loss_quanta,
            buy_96_at_90.raw_loss_quanta.max(0),
        )
        .unwrap();

    // Missing order at 95 must STILL be rejected both with mark 100 and mark 90!
    let buy_95_at_90 = make_resting(1, Side::Buy, 10, 95, 90, ft, &ZeroFeeModel);
    assert!(matches!(
        dirty_cache.remove_order(&buy_95),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        dirty_cache.remove_order(&buy_95_at_90),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        dirty_cache.on_fill(&buy_95_at_90, None, 10),
        Err(RiskError::InvalidInput(_))
    ));

    // Remaining order at 96 (matching OrderShapeKey) removes cleanly, and a repeat fails.
    dirty_cache.remove_order(&buy_96_at_90).unwrap();
    assert!(matches!(
        dirty_cache.remove_order(&buy_96_at_90),
        Err(RiskError::InvalidInput(_))
    ));

    let pos_90 = vec![perp_pos(1, 1, 90)];
    let mut fresh_empty = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh_empty.rebuild(&pos_90, &[], 1);
    let cand_90 = perp_cand(1, Side::Buy, 1, 90, 90);
    assert_eq!(
        dirty_cache
            .evaluate_cached(50, &cand_90, &ZeroFeeModel)
            .unwrap(),
        fresh_empty
            .evaluate_cached(50, &cand_90, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue117_fifo_oldest_order_remove_and_on_fill_are_o1_with_exact_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    for r_line in [1_000_usize, 10_000_usize] {
        let positions = vec![perp_pos(0, 10, 100)];
        let resting: Vec<RestingOrderExposure> = (0..r_line)
            .map(|i| make_resting(0, Side::Buy, 1, 100 + i as u128, 100, ft, &ZeroFeeModel))
            .collect();

        let oldest = resting[0];
        let newest = resting[r_line - 1];

        let mut fifo_cache =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fifo_cache.rebuild(&positions, &resting, 1);

        let iters = 2_000_u32;
        let t0 = Instant::now();
        for _ in 0..iters {
            fifo_cache.remove_order(&oldest).unwrap();
            fifo_cache.apply_order(&oldest).unwrap();
        }
        let fifo_remove_ns = t0.elapsed().as_nanos() as f64 / f64::from(iters);

        let t1 = Instant::now();
        for _ in 0..iters {
            fifo_cache.remove_order(&newest).unwrap();
            fifo_cache.apply_order(&newest).unwrap();
        }
        let lifo_remove_ns = t1.elapsed().as_nanos() as f64 / f64::from(iters);

        let rep = make_resting(0, Side::Buy, 1, 100, 100, ft, &ZeroFeeModel);
        let t2 = Instant::now();
        for _ in 0..iters {
            fifo_cache.on_fill(&oldest, Some(&rep), 1).unwrap();
        }
        let fifo_fill_ns = t2.elapsed().as_nanos() as f64 / f64::from(iters);

        eprintln!(
            "R7P-01 R_line={r_line}: fifo_remove_apply={fifo_remove_ns:.2} ns, \
             lifo_remove_apply={lifo_remove_ns:.2} ns, fifo_on_fill={fifo_fill_ns:.2} ns"
        );

        #[cfg(not(debug_assertions))]
        {
            assert!(
                fifo_remove_ns < 1_000.0,
                "FIFO remove+apply at R_line={r_line} took {fifo_remove_ns:.2} ns (expected O(1) < 1000 ns)"
            );
            assert!(
                fifo_fill_ns < 1_000.0,
                "FIFO on_fill at R_line={r_line} took {fifo_fill_ns:.2} ns (expected O(1) < 1000 ns)"
            );
        }

        // Parity check after `iters` fills on `oldest`.
        let mut expected_pos = positions;
        expected_pos[0].position_lots += i64::from(iters);
        let cand = perp_cand(0, Side::Buy, 2, 105, 105);
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&expected_pos, &resting, 1);
        assert_eq!(
            fifo_cache
                .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );
    }
}

#[test]
fn issue45_r7p02_flow_e_stays_o1_line_after_on_mark_with_losses_and_version_patch() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let prop = default_prop_fee();
    let fm = CountingFeeModel::new(prop);

    let p = 1_000_usize;
    let r = 100_000_usize;
    let r_line = r / p; // 100 per instrument

    for ft in [FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        let mut positions: Vec<PositionEntry> =
            (0..p as u64).map(|i| perp_pos(i, 10, 100)).collect();
        let mut resting: Vec<RestingOrderExposure> = (0..r)
            .map(|k| {
                let inst = (k % p) as u64;
                let rank = (k / p) as u128;
                make_resting(inst, Side::Buy, 1, 101 + rank, 100, ft, &prop)
            })
            .collect();

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&positions, &resting, 1);

        let cand_101 = perp_cand(0, Side::Buy, 1, 101, 101);
        let cand_102 = perp_cand(0, Side::Buy, 1, 102, 102);

        // 1) After on_mark_with_losses on line 0 -> Flow E MUST stay O(R_line) (<= 101 fee calls).
        let (mut sum_frag_103, mut sum_raw_103) = (0_i128, 0_i128);
        for ord in &mut resting {
            if ord.instrument_id == InstrumentId(0) {
                *ord = make_resting(0, Side::Buy, 1, ord.limit_price_ticks, 103, ft, &prop);
                sum_frag_103 += ord.frag_loss_quanta;
                sum_raw_103 += ord.raw_loss_quanta.max(0);
            }
        }
        positions[0].mark_price_ticks = 103;
        positions[0].index_price_ticks = 103;

        cache
            .on_mark_with_losses(InstrumentId(0), 103, 103, sum_frag_103, sum_raw_103)
            .unwrap();
        cache.ack_state_version(2);
        let _ = fm.take_calls();

        let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        truth.rebuild(&positions, &resting, 2);

        for (cand, step) in [(&cand_101, 0), (&cand_102, 1)].iter().cycle().take(6) {
            let got = cache
                .evaluate_candidate_versioned(10_000_000, &positions, &resting, 2, cand, &fm, None)
                .unwrap();
            let calls = fm.take_calls();
            let expected = truth
                .evaluate_candidate_versioned(
                    10_000_000, &positions, &resting, 2, cand, &prop, None,
                )
                .unwrap();
            assert_eq!(got, expected, "parity mismatch at step {step} ({ft:?})");
            let max_calls = match ft {
                FeeTreatment::RestingFeesIncluded => (r_line as u64) + 1,
                FeeTreatment::Adr0014 => 2, // candidate only
            };
            assert!(
                calls <= max_calls,
                "Flow E after on_mark_with_losses made {calls} fee calls (expected <= {max_calls}, NOT {r})"
            );
        }

        // 1b) apply_order + remove_order on line 0 after on_mark_with_losses still keeps Flow E O(R_line).
        let extra = make_resting(0, Side::Buy, 1, 200, 103, ft, &prop);
        cache.apply_order(&extra).unwrap();
        cache.remove_order(&extra).unwrap();
        let _ = fm.take_calls();
        let got_after_churn = cache
            .evaluate_candidate_versioned(10_000_000, &positions, &resting, 2, &cand_101, &fm, None)
            .unwrap();
        let calls_after_churn = fm.take_calls();
        let expected_after_churn = truth
            .evaluate_candidate_versioned(
                10_000_000, &positions, &resting, 2, &cand_101, &prop, None,
            )
            .unwrap();
        assert_eq!(got_after_churn, expected_after_churn);
        let max_calls_churn = match ft {
            FeeTreatment::RestingFeesIncluded => (r_line as u64) + 1,
            FeeTreatment::Adr0014 => 2,
        };
        assert!(calls_after_churn <= max_calls_churn);

        // 2) After version-bumped single-line mark patch on a fresh cache (state_version 1 -> 2,
        // inst 0 moved 100 -> 104 without calling on_mark_with_losses -> builds stays 1):
        let mut cache_v =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        let positions_v1: Vec<PositionEntry> =
            (0..p as u64).map(|i| perp_pos(i, 10, 100)).collect();
        let resting_v1: Vec<RestingOrderExposure> = (0..r)
            .map(|k| {
                let inst = (k % p) as u64;
                let rank = (k / p) as u128;
                make_resting(inst, Side::Buy, 1, 101 + rank, 100, ft, &prop)
            })
            .collect();
        cache_v.rebuild(&positions_v1, &resting_v1, 1);

        let mut positions_v2 = positions_v1;
        let mut resting_v2 = resting_v1;
        positions_v2[0].mark_price_ticks = 104;
        positions_v2[0].index_price_ticks = 104;
        for ord in &mut resting_v2 {
            if ord.instrument_id == InstrumentId(0) {
                *ord = make_resting(0, Side::Buy, 1, ord.limit_price_ticks, 104, ft, &prop);
            }
        }
        let builds_before_patch = cache_v.stats().builds;
        let _ = fm.take_calls();
        let _ = cache_v
            .evaluate_candidate_versioned(
                10_000_000,
                &positions_v2,
                &resting_v2,
                2,
                &perp_cand(0, Side::Buy, 1, 104, 104),
                &fm,
                None,
            )
            .unwrap();
        assert_eq!(cache_v.stats().builds, builds_before_patch);
        let _ = fm.take_calls();

        truth.rebuild(&positions_v2, &resting_v2, 2);
        for cand in [&cand_101, &cand_102, &cand_101, &cand_102] {
            let got = cache_v
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions_v2,
                    &resting_v2,
                    2,
                    cand,
                    &fm,
                    None,
                )
                .unwrap();
            let calls = fm.take_calls();
            let expected = truth
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions_v2,
                    &resting_v2,
                    2,
                    cand,
                    &prop,
                    None,
                )
                .unwrap();
            assert_eq!(got, expected);
            let max_calls = match ft {
                FeeTreatment::RestingFeesIncluded => (r_line as u64) + 1,
                FeeTreatment::Adr0014 => 2,
            };
            assert!(
                calls <= max_calls,
                "Flow E after version-bumped single-line patch made {calls} fee calls (expected <= {max_calls}, NOT {r})"
            );
        }

        // Release timing check for Flow E after on_mark_with_losses (on `cache`) and after patch (`cache_v`).
        if ft == FeeTreatment::RestingFeesIncluded {
            let iters = 2_000_u32;
            let mut sink = 0_i128;
            let t0 = Instant::now();
            for step in 0..iters {
                let c = if step % 2 == 0 { &cand_101 } else { &cand_102 };
                let res = cache
                    .evaluate_candidate_versioned(
                        10_000_000,
                        &positions,
                        &resting,
                        2,
                        std::hint::black_box(c),
                        &prop,
                        None,
                    )
                    .unwrap();
                sink ^= res.2;
            }
            let flow_e_mark_ns = t0.elapsed().as_nanos() as f64 / f64::from(iters);

            let t1 = Instant::now();
            for step in 0..iters {
                let c = if step % 2 == 0 { &cand_101 } else { &cand_102 };
                let res = cache_v
                    .evaluate_candidate_versioned(
                        10_000_000,
                        &positions_v2,
                        &resting_v2,
                        2,
                        std::hint::black_box(c),
                        &prop,
                        None,
                    )
                    .unwrap();
                sink ^= res.2;
            }
            let flow_e_patch_ns = t1.elapsed().as_nanos() as f64 / f64::from(iters);
            std::hint::black_box(sink);
            eprintln!(
                "R7P-02 Flow E (P={p}, R={r}, R_line={r_line}): after_on_mark_with_losses={flow_e_mark_ns:.2} ns/call, \
                 after_version_patch={flow_e_patch_ns:.2} ns/call"
            );
            #[cfg(not(debug_assertions))]
            {
                assert!(
                    flow_e_mark_ns < 5_000.0,
                    "Flow E after on_mark_with_losses took {flow_e_mark_ns:.2} ns (expected < 5000 ns)"
                );
                assert!(
                    flow_e_patch_ns < 5_000.0,
                    "Flow E after version patch took {flow_e_patch_ns:.2} ns (expected < 5000 ns)"
                );
            }
        }
    }
}

#[test]
fn issue118_reserve_resting_capacity_retained_across_rebuild_and_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let positions: Vec<PositionEntry> = (0..100_u64).map(|i| perp_pos(i, 5, 100)).collect();
    let resting: Vec<RestingOrderExposure> = (0..10_000_usize)
        .map(|k| {
            let inst = (k % 100) as u64;
            let limit = 100 + (k / 100) as u128;
            make_resting(inst, Side::Buy, 1, limit, 100, ft, &ZeroFeeModel)
        })
        .collect();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity(10_000);
    // Rebuild with 0 orders must retain the 10_000 reservation.
    cache.rebuild(&positions, &[], 1);
    for ord in &resting {
        cache.apply_order(ord).unwrap();
    }

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth.rebuild(&positions, &resting, 1);

    let cand = perp_cand(0, Side::Buy, 2, 105, 105);
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // Second rebuild with only 10 orders STILL retains 10_000 reservation and handles 10_000 apply_orders.
    cache.rebuild(&positions, &resting[..10], 2);
    for ord in &resting[10..] {
        cache.apply_order(ord).unwrap();
    }
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // Calling reserve_resting_capacity AFTER rebuild with live orders preserves live lookups/removals.
    cache.rebuild(&positions, &resting[..200], 3);
    cache.reserve_resting_capacity(15_000);
    for ord in &resting[200..500] {
        cache.apply_order(ord).unwrap();
    }
    for ord in &resting[..200] {
        cache.remove_order(ord).unwrap();
    }
    truth.rebuild(&positions, &resting[200..500], 3);
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue120_stale_resting_hash_after_on_mark_with_losses_scenarios_a_and_b() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    // Scenario (a): candidate on the moved instrument (position short 20, resting Sell 50 @ 92).
    // Marks 100 -> 80 (via on_mark_with_losses) -> 100 (host slices only).
    for ft in [FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        for versioned in [true, false] {
            let mut pos = vec![perp_pos(1, -20, 100)];
            let mut rest = vec![make_resting(1, Side::Sell, 50, 92, 100, ft, &ZeroFeeModel)];
            let mut cache =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            cache.rebuild(&pos, &rest, 1);

            pos[0].mark_price_ticks = 80;
            pos[0].index_price_ticks = 80;
            rest[0] = make_resting(1, Side::Sell, 50, 92, 80, ft, &ZeroFeeModel);
            cache
                .on_mark_with_losses(InstrumentId(1), 80, 80, 0, 0)
                .unwrap();
            cache.ack_state_version(2);

            // Revert host slices to mark 100 without mirroring on_mark_with_losses:
            pos[0].mark_price_ticks = 100;
            pos[0].index_price_ticks = 100;
            rest[0] = make_resting(1, Side::Sell, 50, 92, 100, ft, &ZeroFeeModel);
            let cand = perp_cand(1, Side::Buy, 1, 100, 100);

            let mut fresh =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh.rebuild(&pos, &rest, 3);
            let expected = fresh
                .evaluate_candidate_versioned(1099, &pos, &rest, 3, &cand, &ZeroFeeModel, None)
                .unwrap();
            assert_eq!(expected, (false, 1099, 1100));

            let got = if versioned {
                cache
                    .evaluate_candidate_versioned(1099, &pos, &rest, 3, &cand, &ZeroFeeModel, None)
                    .unwrap()
            } else {
                cache
                    .evaluate_candidate(1099, &pos, &rest, &cand, &ZeroFeeModel, None)
                    .unwrap()
            };
            assert_eq!(
                got, expected,
                "Scenario (a) diverged for ft={ft:?}, versioned={versioned}"
            );
        }
    }

    // Scenario (b): no position on moved inst 1 (Sell 50 @ 92 only), candidate on inst 2.
    for versioned in [true, false] {
        let pos: Vec<PositionEntry> = vec![];
        let mut rest = vec![make_resting(
            1,
            Side::Sell,
            50,
            92,
            100,
            FeeTreatment::RestingFeesIncluded,
            &ZeroFeeModel,
        )];
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            sem,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(&pos, &rest, 1);

        rest[0] = make_resting(
            1,
            Side::Sell,
            50,
            92,
            80,
            FeeTreatment::RestingFeesIncluded,
            &ZeroFeeModel,
        );
        cache
            .on_mark_with_losses(InstrumentId(1), 80, 80, 0, 0)
            .unwrap();
        cache.ack_state_version(2);

        // Host slices return to mark 100 without mirroring:
        rest[0] = make_resting(
            1,
            Side::Sell,
            50,
            92,
            100,
            FeeTreatment::RestingFeesIncluded,
            &ZeroFeeModel,
        );
        let cand_inst2 = perp_cand(2, Side::Buy, 10, 100, 100);

        let mut fresh = IncrementalAccountCache::new(
            AccountId(1),
            sem,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        fresh.rebuild(&pos, &rest, 3);
        let expected = fresh
            .evaluate_candidate_versioned(999, &pos, &rest, 3, &cand_inst2, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(expected, (false, 999, 1000));

        for ver in [3_u64, 4, 5] {
            let got = if versioned {
                cache
                    .evaluate_candidate_versioned(
                        999,
                        &pos,
                        &rest,
                        ver,
                        &cand_inst2,
                        &ZeroFeeModel,
                        None,
                    )
                    .unwrap()
            } else {
                cache
                    .evaluate_candidate(999, &pos, &rest, &cand_inst2, &ZeroFeeModel, None)
                    .unwrap()
            };
            assert_eq!(
                got, expected,
                "Scenario (b) diverged at ver={ver}, versioned={versioned}"
            );
        }
    }
}
