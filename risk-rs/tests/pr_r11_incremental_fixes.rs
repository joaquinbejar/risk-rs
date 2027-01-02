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

mod common;
#[cfg(not(debug_assertions))]
use common::TimingGuards;

static PERF_TEST_RWLOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(not(debug_assertions))]
fn perf_write_guard() -> std::sync::RwLockWriteGuard<'static, ()> {
    PERF_TEST_RWLOCK.write().unwrap_or_else(|e| e.into_inner())
}

fn perf_read_guard() -> std::sync::RwLockReadGuard<'static, ()> {
    PERF_TEST_RWLOCK.read().unwrap_or_else(|e| e.into_inner())
}

use risk_rs::{
    AccountId, FeeModel, FeeScheduleIdentity, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput,
    PositionEntry, ProportionalFeeModel, RejectReason, RestingOrderExposure, RiskError,
    SellFeeBound, Side, ZeroFeeModel, compute_order_risk_terms,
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
    let _read_guard = perf_read_guard();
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
    let _read_guard = perf_read_guard();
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
        // Warmup pass.
        for _ in 0..iters {
            fifo_cache.remove_order(&oldest).unwrap();
            fifo_cache.apply_order(&oldest).unwrap();
            fifo_cache.remove_order(&newest).unwrap();
            fifo_cache.apply_order(&newest).unwrap();
        }
        let rep = make_resting(0, Side::Buy, 1, 100, 100, ft, &ZeroFeeModel);
        let mut total_fills = 0_i64;
        for _ in 0..iters {
            fifo_cache.on_fill(&oldest, Some(&rep), 1).unwrap();
            total_fills += 1;
        }

        let mut fifo_remove_ns = f64::INFINITY;
        let mut lifo_remove_ns = f64::INFINITY;
        let mut fifo_fill_ns = f64::INFINITY;
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        for _ in 0..7_usize {
            let t0 = Instant::now();
            for _ in 0..iters {
                fifo_cache.remove_order(&oldest).unwrap();
                fifo_cache.apply_order(&oldest).unwrap();
            }
            fifo_remove_ns = fifo_remove_ns.min(t0.elapsed().as_nanos() as f64 / f64::from(iters));

            let t1 = Instant::now();
            for _ in 0..iters {
                fifo_cache.remove_order(&newest).unwrap();
                fifo_cache.apply_order(&newest).unwrap();
            }
            lifo_remove_ns = lifo_remove_ns.min(t1.elapsed().as_nanos() as f64 / f64::from(iters));

            let t2 = Instant::now();
            for _ in 0..iters {
                fifo_cache.on_fill(&oldest, Some(&rep), 1).unwrap();
                total_fills += 1;
            }
            fifo_fill_ns = fifo_fill_ns.min(t2.elapsed().as_nanos() as f64 / f64::from(iters));
        }

        eprintln!(
            "R7P-01 R_line={r_line}: fifo_remove_apply={fifo_remove_ns:.2} ns, \
             lifo_remove_apply={lifo_remove_ns:.2} ns, fifo_on_fill={fifo_fill_ns:.2} ns"
        );

        #[cfg(not(debug_assertions))]
        {
            assert!(
                fifo_remove_ns < 2_500.0,
                "FIFO remove+apply at R_line={r_line} took {fifo_remove_ns:.2} ns (expected O(1) < 2500 ns)"
            );
            assert!(
                fifo_fill_ns < 2_500.0,
                "FIFO on_fill at R_line={r_line} took {fifo_fill_ns:.2} ns (expected O(1) < 2500 ns)"
            );
            assert!(
                fifo_remove_ns < lifo_remove_ns * 3.0 + 300.0,
                "FIFO remove+apply ({fifo_remove_ns:.2} ns) regressed vs LIFO ({lifo_remove_ns:.2} ns) at R_line={r_line}"
            );
        }

        // Parity check after `total_fills` fills on `oldest`.
        let mut expected_pos = positions;
        expected_pos[0].position_lots += total_fills;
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
            let base_pos = [perp_pos(0, 10, 100)];
            let base_rest = [make_resting(0, Side::Buy, 1, 101, 100, ft, &prop)];
            let mut base_cache =
                IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
            base_cache.rebuild(&base_pos, &base_rest, 1);
            let base_c1 = perp_cand(0, Side::Buy, 1, 101, 101);
            let base_c2 = perp_cand(0, Side::Buy, 1, 102, 102);
            let _ = base_cache
                .evaluate_candidate_versioned(
                    10_000_000, &base_pos, &base_rest, 1, &base_c1, &prop, None,
                )
                .unwrap();

            let (
                base_p100_mark_ns,
                base_p100_patch_ns,
                flow_e_base_ns,
                flow_e_mark_ns,
                flow_e_patch_ns,
            ) = {
                let p_sm = 100_usize;
                let r_sm = p_sm * r_line;
                let mut pos_sm: Vec<PositionEntry> =
                    (0..p_sm as u64).map(|i| perp_pos(i, 10, 100)).collect();
                let mut rest_sm: Vec<RestingOrderExposure> = (0..r_sm)
                    .map(|k| {
                        let inst = (k % p_sm) as u64;
                        let rank = (k / p_sm) as u128;
                        make_resting(inst, Side::Buy, 1, 101 + rank, 100, ft, &prop)
                    })
                    .collect();
                let mut cache_sm =
                    IncrementalAccountCache::new(AccountId(3), sem, ft, tiers.clone()).unwrap();
                cache_sm.rebuild(&pos_sm, &rest_sm, 1);
                let (mut sum_f, mut sum_r) = (0_i128, 0_i128);
                for ord in &mut rest_sm {
                    if ord.instrument_id == InstrumentId(0) {
                        *ord = make_resting(0, Side::Buy, 1, ord.limit_price_ticks, 103, ft, &prop);
                        sum_f += ord.frag_loss_quanta;
                        sum_r += ord.raw_loss_quanta.max(0);
                    }
                }
                pos_sm[0].mark_price_ticks = 103;
                pos_sm[0].index_price_ticks = 103;
                cache_sm
                    .on_mark_with_losses(InstrumentId(0), 103, 103, sum_f, sum_r)
                    .unwrap();
                cache_sm.ack_state_version(2);

                let mut cache_sm_v =
                    IncrementalAccountCache::new(AccountId(4), sem, ft, tiers.clone()).unwrap();
                let pos_sm_v1: Vec<PositionEntry> =
                    (0..p_sm as u64).map(|i| perp_pos(i, 10, 100)).collect();
                let rest_sm_v1: Vec<RestingOrderExposure> = (0..r_sm)
                    .map(|k| {
                        let inst = (k % p_sm) as u64;
                        let rank = (k / p_sm) as u128;
                        make_resting(inst, Side::Buy, 1, 101 + rank, 100, ft, &prop)
                    })
                    .collect();
                cache_sm_v.rebuild(&pos_sm_v1, &rest_sm_v1, 1);
                let mut pos_sm_v2 = pos_sm_v1;
                let mut rest_sm_v2 = rest_sm_v1;
                pos_sm_v2[0].mark_price_ticks = 104;
                pos_sm_v2[0].index_price_ticks = 104;
                for ord in &mut rest_sm_v2 {
                    if ord.instrument_id == InstrumentId(0) {
                        *ord = make_resting(0, Side::Buy, 1, ord.limit_price_ticks, 104, ft, &prop);
                    }
                }
                let _ = cache_sm_v
                    .evaluate_candidate_versioned(
                        10_000_000,
                        &pos_sm_v2,
                        &rest_sm_v2,
                        2,
                        &perp_cand(0, Side::Buy, 1, 104, 104),
                        &prop,
                        None,
                    )
                    .unwrap();

                let mut sink = 0_i128;
                #[cfg(not(debug_assertions))]
                let _perf_guard = perf_write_guard();
                let tm = Instant::now();
                for step in 0..iters {
                    let c = if step % 2 == 0 { &cand_101 } else { &cand_102 };
                    let res = cache_sm
                        .evaluate_candidate_versioned(
                            10_000_000,
                            &pos_sm,
                            &rest_sm,
                            2,
                            std::hint::black_box(c),
                            &prop,
                            None,
                        )
                        .unwrap();
                    sink ^= res.2;
                }
                let base_p100_mark_ns = tm.elapsed().as_nanos() as f64 / f64::from(iters);

                let tp = Instant::now();
                for step in 0..iters {
                    let c = if step % 2 == 0 { &cand_101 } else { &cand_102 };
                    let res = cache_sm_v
                        .evaluate_candidate_versioned(
                            10_000_000,
                            &pos_sm_v2,
                            &rest_sm_v2,
                            2,
                            std::hint::black_box(c),
                            &prop,
                            None,
                        )
                        .unwrap();
                    sink ^= res.2;
                }
                let base_p100_patch_ns = tp.elapsed().as_nanos() as f64 / f64::from(iters);

                let tb = Instant::now();
                for step in 0..iters {
                    let c = if step % 2 == 0 { &base_c1 } else { &base_c2 };
                    let res = base_cache
                        .evaluate_candidate_versioned(
                            10_000_000,
                            &base_pos,
                            &base_rest,
                            1,
                            std::hint::black_box(c),
                            &prop,
                            None,
                        )
                        .unwrap();
                    sink ^= res.2;
                }
                let flow_e_base_ns = tb.elapsed().as_nanos() as f64 / f64::from(iters);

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
                #[cfg(not(debug_assertions))]
                drop(_perf_guard);
                std::hint::black_box(sink);
                (
                    base_p100_mark_ns,
                    base_p100_patch_ns,
                    flow_e_base_ns,
                    flow_e_mark_ns,
                    flow_e_patch_ns,
                )
            };
            eprintln!(
                "R7P-02 Flow E (P={p}, R={r}, R_line={r_line}): base={flow_e_base_ns:.2} ns/call, \
                 p100_mark={base_p100_mark_ns:.2} ns/call, p100_patch={base_p100_patch_ns:.2} ns/call, \
                 after_on_mark_with_losses={flow_e_mark_ns:.2} ns/call, \
                 after_version_patch={flow_e_patch_ns:.2} ns/call"
            );
            #[cfg(not(debug_assertions))]
            {
                assert!(
                    flow_e_mark_ns < 50_000.0 && flow_e_mark_ns < flow_e_base_ns.max(1.0) * 30.0,
                    "Flow E after on_mark_with_losses took {flow_e_mark_ns:.2} ns (baseline {flow_e_base_ns:.2} ns, expected < 30x and < 50000 ns)"
                );
                assert!(
                    flow_e_patch_ns < 50_000.0 && flow_e_patch_ns < flow_e_base_ns.max(1.0) * 30.0,
                    "Flow E after version patch took {flow_e_patch_ns:.2} ns (baseline {flow_e_base_ns:.2} ns, expected < 30x and < 50000 ns)"
                );
                assert!(
                    flow_e_mark_ns <= base_p100_mark_ns.max(1.0) * 1.75,
                    "Flow E P=1000 vs P=100 after on_mark_with_losses: {flow_e_mark_ns:.2} ns > 1.75x {base_p100_mark_ns:.2} ns"
                );
                assert!(
                    flow_e_patch_ns <= base_p100_patch_ns.max(1.0) * 1.75,
                    "Flow E P=1000 vs P=100 after version patch: {flow_e_patch_ns:.2} ns > 1.75x {base_p100_patch_ns:.2} ns"
                );
            }
            let _ = (base_p100_mark_ns, base_p100_patch_ns);
        }
    }
}

#[test]
fn issue118_reserve_resting_capacity_retained_across_rebuild_and_parity() {
    let _read_guard = perf_read_guard();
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
    let _read_guard = perf_read_guard();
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

#[test]
fn issue116_n8_01_stale8_dirty_line_rejects_stale_record_before_mutation() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let fee_100bps = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        for (fee_model, is_zero_fee) in [
            (&ZeroFeeModel as &dyn FeeModel, true),
            (&fee_100bps as &dyn FeeModel, false),
        ] {
            let positions_100 = vec![perp_pos(1, 5, 100)];
            let stale_sell = make_resting(1, Side::Sell, 10, 95, 100, ft, fee_model);
            if !is_zero_fee {
                match ft {
                    FeeTreatment::Adr0014 => assert_eq!(stale_sell.frag_loss_quanta, 50),
                    FeeTreatment::RestingFeesIncluded => {
                        assert_eq!(stale_sell.frag_loss_quanta, 70)
                    }
                }
            }
            let positions_80 = vec![perp_pos(1, 5, 80)];
            let current_sell = make_resting(1, Side::Sell, 10, 95, 80, ft, fee_model);
            assert_eq!(current_sell.frag_loss_quanta, 0);

            let cand_80 = perp_cand(1, Side::Buy, 1, 80, 80);

            // 1) remove_order: stale mark-100 record must be rejected on dirty mark-80 line.
            let mut cache_rm =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            cache_rm.rebuild(&positions_100, &[stale_sell], 1);
            cache_rm
                .on_mark_with_losses(InstrumentId(1), 80, 80, 0, 0)
                .unwrap();
            cache_rm.ack_state_version(2);

            assert!(matches!(
                cache_rm.remove_order(&stale_sell),
                Err(RiskError::InvalidInput(_))
            ));

            let mut fresh_with_order =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh_with_order.rebuild(&positions_80, &[current_sell], 2);
            let expected_with_order = fresh_with_order
                .evaluate_candidate_versioned(
                    47,
                    &positions_80,
                    &[current_sell],
                    2,
                    &cand_80,
                    fee_model,
                    None,
                )
                .unwrap();
            if is_zero_fee {
                assert_eq!(expected_with_order, (false, 47, 48));
            }
            assert_eq!(
                cache_rm
                    .evaluate_candidate_versioned(
                        47,
                        &positions_80,
                        &[current_sell],
                        2,
                        &cand_80,
                        fee_model,
                        None,
                    )
                    .unwrap(),
                expected_with_order
            );
            assert_eq!(
                cache_rm.evaluate_cached(47, &cand_80, fee_model).unwrap(),
                expected_with_order
            );

            // Current mark-80 record is accepted cleanly and matches fresh empty book.
            cache_rm.remove_order(&current_sell).unwrap();
            let mut fresh_empty =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh_empty.rebuild(&positions_80, &[], 2);
            assert_eq!(
                cache_rm.evaluate_cached(47, &cand_80, fee_model).unwrap(),
                fresh_empty
                    .evaluate_cached(47, &cand_80, fee_model)
                    .unwrap()
            );

            // 2) on_fill: stale mark-100 record must be rejected on dirty mark-80 line.
            let mut cache_fill =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            cache_fill.rebuild(&positions_100, &[stale_sell], 1);
            cache_fill
                .on_mark_with_losses(InstrumentId(1), 80, 80, 0, 0)
                .unwrap();
            cache_fill.ack_state_version(2);

            assert!(matches!(
                cache_fill.on_fill(&stale_sell, None, 10),
                Err(RiskError::InvalidInput(_))
            ));
            assert_eq!(
                cache_fill
                    .evaluate_candidate_versioned(
                        39,
                        &positions_80,
                        &[current_sell],
                        2,
                        &cand_80,
                        fee_model,
                        None,
                    )
                    .unwrap(),
                fresh_with_order
                    .evaluate_candidate_versioned(
                        39,
                        &positions_80,
                        &[current_sell],
                        2,
                        &cand_80,
                        fee_model,
                        None,
                    )
                    .unwrap()
            );

            cache_fill.on_fill(&current_sell, None, 10).unwrap();
            let positions_80_filled = vec![perp_pos(1, -5, 80)];
            let mut fresh_filled =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh_filled.rebuild(&positions_80_filled, &[], 2);
            let expected_filled = fresh_filled
                .evaluate_cached(39, &cand_80, fee_model)
                .unwrap();
            if is_zero_fee {
                assert_eq!(expected_filled, (false, 39, 40));
            }
            assert_eq!(
                cache_fill.evaluate_cached(39, &cand_80, fee_model).unwrap(),
                expected_filled
            );
        }
    }
}

#[test]
fn issue126_r8_01_slice_patch_rebuilds_per_line_index_b1_b2_and_silent_amend_fuzz() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let pos = vec![perp_pos(1, 10, 100)];
    let buy_96 = make_resting(1, Side::Buy, 1, 96, 100, ft, &ZeroFeeModel);
    let buy_95 = make_resting(1, Side::Buy, 1, 95, 100, ft, &ZeroFeeModel);
    let buy_97 = make_resting(1, Side::Buy, 1, 97, 100, ft, &ZeroFeeModel);
    let amended_rest = vec![buy_95, buy_97];

    let cand_100 = perp_cand(1, Side::Buy, 1, 100, 100);
    let cand_96 = perp_cand(1, Side::Buy, 1, 96, 96);

    // B1 (unversioned): {1@96, 1@96} -> {1@95, 1@97} patched without rebuild, then mark-96 overlay & remove_order.
    {
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&pos, &[buy_96, buy_96], 1);
        let builds_before = cache.stats().builds;

        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&pos, &amended_rest, 1);

        assert_eq!(
            cache
                .evaluate_candidate(1_000, &pos, &amended_rest, &cand_100, &ZeroFeeModel, None)
                .unwrap(),
            fresh
                .evaluate_candidate(1_000, &pos, &amended_rest, &cand_100, &ZeroFeeModel, None)
                .unwrap()
        );
        assert_eq!(cache.stats().builds, builds_before);

        let got_96 = cache
            .evaluate_candidate(1_000, &pos, &amended_rest, &cand_96, &ZeroFeeModel, None)
            .unwrap();
        let exp_96 = fresh
            .evaluate_candidate(1_000, &pos, &amended_rest, &cand_96, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(exp_96, (true, 1_000, 126));
        assert_eq!(got_96, exp_96);

        assert!(matches!(
            cache.remove_order(&buy_96),
            Err(RiskError::InvalidInput(_))
        ));
        cache.remove_order(&buy_95).unwrap();
        fresh.remove_order(&buy_95).unwrap();
        assert_eq!(
            cache
                .evaluate_cached(1_000, &cand_96, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(1_000, &cand_96, &ZeroFeeModel)
                .unwrap()
        );
    }

    // B2 (versioned): version 1 -> 2 without mirroring amend, collateral 125 must reject (126).
    {
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&pos, &[buy_96, buy_96], 1);
        let builds_before = cache.stats().builds;

        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&pos, &amended_rest, 2);

        let _ = cache
            .evaluate_candidate_versioned(
                125,
                &pos,
                &amended_rest,
                2,
                &cand_100,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(cache.stats().builds, builds_before);

        let got = cache
            .evaluate_candidate_versioned(
                125,
                &pos,
                &amended_rest,
                2,
                &cand_96,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        let exp = fresh
            .evaluate_candidate_versioned(
                125,
                &pos,
                &amended_rest,
                2,
                &cand_96,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(exp, (false, 125, 126));
        assert_eq!(got, exp);
    }

    // Differential fuzz test including silent same-lots/same-cash resting amend ops.
    let prop_fee = default_prop_fee();
    for (sem_cfg, ft_cfg, fee_impl) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            &prop_fee as &dyn FeeModel,
        ),
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            &prop_fee as &dyn FeeModel,
        ),
        (
            FillSubsetSemantics::AllOrdersFilled,
            FeeTreatment::Adr0014,
            &ZeroFeeModel as &dyn FeeModel,
        ),
    ] {
        for versioned in [true, false] {
            for seed in 1_u64..=32_u64 {
                let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x517C_C1B7_2722_0A95;
                let next_u64 = |s: &mut u64| -> u64 {
                    *s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut z = *s;
                    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    z ^ (z >> 31)
                };

                let mut marks = [100_u128, 100_u128];
                let mut host_pos = vec![perp_pos(1, 5, marks[0]), perp_pos(2, -3, marks[1])];
                let mut host_rest = vec![
                    make_resting(1, Side::Buy, 1, 90, marks[0], ft_cfg, fee_impl),
                    make_resting(1, Side::Buy, 1, 110, marks[0], ft_cfg, fee_impl),
                    make_resting(1, Side::Sell, 1, 90, marks[0], ft_cfg, fee_impl),
                    make_resting(1, Side::Sell, 1, 110, marks[0], ft_cfg, fee_impl),
                    make_resting(2, Side::Buy, 2, 95, marks[1], ft_cfg, fee_impl),
                ];

                let mut ver = 1_u64;
                let mut cache =
                    IncrementalAccountCache::new(AccountId(1), sem_cfg, ft_cfg, tiers.clone())
                        .unwrap();
                cache.rebuild(&host_pos, &host_rest, ver);

                for step in 0..60_u64 {
                    let op = next_u64(&mut rng) % 5;
                    match op {
                        0 => {
                            // Silent amend on inst 1 preserving order count, lots, and cash net.
                            let side = if (next_u64(&mut rng) & 1) == 0 {
                                Side::Buy
                            } else {
                                Side::Sell
                            };
                            let indices: Vec<usize> = host_rest
                                .iter()
                                .enumerate()
                                .filter(|(_, o)| {
                                    o.instrument_id == InstrumentId(1) && o.side == side
                                })
                                .map(|(i, _)| i)
                                .collect();
                            if indices.len() >= 2 {
                                let i0 = indices[0];
                                let i1 = indices[1];
                                let l0 = host_rest[i0].limit_price_ticks;
                                let l1 = host_rest[i1].limit_price_ticks;
                                let q0 = host_rest[i0].qty_lots;
                                let q1 = host_rest[i1].qty_lots;
                                if q0 == q1 && l0 > 20 && l1 < 200 {
                                    let delta = 1 + (next_u64(&mut rng) % 5) as u128;
                                    let (nl0, nl1) = if (next_u64(&mut rng) & 1) == 0 {
                                        (l0.saturating_sub(delta).max(1), l1 + delta)
                                    } else {
                                        (l0 + delta, l1.saturating_sub(delta).max(1))
                                    };
                                    if nl0 + nl1 == l0 + l1 {
                                        host_rest[i0] = make_resting(
                                            1, side, q0, nl0, marks[0], ft_cfg, fee_impl,
                                        );
                                        host_rest[i1] = make_resting(
                                            1, side, q1, nl1, marks[0], ft_cfg, fee_impl,
                                        );
                                        ver += 1;
                                    }
                                }
                            }
                        }
                        1 => {
                            // Mirrored apply_order on inst 1 or 2.
                            let inst_idx = (next_u64(&mut rng) & 1) as usize;
                            let side = if (next_u64(&mut rng) & 1) == 0 {
                                Side::Buy
                            } else {
                                Side::Sell
                            };
                            let lim = 80 + (next_u64(&mut rng) % 41) as u128;
                            let ord = make_resting(
                                (inst_idx + 1) as u64,
                                side,
                                1,
                                lim,
                                marks[inst_idx],
                                ft_cfg,
                                fee_impl,
                            );
                            host_rest.push(ord);
                            cache.apply_order(&ord).unwrap();
                            ver += 1;
                            cache.ack_state_version(ver);
                        }
                        2 => {
                            // Mirrored remove_order.
                            if !host_rest.is_empty() {
                                let idx = (next_u64(&mut rng) as usize) % host_rest.len();
                                let ord = host_rest.remove(idx);
                                cache.remove_order(&ord).unwrap();
                                ver += 1;
                                cache.ack_state_version(ver);
                            }
                        }
                        3 => {
                            // Mirrored on_mark_with_losses on inst 1 or 2.
                            let inst_idx = (next_u64(&mut rng) & 1) as usize;
                            let new_mark = 75 + (next_u64(&mut rng) % 51) as u128;
                            marks[inst_idx] = new_mark;
                            host_pos[inst_idx].mark_price_ticks = new_mark;
                            host_pos[inst_idx].index_price_ticks = new_mark;
                            let inst_id = InstrumentId((inst_idx + 1) as u64);
                            let (mut fl_sum, mut rl_sum) = (0_i128, 0_i128);
                            for ord in &mut host_rest {
                                if ord.instrument_id == inst_id {
                                    *ord = make_resting(
                                        inst_id.0,
                                        ord.side,
                                        ord.qty_lots,
                                        ord.limit_price_ticks,
                                        new_mark,
                                        ft_cfg,
                                        fee_impl,
                                    );
                                    fl_sum += ord.frag_loss_quanta;
                                    rl_sum += ord.raw_loss_quanta.max(0);
                                }
                            }
                            cache
                                .on_mark_with_losses(inst_id, new_mark, new_mark, fl_sum, rl_sum)
                                .unwrap();
                            ver += 1;
                            cache.ack_state_version(ver);
                        }
                        _ => {
                            // Mirrored full on_fill.
                            if !host_rest.is_empty() {
                                let idx = (next_u64(&mut rng) as usize) % host_rest.len();
                                let ord = host_rest.remove(idx);
                                let pos_idx = (ord.instrument_id.0 - 1) as usize;
                                let qty = i64::try_from(ord.qty_lots).unwrap();
                                match ord.side {
                                    Side::Buy => host_pos[pos_idx].position_lots += qty,
                                    Side::Sell => host_pos[pos_idx].position_lots -= qty,
                                }
                                cache.on_fill(&ord, None, ord.qty_lots).unwrap();
                                ver += 1;
                                cache.ack_state_version(ver);
                            }
                        }
                    }

                    // Evaluate candidate (alternating current and differing overlay marks on inst 1).
                    let eval_mark = if (step & 1) == 0 {
                        marks[0]
                    } else {
                        marks[0] + 7
                    };
                    let cand = perp_cand(1, Side::Buy, 1, eval_mark, eval_mark);
                    let mut fresh =
                        IncrementalAccountCache::new(AccountId(1), sem_cfg, ft_cfg, tiers.clone())
                            .unwrap();
                    fresh.rebuild(&host_pos, &host_rest, ver);
                    let expected = fresh
                        .evaluate_candidate_versioned(
                            1_000, &host_pos, &host_rest, ver, &cand, fee_impl, None,
                        )
                        .unwrap();
                    let got = if versioned {
                        cache
                            .evaluate_candidate_versioned(
                                1_000, &host_pos, &host_rest, ver, &cand, fee_impl, None,
                            )
                            .unwrap()
                    } else {
                        cache
                            .evaluate_candidate(1_000, &host_pos, &host_rest, &cand, fee_impl, None)
                            .unwrap()
                    };
                    assert_eq!(
                        got, expected,
                        "fuzz mismatch sem={sem_cfg:?} ft={ft_cfg:?} ver={versioned} seed={seed} step={step}"
                    );
                }
            }
        }
    }
}

#[test]
fn issue127_r8p_02_same_shape_distinct_mark_orders_o1_ops_and_linear_rebuild() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    for k_orders in [1_000_usize, 10_000_usize] {
        let positions = vec![perp_pos(0, 10, 100)];
        let resting: Vec<RestingOrderExposure> = (0..k_orders)
            .map(|i| {
                // Identical shape (inst=0, Buy 1 @ 90), distinct placement marks.
                make_resting(0, Side::Buy, 1, 90, 100 + i as u128, ft, &ZeroFeeModel)
            })
            .collect();

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        // Warmup rebuild + ops.
        cache.rebuild(&positions, &resting, 1);

        let oldest = resting[0];
        let newest = resting[k_orders - 1];
        let iters = 2_000_u32;
        for _ in 0..iters {
            cache.remove_order(&oldest).unwrap();
            cache.apply_order(&oldest).unwrap();
            cache.remove_order(&newest).unwrap();
            cache.apply_order(&newest).unwrap();
        }

        let mut rebuild_ms = f64::INFINITY;
        let mut oldest_ns = f64::INFINITY;
        let mut newest_ns = f64::INFINITY;
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        for sample in 0..7_u64 {
            let t_reb = Instant::now();
            cache.rebuild(&positions, &resting, 2 + sample);
            rebuild_ms = rebuild_ms.min(t_reb.elapsed().as_secs_f64() * 1_000.0);

            let t0 = Instant::now();
            for _ in 0..iters {
                cache.remove_order(&oldest).unwrap();
                cache.apply_order(&oldest).unwrap();
            }
            oldest_ns = oldest_ns.min(t0.elapsed().as_nanos() as f64 / f64::from(iters));

            let t1 = Instant::now();
            for _ in 0..iters {
                cache.remove_order(&newest).unwrap();
                cache.apply_order(&newest).unwrap();
            }
            newest_ns = newest_ns.min(t1.elapsed().as_nanos() as f64 / f64::from(iters));
        }

        eprintln!(
            "R8P-02 K={k_orders}: rebuild={rebuild_ms:.3} ms, oldest_remove_apply={oldest_ns:.2} ns, newest_remove_apply={newest_ns:.2} ns"
        );

        #[cfg(not(debug_assertions))]
        {
            assert!(
                oldest_ns < 3_500.0,
                "same-shape oldest remove+apply at K={k_orders} took {oldest_ns:.2} ns (expected O(1) < 3500 ns)"
            );
            assert!(
                newest_ns < 3_500.0,
                "same-shape newest remove+apply at K={k_orders} took {newest_ns:.2} ns (expected O(1) < 3500 ns)"
            );
            assert!(
                rebuild_ms < 50.0,
                "same-shape rebuild at K={k_orders} took {rebuild_ms:.3} ms (expected O(K) < 50 ms)"
            );
            assert!(
                oldest_ns < newest_ns * 3.0 + 300.0,
                "same-shape oldest ({oldest_ns:.2} ns) regressed vs newest ({newest_ns:.2} ns) at K={k_orders}"
            );
        }

        // Clean-line parity + stale-check on dirty line after on_mark_with_losses.
        cache.remove_order(&oldest).unwrap();
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&positions, &resting[1..], 1);
        let cand_overlay = perp_cand(0, Side::Buy, 1, 105, 105);
        assert_eq!(
            cache
                .evaluate_cached(10_000_000, &cand_overlay, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(10_000_000, &cand_overlay, &ZeroFeeModel)
                .unwrap()
        );
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting[1..],
                    1,
                    &cand_overlay,
                    &ZeroFeeModel,
                    None
                )
                .unwrap(),
            fresh
                .evaluate_candidate_versioned(
                    10_000_000,
                    &positions,
                    &resting[1..],
                    1,
                    &cand_overlay,
                    &ZeroFeeModel,
                    None
                )
                .unwrap()
        );

        // Dirty-line sync + stale rejection check on same-shape book (K = 1_000).
        if k_orders == 1_000 {
            let current_90_at_80 = make_resting(0, Side::Buy, 1, 90, 80, ft, &ZeroFeeModel);
            let sum_frag =
                i128::try_from(k_orders - 1).unwrap() * current_90_at_80.frag_loss_quanta;
            let sum_raw =
                i128::try_from(k_orders - 1).unwrap() * current_90_at_80.raw_loss_quanta.max(0);
            cache
                .on_mark_with_losses(InstrumentId(0), 80, 80, sum_frag, sum_raw)
                .unwrap();
            assert!(matches!(
                cache.remove_order(&resting[1]),
                Err(RiskError::InvalidInput(_))
            ));
            cache.remove_order(&current_90_at_80).unwrap();
            let pos_80 = vec![perp_pos(0, 10, 80)];
            let mut rest_80 = vec![current_90_at_80; k_orders - 2];
            fresh.rebuild(&pos_80, &rest_80, 1);
            let cand_80 = perp_cand(0, Side::Buy, 1, 80, 80);
            assert_eq!(
                cache
                    .evaluate_cached(10_000_000, &cand_80, &ZeroFeeModel)
                    .unwrap(),
                fresh
                    .evaluate_cached(10_000_000, &cand_80, &ZeroFeeModel)
                    .unwrap()
            );
            let _ = &mut rest_80;
        }
    }
}

#[test]
fn issue128_r8p_04_sparse_bucket_clear_after_peak_reservation_is_o_r() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let positions: Vec<PositionEntry> = (0..10_u64).map(|i| perp_pos(i, 5, 100)).collect();
    let resting_100: Vec<RestingOrderExposure> = (0..100_usize)
        .map(|k| {
            make_resting(
                (k % 10) as u64,
                Side::Buy,
                1,
                90 + (k / 10) as u128,
                100,
                ft,
                &ZeroFeeModel,
            )
        })
        .collect();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity(1_000_000);
    cache.rebuild(&positions, &resting_100, 1);

    let iters = 200_u32;
    let rebuild_us = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t0 = Instant::now();
        for step in 0..iters {
            cache.rebuild(&positions, &resting_100, u64::from(step) + 2);
        }
        t0.elapsed().as_micros() as f64 / f64::from(iters)
    };
    eprintln!(
        "R8P-04 rebuild(P=10, R=100) after reserve_resting_capacity(1_000_000): {rebuild_us:.2} us"
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            rebuild_us < 25.0,
            "rebuild(P=10, R=100) after reserve(1_000_000) took {rebuild_us:.2} us (expected O(R) < 25 us)"
        );
    }

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh.rebuild(&positions, &resting_100, 1);
    let cand = perp_cand(0, Side::Buy, 1, 105, 105);
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // Also verify sparse clearing after a large 100k-order rebuild drops down to 100 orders.
    let resting_100k: Vec<RestingOrderExposure> = (0..100_000_usize)
        .map(|k| {
            make_resting(
                (k % 10) as u64,
                Side::Buy,
                1,
                90 + (k / 10) as u128,
                100,
                ft,
                &ZeroFeeModel,
            )
        })
        .collect();
    cache.rebuild(&positions, &resting_100k, 500);
    cache.rebuild(&positions, &resting_100, 501);
    let rebuild_after_peak_us = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t1 = Instant::now();
        for step in 0..iters {
            cache.rebuild(&positions, &resting_100, 502 + u64::from(step));
        }
        t1.elapsed().as_micros() as f64 / f64::from(iters)
    };
    eprintln!("R8P-04 rebuild(P=10, R=100) after R=100_000 peak: {rebuild_after_peak_us:.2} us");
    #[cfg(not(debug_assertions))]
    {
        assert!(
            rebuild_after_peak_us < 25.0,
            "rebuild(P=10, R=100) after 100k peak took {rebuild_after_peak_us:.2} us (expected O(R) < 25 us)"
        );
    }
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue116_n9_01_on_mark_then_cancel_or_fill_last_order_rejects_wrong_mark_and_preserves_known() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let prop_zero = ProportionalFeeModel {
        max_rate_bps: 0,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let positions_100 = vec![perp_pos(1, 5, 100)];
        let positions_80 = vec![perp_pos(1, 5, 80)];
        let positions_filled = vec![perp_pos(1, 15, 80)];
        let ord_100 = make_resting(1, Side::Buy, 10, 95, 100, ft, &prop_zero);
        let ord_80 = make_resting(1, Side::Buy, 10, 95, 80, ft, &prop_zero);
        assert_eq!(ord_100.frag_loss_quanta, 0);
        assert_eq!(ord_80.frag_loss_quanta, 150);

        let cand_80 = perp_cand(1, Side::Buy, 1, 80, 80);

        // 1) remove_order at new mark after on_mark (no losses) must reject cleanly.
        let mut cache_rm =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_rm.rebuild(&positions_100, &[ord_100], 1);
        cache_rm.on_mark(InstrumentId(1), 80, 80).unwrap();
        assert!(matches!(
            cache_rm.remove_order(&ord_80),
            Err(RiskError::InvalidInput(_))
        ));
        // Apply-time record is accepted, clears staleness with 0 residual, and matches fresh.
        cache_rm.remove_order(&ord_100).unwrap();
        cache_rm.ack_state_version(3);
        let mut fresh_empty =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_empty.rebuild(&positions_80, &[], 3);
        let expected_empty = fresh_empty
            .evaluate_candidate_versioned(47, &positions_80, &[], 3, &cand_80, &prop_zero, None)
            .unwrap();
        assert_eq!(expected_empty, (false, 47, 48));
        assert_eq!(
            cache_rm
                .evaluate_candidate_versioned(47, &positions_80, &[], 3, &cand_80, &prop_zero, None)
                .unwrap(),
            expected_empty
        );
        assert_eq!(
            cache_rm.evaluate_cached(47, &cand_80, &prop_zero).unwrap(),
            expected_empty
        );

        // 2) on_fill at new mark after on_mark (no losses) must reject cleanly.
        let mut cache_fill =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_fill.rebuild(&positions_100, &[ord_100], 1);
        cache_fill.on_mark(InstrumentId(1), 80, 80).unwrap();
        assert!(matches!(
            cache_fill.on_fill(&ord_80, None, 10),
            Err(RiskError::InvalidInput(_))
        ));
        cache_fill.on_fill(&ord_100, None, 10).unwrap();
        cache_fill.ack_state_version(3);
        let mut fresh_filled =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_filled.rebuild(&positions_filled, &[], 3);
        let expected_filled = fresh_filled
            .evaluate_candidate_versioned(
                127,
                &positions_filled,
                &[],
                3,
                &cand_80,
                &prop_zero,
                None,
            )
            .unwrap();
        assert_eq!(expected_filled, (false, 127, 128));
        assert_eq!(
            cache_fill
                .evaluate_candidate_versioned(
                    127,
                    &positions_filled,
                    &[],
                    3,
                    &cand_80,
                    &prop_zero,
                    None
                )
                .unwrap(),
            expected_filled
        );

        // 3) on_mark after on_mark_with_losses preserves Known synced mark (90) rather than
        // overwriting to Unknown or accepting mark-80 or mark-100 records.
        let ord_90 = make_resting(1, Side::Buy, 10, 95, 90, ft, &prop_zero);
        let mut cache_known =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_known.rebuild(&positions_100, &[ord_100], 1);
        cache_known
            .on_mark_with_losses(
                InstrumentId(1),
                90,
                90,
                ord_90.frag_loss_quanta,
                ord_90.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache_known.on_mark(InstrumentId(1), 80, 80).unwrap();
        assert!(matches!(
            cache_known.remove_order(&ord_80),
            Err(RiskError::InvalidInput(_))
        ));
        assert!(matches!(
            cache_known.remove_order(&ord_100),
            Err(RiskError::InvalidInput(_))
        ));
        cache_known.remove_order(&ord_90).unwrap();
        assert_eq!(
            cache_known
                .evaluate_cached(47, &cand_80, &prop_zero)
                .unwrap(),
            expected_empty
        );
    }
}

#[test]
fn issue116_n9_02_position_only_slice_patch_keeps_line_clean_and_rejects_stale_record() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let pos_100 = vec![perp_pos(1, 5, 100)];
        let pos_80 = vec![perp_pos(1, 5, 80)];
        let sell_100 = make_resting(1, Side::Sell, 10, 95, 100, ft, &ZeroFeeModel);
        let buy_100 = make_resting(1, Side::Buy, 1, 70, 100, ft, &ZeroFeeModel);
        assert_eq!(sell_100.frag_loss_quanta, 50);
        let resting = vec![sell_100, buy_100];

        let stale_sell_120 = make_resting(1, Side::Sell, 10, 95, 120, ft, &ZeroFeeModel);
        assert_eq!(stale_sell_120.frag_loss_quanta, 250);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&pos_100, &resting, 1);

        // Clean-line control: stale mark-120 record must be rejected.
        assert!(matches!(
            cache.remove_order(&stale_sell_120),
            Err(RiskError::InvalidInput(_))
        ));

        // Position-only slice patch (version 2: positions re-marked to 80, resting slice unchanged).
        let cand_80 = perp_cand(1, Side::Buy, 1, 80, 80);
        let mut fresh_v2 =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_v2.rebuild(&pos_80, &resting, 2);
        let got_v2 = cache
            .evaluate_candidate_versioned(55, &pos_80, &resting, 2, &cand_80, &ZeroFeeModel, None)
            .unwrap();
        let exp_v2 = fresh_v2
            .evaluate_candidate_versioned(55, &pos_80, &resting, 2, &cand_80, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(got_v2, exp_v2);
        assert_eq!(cache.stats().builds, 1);

        // After the position-only patch, the line remains Clean (exact-only): stale mark-120
        // record is STILL rejected cleanly, and removing the exact stored sell_100 succeeds.
        assert!(matches!(
            cache.remove_order(&stale_sell_120),
            Err(RiskError::InvalidInput(_))
        ));
        cache.ack_state_version(3);
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    55,
                    &pos_80,
                    &resting,
                    3,
                    &cand_80,
                    &ZeroFeeModel,
                    None
                )
                .unwrap(),
            (false, 55, 106)
        );

        cache.remove_order(&sell_100).unwrap();
        let mut fresh_after_rm =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_after_rm.rebuild(&pos_80, &[buy_100], 3);
        let expected_after_rm = fresh_after_rm
            .evaluate_cached(55, &cand_80, &ZeroFeeModel)
            .unwrap();
        assert_eq!(expected_after_rm, (false, 55, 56));
        assert_eq!(
            cache.evaluate_cached(55, &cand_80, &ZeroFeeModel).unwrap(),
            expected_after_rm
        );
    }
}

#[test]
fn issue132_n9_03_on_position_entry_mark_move_stales_orders_and_rejects_spec_mutation() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let pos_100 = perp_pos(1, 5, 100);
        let pos_80 = perp_pos(1, 5, 80);
        let ord_100 = make_resting(1, Side::Buy, 10, 95, 100, ft, &ZeroFeeModel);
        let ord_80 = make_resting(1, Side::Buy, 10, 95, 80, ft, &ZeroFeeModel);
        assert_eq!(ord_100.frag_loss_quanta, 0);
        assert_eq!(ord_80.frag_loss_quanta, 150);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[pos_100], &[ord_100], 1);
        let epoch_before = cache.marks_epoch();

        // Moving mark via on_position_entry with resting orders sets orders_stale = true & bumps marks_epoch.
        cache.on_position_entry(&pos_80).unwrap();
        assert_eq!(cache.marks_epoch(), epoch_before.wrapping_add(1));

        let cand_80 = perp_cand(1, Side::Buy, 1, 80, 80);
        assert_eq!(
            cache
                .evaluate_cached(277, &cand_80, &ZeroFeeModel)
                .unwrap_err(),
            RejectReason::InvalidState
        );

        // Versioned evaluation cannot use stale sums; it falls back to rebuild and matches fresh.
        cache.ack_state_version(2);
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[pos_80], &[ord_80], 2);
        let expected = fresh
            .evaluate_candidate_versioned(
                277,
                &[pos_80],
                &[ord_80],
                2,
                &cand_80,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(expected, (false, 277, 278));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    277,
                    &[pos_80],
                    &[ord_80],
                    2,
                    &cand_80,
                    &ZeroFeeModel,
                    None
                )
                .unwrap(),
            expected
        );

        // Contract-term mutations while resting orders exist must be rejected before mutating state.
        let mut bad_specs = [pos_80; 5];
        bad_specs[0].kind = InstrumentKind::Option;
        bad_specs[1].lot_size = 2;
        bad_specs[2].contract_num = 3;
        bad_specs[3].contract_den = 2;
        bad_specs[4].tick_size = 5;
        for bad in &bad_specs {
            assert!(matches!(
                cache.on_position_entry(bad),
                Err(RiskError::InvalidInput(_))
            ));
        }
        assert_eq!(
            cache.evaluate_cached(277, &cand_80, &ZeroFeeModel).unwrap(),
            expected
        );

        // Without resting orders, on_position_entry mark move does NOT set orders_stale.
        let mut empty_rest =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        empty_rest.rebuild(&[pos_100], &[], 1);
        empty_rest.on_position_entry(&pos_80).unwrap();
        assert_eq!(
            empty_rest
                .evaluate_cached(277, &cand_80, &ZeroFeeModel)
                .unwrap(),
            (true, 277, 48)
        );
    }
}

#[test]
fn issue133_n9_05_known_dirty_line_accepts_exact_off_mark_apply_for_remove_and_on_fill() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let pos_100 = perp_pos(1, 5, 100);
        let sell_101_at_100 = make_resting(1, Side::Sell, 1, 101, 100, ft, &ZeroFeeModel);
        let sell_101_at_90 = make_resting(1, Side::Sell, 1, 101, 90, ft, &ZeroFeeModel);
        let buy_off_mark_100 = make_resting(1, Side::Buy, 3, 103, 100, ft, &ZeroFeeModel);
        assert_eq!(buy_off_mark_100.frag_loss_quanta, 9);

        // 1) Exact N9-05 repro: apply off-mark record on Known dirty line, then remove_order and on_fill.
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[pos_100], &[sell_101_at_100], 1);
        cache
            .on_mark_with_losses(
                InstrumentId(1),
                90,
                90,
                sell_101_at_90.frag_loss_quanta,
                sell_101_at_90.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache.apply_order(&buy_off_mark_100).unwrap();
        cache.remove_order(&buy_off_mark_100).unwrap();

        cache.apply_order(&buy_off_mark_100).unwrap();
        cache.on_fill(&buy_off_mark_100, None, 3).unwrap();

        // Now remove the pre-on_mark_with_losses Sell using its Known mark-90 record.
        cache.remove_order(&sell_101_at_90).unwrap();
        let cand_90 = perp_cand(1, Side::Buy, 1, 90, 90);
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[perp_pos(1, 8, 90)], &[], 1);
        assert_eq!(
            cache
                .evaluate_cached(1_000, &cand_90, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(1_000, &cand_90, &ZeroFeeModel)
                .unwrap()
        );

        // 2) Combined N8-01 + N9-05 with colliding shape:
        // old_ord (mark 100, sync_epoch 0) before on_mark_with_losses(90), plus new_ord (mark 100,
        // sync_epoch 1) applied after on_mark_with_losses(90).
        let old_buy_100 = make_resting(1, Side::Buy, 1, 97, 100, ft, &ZeroFeeModel);
        let old_buy_90 = make_resting(1, Side::Buy, 1, 97, 90, ft, &ZeroFeeModel);
        let mut cache2 =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache2.rebuild(&[pos_100], &[old_buy_100], 1);
        cache2
            .on_mark_with_losses(
                InstrumentId(1),
                90,
                90,
                old_buy_90.frag_loss_quanta,
                old_buy_90.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache2.apply_order(&old_buy_100).unwrap();

        // Removing the post-mark applied record succeeds once, and a second attempt at stale
        // mark 100 must be rejected (leaving the pre-mark copy removable only at Known mark 90).
        cache2.remove_order(&old_buy_100).unwrap();
        assert!(matches!(
            cache2.remove_order(&old_buy_100),
            Err(RiskError::InvalidInput(_))
        ));
        cache2.remove_order(&old_buy_90).unwrap();
        assert_eq!(
            cache2
                .evaluate_cached(1_000, &cand_90, &ZeroFeeModel)
                .unwrap(),
            (true, 1_000, 54)
        );
    }
}

#[test]
fn issue135_n9_03_positionless_lexicographic_max_mark_c1_and_randomized_parity() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    // Exact C1 scenario from #135:
    let a = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
    let b = make_resting(3, Side::Buy, 1, 78, 80, ft, &ZeroFeeModel);
    let cand = perp_cand(1, Side::Buy, 3, 83, 100);
    let collateral = 904_i128;

    let mut fresh_ab = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_ab.rebuild(&[], &[a, b], 1);
    let mut fresh_ba = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_ba.rebuild(&[], &[b, a], 1);
    let res_ab = fresh_ab
        .evaluate_candidate(collateral, &[], &[a, b], &cand, &ZeroFeeModel, None)
        .unwrap();
    let res_ba = fresh_ba
        .evaluate_candidate(collateral, &[], &[b, a], &cand, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(res_ab, (true, 904, 50));
    assert_eq!(res_ab, res_ba);

    // Warm history: apply(A), apply(B), remove(A) must equal fresh([B]).
    let mut warm = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    warm.rebuild(&[], &[], 1);
    warm.apply_order(&a).unwrap();
    warm.apply_order(&b).unwrap();
    warm.remove_order(&a).unwrap();
    let mut fresh_b = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_b.rebuild(&[], &[b], 1);
    let expected_b = fresh_b
        .evaluate_cached(collateral, &cand, &ZeroFeeModel)
        .unwrap();
    assert_eq!(expected_b, (true, 904, 38));
    assert_eq!(
        warm.evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap(),
        expected_b
    );

    // Partial on_fill moving max up (80 -> 120) or down (80 -> 70) on non-Spot opens a position
    // with unknown host mark (`pos_mark_unknown`), so `evaluate_cached` fails closed until
    // `on_position_entry` supplies the host PositionEntry, after which it matches `truth_fill`.
    let b_2lot = make_resting(3, Side::Buy, 2, 78, 80, ft, &ZeroFeeModel);
    let c_120 = make_resting(3, Side::Buy, 1, 78, 120, ft, &ZeroFeeModel);
    let c_70 = make_resting(3, Side::Buy, 1, 78, 70, ft, &ZeroFeeModel);
    let mut fill_cache =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fill_cache.rebuild(&[], &[b_2lot], 1);
    fill_cache.on_fill(&b_2lot, Some(&c_120), 1).unwrap();
    assert_eq!(
        fill_cache.evaluate_cached(collateral, &cand, &ZeroFeeModel),
        Err(RejectReason::InvalidState)
    );
    fill_cache.on_position_entry(&perp_pos(3, 1, 120)).unwrap();
    fill_cache
        .on_mark_with_losses(
            InstrumentId(3),
            120,
            120,
            c_120.frag_loss_quanta,
            c_120.raw_loss_quanta.max(0),
        )
        .unwrap();
    let mut truth_fill =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth_fill.rebuild(&[perp_pos(3, 1, 120)], &[c_120], 1);
    assert_eq!(
        fill_cache
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap(),
        truth_fill
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap()
    );
    let mut fill_cache_down =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fill_cache_down.rebuild(&[], &[b_2lot], 1);
    fill_cache_down.on_fill(&b_2lot, Some(&c_70), 1).unwrap();
    assert_eq!(
        fill_cache_down.evaluate_cached(collateral, &cand, &ZeroFeeModel),
        Err(RejectReason::InvalidState)
    );
    fill_cache_down
        .on_position_entry(&perp_pos(3, 1, 80))
        .unwrap();
    let mut truth_down =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth_down.rebuild(&[perp_pos(3, 1, 80)], &[c_70], 1);
    assert_eq!(
        fill_cache_down
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap(),
        truth_down
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap()
    );
    let spot_a = RestingOrderExposure {
        instrument_id: InstrumentId(4),
        kind: InstrumentKind::Spot,
        side: Side::Sell,
        qty_lots: 2,
        limit_price_ticks: 90,
        mark_price_ticks: 80,
        index_price_ticks: 80,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };
    let spot_120 = RestingOrderExposure {
        mark_price_ticks: 120,
        index_price_ticks: 120,
        ..spot_a
    };
    let mut spot_cache =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    spot_cache.rebuild(&[], &[spot_a], 1);
    spot_cache.on_fill(&spot_a, Some(&spot_120), 1).unwrap();
    let mut spot_truth =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    spot_truth.rebuild(&[], &[spot_120], 1);
    let cand_spot = NewOrderInput {
        instrument_id: InstrumentId(4),
        kind: InstrumentKind::Spot,
        side: Side::Sell,
        qty_lots: 1,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 120,
        index_price_ticks: 120,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    assert_eq!(
        spot_cache
            .evaluate_cached(collateral, &cand_spot, &ZeroFeeModel)
            .unwrap(),
        spot_truth
            .evaluate_cached(collateral, &cand_spot, &ZeroFeeModel)
            .unwrap()
    );

    // Critical guard: on a dirty Known line (pos_count == 0 after on_mark_with_losses),
    // pre-mark orders must be uniform (mixed marks are rejected per #135), and removing an
    // order must NOT overwrite line.mark_price_ticks from old resting_heads nodes.
    let mut dirty_posless =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    let p_a = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
    let p_b = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
    let p_b_at_60 = make_resting(3, Side::Buy, 1, 78, 60, ft, &ZeroFeeModel);
    dirty_posless.rebuild(&[], &[p_a, p_b], 1);
    dirty_posless
        .on_mark_with_losses(
            InstrumentId(3),
            60,
            60,
            p_b_at_60.frag_loss_quanta * 2,
            p_b_at_60.raw_loss_quanta.max(0) * 2,
        )
        .unwrap();
    dirty_posless.remove_order(&p_b_at_60).unwrap();
    let mut truth_dirty =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth_dirty.rebuild(&[], &[p_b_at_60], 1);
    assert_eq!(
        dirty_posless
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap(),
        truth_dirty
            .evaluate_cached(collateral, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // Randomized permutation & mutation parity across 200 seeds (position-less lines).
    let mut rng = 0x5EED_1350_CAFE_BABE_u64;
    let mut next_u64 = || {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    for _seed in 0..200_u32 {
        let mut live: Vec<RestingOrderExposure> = Vec::new();
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], &[], 1);

        for _step in 0..20_u32 {
            let inst = 1 + (next_u64() % 3);
            let side = if (next_u64() & 1) == 0 {
                Side::Buy
            } else {
                Side::Sell
            };
            let mark = 70 + u128::from(next_u64() % 60);
            let limit = 70 + u128::from(next_u64() % 60);
            if live.is_empty() || (next_u64() % 3) != 0 {
                let ord = make_resting(inst, side, 1, limit, mark, ft, &ZeroFeeModel);
                cache.apply_order(&ord).unwrap();
                live.push(ord);
            } else {
                let idx = (next_u64() as usize) % live.len();
                let ord = live.swap_remove(idx);
                cache.remove_order(&ord).unwrap();
            }

            let cand_inst = 1 + (next_u64() % 3);
            let cand_mark = 70 + u128::from(next_u64() % 60);
            let cand_q = perp_cand(cand_inst, Side::Buy, 1, cand_mark, cand_mark);

            let mut rev_live = live.clone();
            rev_live.reverse();
            let mut f_fwd =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            f_fwd.rebuild(&[], &live, 1);
            let mut f_rev =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            f_rev.rebuild(&[], &rev_live, 1);

            let r_warm = cache
                .evaluate_cached(5_000, &cand_q, &ZeroFeeModel)
                .unwrap();
            let r_fwd = f_fwd
                .evaluate_cached(5_000, &cand_q, &ZeroFeeModel)
                .unwrap();
            let r_rev = f_rev
                .evaluate_cached(5_000, &cand_q, &ZeroFeeModel)
                .unwrap();
            assert_eq!(r_fwd, r_rev);
            assert_eq!(r_warm, r_fwd);
        }
    }
}

#[test]
fn issue128_r9p_01_mass_cancel_live_node_clear_is_us_scale() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let positions: Vec<PositionEntry> = (0..10_u64).map(|i| perp_pos(i, 5, 100)).collect();
    let r_peak = 100_000_usize;
    let resting_peak: Vec<RestingOrderExposure> = (0..r_peak)
        .map(|k| {
            make_resting(
                (k % 10) as u64,
                Side::Buy,
                1,
                90 + (k / 10) as u128,
                100,
                ft,
                &ZeroFeeModel,
            )
        })
        .collect();
    let resting_100 = &resting_peak[..100];

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting_peak, 1);
    for ord in &resting_peak[100..] {
        cache.remove_order(ord).unwrap();
    }

    // Measure the FIRST rebuild(P=10, R=100) right after mass-cancelling 99,900 orders.
    let first_rebuild_us = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t0 = Instant::now();
        cache.rebuild(&positions, resting_100, 2);
        t0.elapsed().as_micros()
    };
    eprintln!(
        "R9P-01 first rebuild(P=10, R=100) after 100k->100 mass cancel: {first_rebuild_us} us"
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            first_rebuild_us < 200,
            "first rebuild after mass cancel took {first_rebuild_us} us (expected < 200 us)"
        );
    }

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh.rebuild(&positions, resting_100, 2);
    let cand = perp_cand(0, Side::Buy, 1, 105, 105);
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue135_r10_01_and_n10_02_positionless_dirty_mixed_rejection_and_fill_position_mark() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    // 1) Exact R10-01 `d1` regression: mixed stored marks on position-less line must reject
    // `on_mark_with_losses` without mutating the line, and warm == fresh == Ok((true, 904, 50)).
    let a = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
    let b = make_resting(3, Side::Buy, 1, 78, 80, ft, &ZeroFeeModel);
    let cand = perp_cand(1, Side::Buy, 3, 83, 100);
    let collateral = 904_i128;

    let mut warm = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    warm.rebuild(&[], &[a, b], 1);
    assert!(matches!(
        warm.on_mark_with_losses(InstrumentId(3), 90, 90, 0, 0),
        Err(RiskError::InvalidInput(_))
    ));
    warm.ack_state_version(2);

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh.rebuild(&[], &[a, b], 2);
    let expected = fresh
        .evaluate_candidate_versioned(collateral, &[], &[a, b], 2, &cand, &ZeroFeeModel, None)
        .unwrap();
    let got = warm
        .evaluate_candidate_versioned(collateral, &[], &[a, b], 2, &cand, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(expected, (true, 904, 50));
    assert_eq!(got, expected);

    // 2) Dirty position-less line rejects off-mark apply_order and on_fill replacement, while
    // keeping uniform orders working cleanly (and positioned lines continue accepting off-mark).
    let uni_100 = make_resting(3, Side::Buy, 2, 78, 100, ft, &ZeroFeeModel);
    let uni_90 = make_resting(3, Side::Buy, 2, 78, 90, ft, &ZeroFeeModel);
    let off_130 = make_resting(3, Side::Buy, 1, 78, 130, ft, &ZeroFeeModel);
    let rem_90 = make_resting(3, Side::Buy, 1, 78, 90, ft, &ZeroFeeModel);
    let mut dirty_posless =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    dirty_posless.rebuild(&[], &[uni_100], 1);
    dirty_posless
        .on_mark_with_losses(
            InstrumentId(3),
            90,
            90,
            uni_90.frag_loss_quanta,
            uni_90.raw_loss_quanta.max(0),
        )
        .unwrap();
    assert!(matches!(
        dirty_posless.apply_order(&off_130),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        dirty_posless.on_fill(&uni_90, Some(&off_130), 1),
        Err(RiskError::InvalidInput(_))
    ));
    // Uniform at synced mark 90 works:
    dirty_posless.apply_order(&rem_90).unwrap();
    dirty_posless.remove_order(&rem_90).unwrap();

    // 3) N10-02 (in #135): on_fill opening a non-Spot position (q_lots != 0 while pos_count == 0)
    // keeps the line mark at the fill/position mark rather than re-marking from remaining records.
    for ft_cfg in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let b5_130 = make_resting(3, Side::Buy, 5, 125, 130, ft_cfg, &ZeroFeeModel);
        let b10_100 = make_resting(3, Side::Buy, 10, 95, 100, ft_cfg, &ZeroFeeModel);
        let mut c1 =
            IncrementalAccountCache::new(AccountId(1), sem, ft_cfg, tiers.clone()).unwrap();
        c1.rebuild(&[], &[b5_130, b10_100], 1);
        c1.on_fill(&b5_130, None, 5).unwrap();
        c1.ack_state_version(2);

        let host_pos = [perp_pos(3, 5, 130)];
        let host_rest = [b10_100];
        let mut f1 =
            IncrementalAccountCache::new(AccountId(1), sem, ft_cfg, tiers.clone()).unwrap();
        f1.rebuild(&host_pos, &host_rest, 2);
        let cand_2 = perp_cand(2, Side::Buy, 1, 100, 100);
        let exp1 = f1
            .evaluate_candidate_versioned(
                204,
                &host_pos,
                &host_rest,
                2,
                &cand_2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(exp1, (false, 204, 205));
        assert_eq!(
            c1.evaluate_cached(204, &cand_2, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
        let mut c1_entry = c1.clone();
        c1_entry.on_position_entry(&host_pos[0]).unwrap();
        assert_eq!(
            c1_entry
                .evaluate_cached(204, &cand_2, &ZeroFeeModel)
                .unwrap(),
            exp1
        );
        assert_eq!(
            c1.evaluate_candidate_versioned(
                204,
                &host_pos,
                &host_rest,
                2,
                &cand_2,
                &ZeroFeeModel,
                None,
            )
            .unwrap(),
            exp1
        );
        assert_eq!(
            c1.evaluate_cached(204, &cand_2, &ZeroFeeModel).unwrap(),
            exp1
        );
    }

    let s10_100 = make_resting(
        3,
        Side::Sell,
        10,
        105,
        100,
        FeeTreatment::Adr0014,
        &ZeroFeeModel,
    );
    let s4_100 = make_resting(
        3,
        Side::Sell,
        4,
        105,
        100,
        FeeTreatment::Adr0014,
        &ZeroFeeModel,
    );
    let s1_150 = make_resting(
        3,
        Side::Sell,
        1,
        155,
        150,
        FeeTreatment::Adr0014,
        &ZeroFeeModel,
    );
    let mut c2 = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    c2.rebuild(&[], &[s10_100], 1);
    c2.on_fill(&s10_100, Some(&s4_100), 6).unwrap();
    c2.apply_order(&s1_150).unwrap();
    c2.ack_state_version(2);
    let host_pos2 = [perp_pos(3, -6, 100)];
    let host_rest2 = [s4_100, s1_150];
    let mut f2 = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::AllOrdersFilled,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    f2.rebuild(&host_pos2, &host_rest2, 2);
    let cand_2 = perp_cand(2, Side::Buy, 1, 100, 100);
    let exp2 = f2
        .evaluate_candidate_versioned(44, &host_pos2, &host_rest2, 2, &cand_2, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(exp2, (false, 44, 45));
    assert_eq!(
        c2.evaluate_cached(44, &cand_2, &ZeroFeeModel),
        Err(RejectReason::InvalidState)
    );
    assert_eq!(
        c2.evaluate_candidate_versioned(
            44,
            &host_pos2,
            &host_rest2,
            2,
            &cand_2,
            &ZeroFeeModel,
            None,
        )
        .unwrap(),
        exp2
    );
}

#[test]
fn issue145_r11_03_remove_position_on_synced_line_with_offmark_record() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let b10_100 = make_resting(1, Side::Buy, 10, 95, 100, ft, &ZeroFeeModel);
        let b10_90 = make_resting(1, Side::Buy, 10, 95, 90, ft, &ZeroFeeModel);
        let b5_130 = make_resting(1, Side::Buy, 5, 125, 130, ft, &ZeroFeeModel);
        let pos_100 = perp_pos(1, 5, 100);
        let cand_2 = perp_cand(2, Side::Buy, 1, 100, 100);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[pos_100], &[b10_100], 1);
        cache
            .on_mark_with_losses(
                InstrumentId(1),
                90,
                90,
                b10_90.frag_loss_quanta,
                b10_90.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache.apply_order(&b5_130).unwrap();
        cache.ack_state_version(3);

        let mut fresh_pos =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh_pos.rebuild(&[perp_pos(1, 5, 90)], &[b10_90, b5_130], 3);
        let exp_pos = fresh_pos
            .evaluate_candidate_versioned(
                239,
                &[perp_pos(1, 5, 90)],
                &[b10_90, b5_130],
                3,
                &cand_2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(exp_pos, (false, 239, 240));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    239,
                    &[perp_pos(1, 5, 90)],
                    &[b10_90, b5_130],
                    3,
                    &cand_2,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
            exp_pos
        );

        // remove_position turns the dirty Known line into a dirty position-less line with mixed/
        // off-mark records -> must fail closed on evaluate_cached and rebuild on versioned path.
        cache.remove_position(InstrumentId(1)).unwrap();
        cache.ack_state_version(4);
        assert_eq!(
            cache.evaluate_cached(254, &cand_2, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );

        let host_rest = [b10_90, b5_130];
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &host_rest, 4);
        let exp = fresh
            .evaluate_candidate_versioned(254, &[], &host_rest, 4, &cand_2, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(exp, (false, 254, 255));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(254, &[], &host_rest, 4, &cand_2, &ZeroFeeModel, None)
                .unwrap(),
            exp
        );
        assert_eq!(
            cache.evaluate_cached(254, &cand_2, &ZeroFeeModel).unwrap(),
            exp
        );
    }
}

#[test]
fn issue145_r11_01_d1_remove_position_dirty_line_offmark_and_variants() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();

    // 1) Exact D1 scenario across WorstCase and AllOrdersFilled.
    for (sem, ft, collateral, expected) in [
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::RestingFeesIncluded,
            53_i128,
            (false, 53_i128, 56_i128),
        ),
        (
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            53_i128,
            (false, 53_i128, 56_i128),
        ),
        (
            FillSubsetSemantics::AllOrdersFilled,
            FeeTreatment::Adr0014,
            53_i128,
            (true, 53_i128, -99_i128),
        ),
    ] {
        let a_100 = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
        let b_130 = make_resting(3, Side::Buy, 1, 78, 130, ft, &ZeroFeeModel);
        let pos_100 = perp_pos(3, 5, 100);
        let cand = perp_cand(1, Side::Buy, 3, 83, 100);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[pos_100], &[a_100], 1);
        cache
            .on_mark_with_losses(
                InstrumentId(3),
                100,
                100,
                a_100.frag_loss_quanta,
                a_100.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache.ack_state_version(2);
        cache.apply_order(&b_130).unwrap();
        cache.on_position(InstrumentId(3), 0).unwrap();
        cache.remove_position(InstrumentId(3)).unwrap();
        cache.ack_state_version(3);

        assert_eq!(
            cache.evaluate_cached(collateral, &cand, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &[a_100, b_130], 3);
        let exp = fresh
            .evaluate_candidate_versioned(
                collateral,
                &[],
                &[a_100, b_130],
                3,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(exp, expected);
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    collateral,
                    &[],
                    &[a_100, b_130],
                    3,
                    &cand,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
            exp
        );
    }

    // 2) Single off-mark surviving order on dirty line after remove_position (top_count == total == 1,
    // but top_pair != synced line mark) must also fail closed and rebuild cleanly.
    {
        let ft = FeeTreatment::RestingFeesIncluded;
        let a_100 = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
        let b_130 = make_resting(3, Side::Buy, 1, 78, 130, ft, &ZeroFeeModel);
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(&[perp_pos(3, 5, 100)], &[a_100], 1);
        cache
            .on_mark_with_losses(
                InstrumentId(3),
                100,
                100,
                a_100.frag_loss_quanta,
                a_100.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache.apply_order(&b_130).unwrap();
        cache.remove_order(&a_100).unwrap();
        cache.remove_position(InstrumentId(3)).unwrap();
        cache.ack_state_version(2);
        let cand = perp_cand(1, Side::Buy, 3, 83, 100);
        assert_eq!(
            cache.evaluate_cached(53, &cand, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
        let mut fresh = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers.clone(),
        )
        .unwrap();
        fresh.rebuild(&[], &[b_130], 2);
        assert_eq!(
            cache
                .evaluate_candidate_versioned(53, &[], &[b_130], 2, &cand, &ZeroFeeModel, None)
                .unwrap(),
            fresh
                .evaluate_candidate_versioned(53, &[], &[b_130], 2, &cand, &ZeroFeeModel, None)
                .unwrap()
        );
    }

    // 3) on_fill (q_lots != 0 -> 0 on pos_count == 0) and on_position(inst, 0) (pos_count == 0)
    // transitions cleanly sync to max resting mark on clean lines and fail closed on dirty lines.
    {
        let ft = FeeTreatment::RestingFeesIncluded;
        let sell_100 = make_resting(3, Side::Sell, 1, 105, 100, ft, &ZeroFeeModel);
        let buy_100 = make_resting(3, Side::Buy, 1, 95, 100, ft, &ZeroFeeModel);
        let hold_130 = make_resting(3, Side::Buy, 1, 80, 130, ft, &ZeroFeeModel);
        let mut cache = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers.clone(),
        )
        .unwrap();
        cache.rebuild(&[], &[sell_100, buy_100, hold_130], 1);
        cache.on_fill(&sell_100, None, 1).unwrap();
        assert_eq!(
            cache.evaluate_cached(500, &perp_cand(1, Side::Buy, 1, 100, 100), &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
        cache.on_fill(&buy_100, None, 1).unwrap();
        let mut fresh = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers.clone(),
        )
        .unwrap();
        fresh.rebuild(&[], &[hold_130], 1);
        let cand = perp_cand(3, Side::Buy, 1, 100, 130);
        assert_eq!(
            cache.evaluate_cached(500, &cand, &ZeroFeeModel).unwrap(),
            fresh.evaluate_cached(500, &cand, &ZeroFeeModel).unwrap()
        );

        // on_position(3, 0) variant on pos_count == 0 (after fill opened q_lots != 0 + sync).
        let mut c_onpos = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers.clone(),
        )
        .unwrap();
        c_onpos.rebuild(&[], &[sell_100, hold_130], 1);
        c_onpos.on_fill(&sell_100, None, 1).unwrap();
        c_onpos.on_position(InstrumentId(3), 0).unwrap();
        let mut f_onpos = IncrementalAccountCache::new(
            AccountId(1),
            FillSubsetSemantics::WorstCaseFillSubset,
            ft,
            tiers,
        )
        .unwrap();
        f_onpos.rebuild(&[], &[hold_130], 1);
        assert_eq!(
            c_onpos.evaluate_cached(500, &cand, &ZeroFeeModel).unwrap(),
            f_onpos.evaluate_cached(500, &cand, &ZeroFeeModel).unwrap()
        );
    }
}

#[test]
fn issue146_r11_02_n11_01_q_lots_crossing_flat_and_remove_position_stay_o1() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;
    let k = 10_000_usize;

    let mut orders: Vec<RestingOrderExposure> = (0..k)
        .map(|i| make_resting(0, Side::Buy, 1, 80, 100 + (i as u128), ft, &ZeroFeeModel))
        .collect();
    let work_sell = make_resting(0, Side::Sell, 1, 110, 95, ft, &ZeroFeeModel);
    let work_buy = make_resting(0, Side::Buy, 1, 90, 95, ft, &ZeroFeeModel);
    orders.push(work_sell);
    orders.push(work_buy);

    // 1) F1: fill through flat (pos_count == 0, q_lots: 0 -> -1 -> 0) stays O(1).
    let mut cache_f1 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_f1.reserve_resting_capacity(k + 8);
    cache_f1.rebuild(&[], &orders, 1);

    let iters = 200_usize;
    let f1_ns = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t_f1 = Instant::now();
        for _ in 0..iters {
            cache_f1.on_fill(&work_sell, None, 1).unwrap();
            cache_f1.on_fill(&work_buy, None, 1).unwrap();
            cache_f1.apply_order(&work_sell).unwrap();
            cache_f1.apply_order(&work_buy).unwrap();
        }
        t_f1.elapsed().as_nanos() as f64 / (iters as f64)
    };

    // 2) T1: on_position_entry + remove_position at K=10k distinct marks stays O(1).
    let pos_top = perp_pos(0, 5, 100 + (k as u128) - 1);
    let mut cache_t1 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_t1.reserve_resting_capacity(k + 4);
    cache_t1.rebuild(&[], &orders[..k], 1);

    let t1_ns = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t_t1 = Instant::now();
        for _ in 0..iters {
            cache_t1.on_position_entry(&pos_top).unwrap();
            cache_t1.remove_position(InstrumentId(0)).unwrap();
        }
        t_t1.elapsed().as_nanos() as f64 / (iters as f64)
    };

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh.rebuild(&[], &orders[..k], 1);
    let cand = perp_cand(0, Side::Buy, 1, 100, 100 + (k as u128) - 1);
    assert_eq!(
        cache_t1
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    eprintln!("R11-02/N11-01 K={k}: F1={f1_ns:.1} ns/cycle, T1={t1_ns:.1} ns/cycle");
    #[cfg(not(debug_assertions))]
    {
        assert!(
            f1_ns < 4_000.0,
            "F1 fill-through-flat at K={k} took {f1_ns:.1} ns (expected O(1) < 4000 ns)"
        );
        assert!(
            t1_ns < 2_500.0,
            "T1 on_position_entry+remove_position at K={k} took {t1_ns:.1} ns (expected O(1) < 2500 ns)"
        );
    }
}

#[test]
fn issue147_r11_04_spot_fill_heap_collapse_phantom_max() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let spot_130 = RestingOrderExposure {
        instrument_id: InstrumentId(5),
        kind: InstrumentKind::Spot,
        side: Side::Sell,
        qty_lots: 2,
        limit_price_ticks: 125,
        mark_price_ticks: 130,
        index_price_ticks: 130,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };
    let spot_120 = RestingOrderExposure {
        qty_lots: 1,
        limit_price_ticks: 95,
        mark_price_ticks: 120,
        index_price_ticks: 120,
        ..spot_130
    };
    let spot_rem_120 = RestingOrderExposure {
        qty_lots: 1,
        limit_price_ticks: 125,
        mark_price_ticks: 120,
        index_price_ticks: 120,
        ..spot_130
    };

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&[], &[spot_130, spot_120], 1);
    cache.on_fill(&spot_130, Some(&spot_rem_120), 1).unwrap();

    // All remaining records are uniform at 120: on_mark_with_losses(5, 120, 120, 0, 0) MUST succeed!
    cache
        .on_mark_with_losses(InstrumentId(5), 120, 120, 0, 0)
        .unwrap();
    cache.ack_state_version(2);

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh.rebuild(&[], &[spot_rem_120, spot_120], 2);
    fresh
        .on_mark_with_losses(InstrumentId(5), 120, 120, 0, 0)
        .unwrap();
    let cand = NewOrderInput {
        instrument_id: InstrumentId(5),
        kind: InstrumentKind::Spot,
        side: Side::Sell,
        qty_lots: 1,
        limit_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 120,
        index_price_ticks: 120,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };
    assert_eq!(
        cache.evaluate_cached(5_000, &cand, &ZeroFeeModel).unwrap(),
        fresh.evaluate_cached(5_000, &cand, &ZeroFeeModel).unwrap()
    );
}

#[test]
fn issue135_r11_01_and_r11_05_fill_opened_position_and_stale_mixed_mark_guard() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    // 1) R11-01 `new_r11_fill_opened_position_below_host_mark`:
    for ft in [FeeTreatment::Adr0014, FeeTreatment::RestingFeesIncluded] {
        let b10_100 = make_resting(1, Side::Buy, 10, 95, 100, ft, &ZeroFeeModel);
        let b1_100 = make_resting(1, Side::Buy, 1, 90, 100, ft, &ZeroFeeModel);
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], &[b10_100, b1_100], 1);
        cache.on_fill(&b10_100, None, 10).unwrap();
        cache.ack_state_version(3);

        let cand_2 = perp_cand(2, Side::Buy, 1, 100, 100);
        // Must fail closed on evaluate_cached until on_position_entry or rebuild!
        assert_eq!(
            cache.evaluate_cached(152, &cand_2, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );

        let host_pos = [perp_pos(1, 10, 130)];
        let host_rest = [b1_100];
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&host_pos, &host_rest, 3);
        let exp = fresh
            .evaluate_candidate_versioned(
                152,
                &host_pos,
                &host_rest,
                3,
                &cand_2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(exp, (false, 152, 153));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    152,
                    &host_pos,
                    &host_rest,
                    3,
                    &cand_2,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
            exp
        );
    }

    // 2) R11-01 `new_r11_fill_opened_position_keeps_max_record_mark` (both Buy and Sell):
    for (side, limit, pos_lots) in [
        (Side::Buy, 95_u128, 10_i64),
        (Side::Sell, 105_u128, -10_i64),
    ] {
        let ft = FeeTreatment::Adr0014;
        let stale_high = make_resting(1, side, 1, limit, 130, ft, &ZeroFeeModel);
        let filled_100 = make_resting(1, side, 10, limit, 100, ft, &ZeroFeeModel);
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], &[stale_high, filled_100], 1);
        cache.on_fill(&filled_100, None, 10).unwrap();
        cache.ack_state_version(2);
        let cand_2 = perp_cand(2, Side::Buy, 1, 100, 100);
        assert_eq!(
            cache.evaluate_cached(159, &cand_2, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );

        let host_pos = [perp_pos(1, pos_lots, 100)];
        let host_rest = [stale_high];
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&host_pos, &host_rest, 2);
        let exp = fresh
            .evaluate_candidate_versioned(
                159,
                &host_pos,
                &host_rest,
                2,
                &cand_2,
                &ZeroFeeModel,
                None,
            )
            .unwrap();
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    159,
                    &host_pos,
                    &host_rest,
                    2,
                    &cand_2,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
            exp
        );
    }

    // 3) R11-05 `new_r11_stale_line_bypasses_mixed_mark_rejection`:
    {
        let ft = FeeTreatment::RestingFeesIncluded;
        let a_100 = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
        let b_80 = make_resting(3, Side::Buy, 1, 78, 80, ft, &ZeroFeeModel);
        let cand = perp_cand(1, Side::Buy, 3, 83, 100);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], &[a_100], 1);
        cache.on_mark(InstrumentId(3), 80, 80).unwrap();
        cache.apply_order(&b_80).unwrap();
        assert!(matches!(
            cache.on_mark_with_losses(InstrumentId(3), 90, 90, 0, 0),
            Err(RiskError::InvalidInput(_))
        ));
        cache.ack_state_version(2);

        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
        fresh.rebuild(&[], &[a_100, b_80], 2);
        let exp = fresh
            .evaluate_candidate_versioned(904, &[], &[a_100, b_80], 2, &cand, &ZeroFeeModel, None)
            .unwrap();
        assert_eq!(exp, (true, 904, 50));
        assert_eq!(
            cache
                .evaluate_candidate_versioned(
                    904,
                    &[],
                    &[a_100, b_80],
                    2,
                    &cand,
                    &ZeroFeeModel,
                    None,
                )
                .unwrap(),
            exp
        );
    }
}

#[test]
fn issue138_n10_01_identical_records_single_node_across_2n_sync_epochs() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;
    let prop = default_prop_fee();

    let mut base_tick_ns = 0.0_f64;
    let mut base_overlay_ns = 0_u128;
    for n in [100_usize, 1_000_usize, 10_000_usize] {
        let pos = [perp_pos(0, 10, 100)];
        let ord = make_resting(0, Side::Buy, 1, 90, 100, ft, &prop);
        let resting = vec![ord; n];
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(n + 2);
        cache.rebuild(&pos, &resting, 1);

        let mut ver = 1_u64;
        for _ in 0..(2 * n) {
            ver += 1;
            cache
                .on_mark_with_losses(
                    InstrumentId(0),
                    100,
                    100,
                    ord.frag_loss_quanta * (n as i128),
                    ord.raw_loss_quanta.max(0) * (n as i128),
                )
                .unwrap();
            cache.ack_state_version(ver);
            cache.remove_order(&ord).unwrap();
            cache.apply_order(&ord).unwrap();
        }

        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t0 = Instant::now();
        let measure_iters = 200_usize;
        for _ in 0..measure_iters {
            ver += 1;
            cache
                .on_mark_with_losses(
                    InstrumentId(0),
                    100,
                    100,
                    ord.frag_loss_quanta * (n as i128),
                    ord.raw_loss_quanta.max(0) * (n as i128),
                )
                .unwrap();
            cache.ack_state_version(ver);
            cache.remove_order(&ord).unwrap();
            cache.apply_order(&ord).unwrap();
        }
        let per_tick_ns = t0.elapsed().as_nanos() as f64 / (measure_iters as f64);

        // First overlay miss on that line must also be O(1) (1 RestingNode with mult N)!
        // Take min of 5 fresh overlay misses (alternating mark 101/102) so single-tick preemption
        // cannot cause a spurious > 10_000 ns flake while proving O(1) miss cost.
        let cand_101 = perp_cand(0, Side::Buy, 1, 101, 101);
        let cand_102 = perp_cand(0, Side::Buy, 1, 102, 102);
        let mut got = None;
        let mut overlay_ns = u128::MAX;
        for step in 0..5_usize {
            let c = if step % 2 == 0 { &cand_101 } else { &cand_102 };
            let t_ov = Instant::now();
            let res = cache
                .evaluate_candidate_versioned(1_000_000, &pos, &resting, ver, c, &prop, None)
                .unwrap();
            overlay_ns = overlay_ns.min(t_ov.elapsed().as_nanos());
            if step == 0 {
                got = Some(res);
            }
        }
        #[cfg(not(debug_assertions))]
        drop(_perf_guard);

        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&pos, &resting, ver);
        let expected = fresh
            .evaluate_candidate_versioned(1_000_000, &pos, &resting, ver, &cand_101, &prop, None)
            .unwrap();
        assert_eq!(got.unwrap(), expected);

        eprintln!("N10-01 N={n}: tick={per_tick_ns:.1} ns, first_overlay_miss={overlay_ns} ns");
        if n == 100 {
            base_tick_ns = per_tick_ns;
            base_overlay_ns = overlay_ns;
        }
        #[cfg(not(debug_assertions))]
        {
            assert!(
                per_tick_ns < 25_000.0 && (n < 1_000 || per_tick_ns < base_tick_ns.max(1.0) * 6.0),
                "N10-01 tick at N={n} took {per_tick_ns:.1} ns (N=100 base={base_tick_ns:.1} ns, expected < 6x and < 25000 ns)"
            );
            assert!(
                overlay_ns < 25_000
                    && (n < 1_000 || overlay_ns < base_overlay_ns.max(1).saturating_mul(6)),
                "N10-01 overlay miss at N={n} took {overlay_ns} ns (N=100 base={base_overlay_ns} ns, expected < 6x and < 25000 ns)"
            );
        }
        let _ = (base_tick_ns, base_overlay_ns);
    }
}

#[test]
fn issue139_n10_02_positionless_max_heap_n1_n1b_n2_and_spot_mixed_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    // Fastest of 5 batches after one untimed call. The first `remove_order` after `rebuild` builds
    // the whole mark tree: timed, that single O(K) build was most of the N1 figure at K=10000.
    let fastest_batch_ns = |op: &mut dyn FnMut()| -> f64 {
        const BATCHES: usize = 5;
        const CALLS: usize = 100;
        op();
        let mut best_ns = f64::INFINITY;
        for _ in 0..BATCHES {
            let start = Instant::now();
            for _ in 0..CALLS {
                op();
            }
            best_ns = best_ns.min(start.elapsed().as_nanos() as f64 / (CALLS as f64));
        }
        best_ns
    };
    let measure = |check: &dyn Fn(bool, std::fmt::Arguments<'_>)| {
        let mut base_n1_ns = 0.0_f64;
        let mut base_n1b_ns = 0.0_f64;
        let mut base_n2_ns = 0.0_f64;
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        for k in [100_usize, 1_000_usize, 10_000_usize] {
            // N1: K buys at marks 100..100+K-1, remove+apply of the unique max-mark order.
            let orders: Vec<RestingOrderExposure> = (0..k)
                .map(|i| make_resting(0, Side::Buy, 1, 90, 100 + (i as u128), ft, &ZeroFeeModel))
                .collect();
            let top_ord = *orders.last().unwrap();
            let mut c_n1 =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            c_n1.rebuild(&[], &orders, 1);

            let n1_ns = fastest_batch_ns(&mut || {
                c_n1.remove_order(&top_ord).unwrap();
                c_n1.apply_order(&top_ord).unwrap();
            });

            // Remove top two orders -> must drop max mark down to 100+K-3, matching fresh rebuild.
            c_n1.remove_order(&top_ord).unwrap();
            c_n1.remove_order(&orders[k - 2]).unwrap();
            let mut fresh_n1 =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh_n1.rebuild(&[], &orders[..(k - 2)], 1);
            let cand = perp_cand(
                0,
                Side::Buy,
                1,
                100 + (k as u128) - 3,
                100 + (k as u128) - 3,
            );
            assert_eq!(
                c_n1.evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                    .unwrap(),
                fresh_n1
                    .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                    .unwrap()
            );

            // N1b: K buys at mark 100, one quote placed at mark 101 and cancelled per tick.
            let base_100 = make_resting(0, Side::Buy, 1, 90, 100, ft, &ZeroFeeModel);
            let q_101 = make_resting(0, Side::Buy, 1, 90, 101, ft, &ZeroFeeModel);
            let base_orders = vec![base_100; k];
            let mut c_n1b =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            c_n1b.rebuild(&[], &base_orders, 1);
            let n1b_ns = fastest_batch_ns(&mut || {
                c_n1b.apply_order(&q_101).unwrap();
                c_n1b.remove_order(&q_101).unwrap();
            });

            // N2: K Spot sells at mark 100; apply X@100, on_fill(X, Some(X'@101), 1), remove X'.
            let spot_100 = RestingOrderExposure {
                instrument_id: InstrumentId(0),
                kind: InstrumentKind::Spot,
                side: Side::Sell,
                qty_lots: 2,
                limit_price_ticks: 90,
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
            let spot_x_prime = RestingOrderExposure {
                qty_lots: 1,
                mark_price_ticks: 101,
                index_price_ticks: 101,
                ..spot_100
            };
            let spot_orders = vec![spot_100; k];
            let mut c_n2 =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            c_n2.rebuild(&[], &spot_orders, 1);
            let n2_ns = fastest_batch_ns(&mut || {
                c_n2.apply_order(&spot_100).unwrap();
                c_n2.on_fill(&spot_100, Some(&spot_x_prime), 1).unwrap();
                c_n2.remove_order(&spot_x_prime).unwrap();
            });

            eprintln!("N10-02 K={k}: N1={n1_ns:.1} ns, N1b={n1b_ns:.1} ns, N2={n2_ns:.1} ns");
            if k == 100 {
                base_n1_ns = n1_ns;
                base_n1b_ns = n1b_ns;
                base_n2_ns = n2_ns;
            }
            check(
                n1_ns < 25_000.0 && (k < 1_000 || n1_ns < base_n1_ns.max(1.0) * 5.0),
                format_args!(
                    "N10-02 N1 at K={k} took {n1_ns:.1} ns (K=100 base={base_n1_ns:.1} ns, expected < 5x and < 25000 ns)"
                ),
            );
            check(
                n1b_ns < 25_000.0 && (k < 1_000 || n1b_ns < base_n1b_ns.max(1.0) * 5.0),
                format_args!(
                    "N10-02 N1b at K={k} took {n1b_ns:.1} ns (K=100 base={base_n1b_ns:.1} ns, expected < 5x and < 25000 ns)"
                ),
            );
            check(
                n2_ns < 25_000.0 && (k < 1_000 || n2_ns < base_n2_ns.max(1.0) * 5.0),
                format_args!(
                    "N10-02 N2 at K={k} took {n2_ns:.1} ns (K=100 base={base_n2_ns:.1} ns, expected < 5x and < 25000 ns)"
                ),
            );
        }
    };
    #[cfg(not(debug_assertions))]
    TimingGuards::run(|guards| measure(&|ok, message| guards.check(ok, message)));
    #[cfg(debug_assertions)]
    measure(&|_, _| {});

    // Randomized Spot mixed-mark apply/on_fill/remove parity across 100 seeds.
    let mut rng = 0xDEAD_BEEF_1390_0001_u64;
    let mut next_u64 = || {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    for _seed in 0..100_u32 {
        let mut live: Vec<RestingOrderExposure> = Vec::new();
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[], &[], 1);
        for _step in 0..25_u32 {
            let mark = 80 + u128::from(next_u64() % 40);
            let op = next_u64() % 3;
            if live.is_empty() || op == 0 {
                let ord = RestingOrderExposure {
                    instrument_id: InstrumentId(7),
                    kind: InstrumentKind::Spot,
                    side: Side::Sell,
                    qty_lots: 2,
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
                cache.apply_order(&ord).unwrap();
                live.push(ord);
            } else if op == 1 {
                let idx = (next_u64() as usize) % live.len();
                let ord = live.swap_remove(idx);
                cache.remove_order(&ord).unwrap();
            } else {
                let idx = (next_u64() as usize) % live.len();
                let old_ord = live[idx];
                let new_ord = RestingOrderExposure {
                    qty_lots: 1,
                    mark_price_ticks: mark,
                    index_price_ticks: mark,
                    ..old_ord
                };
                if old_ord.qty_lots > 1 {
                    live[idx] = new_ord;
                    cache.on_fill(&old_ord, Some(&new_ord), 1).unwrap();
                } else {
                    live.swap_remove(idx);
                    cache.on_fill(&old_ord, None, 1).unwrap();
                }
            }
            let cand = NewOrderInput {
                instrument_id: InstrumentId(7),
                kind: InstrumentKind::Spot,
                side: Side::Sell,
                qty_lots: 1,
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
            let mut fresh =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            fresh.rebuild(&[], &live, 1);
            assert_eq!(
                cache.evaluate_cached(5_000, &cand, &ZeroFeeModel).unwrap(),
                fresh.evaluate_cached(5_000, &cand, &ZeroFeeModel).unwrap()
            );
        }
    }
}

#[test]
fn issue140_n10_03_active_lines_sparse_rebuild_after_mass_posless_cancel() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let l_peak = 10_000_usize;
    let mut peak_orders = Vec::with_capacity(l_peak * 10);
    for inst in 0..l_peak {
        for j in 0..10_u128 {
            peak_orders.push(make_resting(
                inst as u64,
                Side::Buy,
                1,
                90 + j,
                100,
                ft,
                &ZeroFeeModel,
            ));
        }
    }
    let small_rest: Vec<RestingOrderExposure> = (0..100_usize)
        .map(|k| {
            make_resting(
                (k % 10) as u64,
                Side::Buy,
                1,
                90 + (k / 10) as u128,
                100,
                ft,
                &ZeroFeeModel,
            )
        })
        .collect();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    #[cfg(not(debug_assertions))]
    let rounds = 5_usize;
    #[cfg(debug_assertions)]
    let rounds = 1_usize;

    let mut min_first_us = u128::MAX;
    let mut min_second_us = u128::MAX;
    let mut first_samples = Vec::with_capacity(rounds);
    for r in 0..rounds {
        let base_epoch = 1 + (r as u64) * 3;
        cache.rebuild(&[], &peak_orders, base_epoch);
        for ord in &peak_orders {
            cache.remove_order(ord).unwrap();
        }
        for ord in &small_rest {
            cache.apply_order(ord).unwrap();
        }

        let (first_us, second_us) = {
            #[cfg(not(debug_assertions))]
            let _perf_guard = perf_write_guard();
            let t0 = Instant::now();
            cache.rebuild(&[], &small_rest, base_epoch + 1);
            let first_us = t0.elapsed().as_micros();
            let t1 = Instant::now();
            cache.rebuild(&[], &small_rest, base_epoch + 2);
            let second_us = t1.elapsed().as_micros();
            (first_us, second_us)
        };
        min_first_us = min_first_us.min(first_us);
        min_second_us = min_second_us.min(second_us);
        first_samples.push(first_us);
    }
    first_samples.sort_unstable();
    let med_first_us = first_samples[first_samples.len() / 2];
    eprintln!(
        "N10-03 L_peak={l_peak}: min_first_rebuild={min_first_us} us, med_first_rebuild={med_first_us} us, min_second_rebuild={min_second_us} us"
    );

    #[cfg(not(debug_assertions))]
    {
        assert!(
            min_first_us < 100,
            "first rebuild after {l_peak} position-less line cancels took {min_first_us} us (expected < 100 us)"
        );
        assert!(
            med_first_us < 150,
            "median first rebuild after {l_peak} position-less line cancels took {med_first_us} us (expected < 150 us)"
        );
    }

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh.rebuild(&[], &small_rest, 3 + ((rounds - 1) as u64) * 3);
    let cand = perp_cand(0, Side::Buy, 1, 100, 100);
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue141_n10_03_shape_walk_after_sync_stays_o1() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let cases: &[(usize, usize)] = if cfg!(debug_assertions) {
        &[(2_000, 2_000)]
    } else {
        &[(2_000, 2_000), (10_000, 10_000)]
    };

    for &(n_pre, m_post) in cases {
        let pos = [perp_pos(0, 10, 100)];
        let pre_orders: Vec<RestingOrderExposure> = (0..n_pre)
            .map(|i| make_resting(0, Side::Buy, 1, 90, 100 + (i as u128), ft, &ZeroFeeModel))
            .collect();
        let post_orders: Vec<RestingOrderExposure> = (0..m_post)
            .map(|i| make_resting(0, Side::Buy, 1, 90, 50_000 + (i as u128), ft, &ZeroFeeModel))
            .collect();
        let synced_ord = make_resting(0, Side::Buy, 1, 90, 200, ft, &ZeroFeeModel);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(n_pre + m_post + 4);
        cache.rebuild(&pos, &pre_orders, 1);
        cache
            .on_mark_with_losses(
                InstrumentId(0),
                200,
                200,
                synced_ord.frag_loss_quanta * (n_pre as i128),
                synced_ord.raw_loss_quanta.max(0) * (n_pre as i128),
            )
            .unwrap();
        for ord in &post_orders {
            cache.apply_order(ord).unwrap();
        }

        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t0 = Instant::now();
        for _ in 0..n_pre {
            cache.remove_order(&synced_ord).unwrap();
        }
        let elapsed_ns = t0.elapsed().as_nanos();
        #[cfg(not(debug_assertions))]
        drop(_perf_guard);
        let per_removal_ns = elapsed_ns as f64 / (n_pre as f64);

        // Next removal of synced_ord must fail (only post_orders remain)!
        assert!(matches!(
            cache.remove_order(&synced_ord),
            Err(RiskError::InvalidInput(_))
        ));

        // Now verify all post_orders can still be removed cleanly and match fresh empty line.
        for ord in &post_orders {
            cache.remove_order(ord).unwrap();
        }
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[perp_pos(0, 10, 200)], &[], 2);
        let cand = perp_cand(0, Side::Buy, 1, 200, 200);
        assert_eq!(
            cache
                .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );

        eprintln!("N10-03 (#141) N={n_pre}/M={m_post}: {per_removal_ns:.1} ns/removal");
        #[cfg(not(debug_assertions))]
        {
            assert!(
                per_removal_ns < 2_000.0,
                "N10-03 shape removal at N={n_pre}/M={m_post} took {per_removal_ns:.1} ns (expected O(1) < 2000 ns)"
            );
        }
    }
}

#[test]
fn issue142_n10_05_on_position_zero_vs_remove_position_parity() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let o_130 = make_resting(1, Side::Buy, 2, 100, 130, ft, &ZeroFeeModel);
    let o_110 = make_resting(1, Side::Buy, 2, 100, 110, ft, &ZeroFeeModel);
    let pos_90 = perp_pos(1, 5, 90);
    let pos_0_90 = perp_pos(1, 0, 90);
    let cand = perp_cand(2, Side::Buy, 1, 100, 100);

    // 1) Host keeps zero-lot PositionEntry in slice: on_position(inst, 0) retains pos_count == 1
    // and mark 90, matching fresh rebuild(&[pos_0_90], &[o_130, o_110]).
    let mut cache_keep =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_keep.rebuild(&[pos_90], &[o_130, o_110], 1);
    cache_keep.on_position(InstrumentId(1), 0).unwrap();
    cache_keep.ack_state_version(2);
    let mut fresh_keep =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_keep.rebuild(&[pos_0_90], &[o_130, o_110], 2);
    assert_eq!(
        cache_keep
            .evaluate_candidate_versioned(
                10_000,
                &[pos_0_90],
                &[o_130, o_110],
                2,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap(),
        fresh_keep
            .evaluate_candidate_versioned(
                10_000,
                &[pos_0_90],
                &[o_130, o_110],
                2,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap()
    );
    assert_eq!(cache_keep.stats().builds, 1);

    // 2) Host drops zero-lot PositionEntry from slice: remove_position(inst) transitions
    // pos_count 1 -> 0 and updates mark 90 -> 130 (max of resting orders), matching fresh rebuild([], &[o_130, o_110]).
    let mut cache_drop =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_drop.rebuild(&[pos_90], &[o_130, o_110], 1);
    cache_drop.remove_position(InstrumentId(1)).unwrap();
    cache_drop.ack_state_version(2);
    let mut fresh_drop =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_drop.rebuild(&[], &[o_130, o_110], 2);
    let expected_drop = fresh_drop
        .evaluate_candidate_versioned(10_000, &[], &[o_130, o_110], 2, &cand, &ZeroFeeModel, None)
        .unwrap();
    assert_eq!(
        cache_drop
            .evaluate_candidate_versioned(
                10_000,
                &[],
                &[o_130, o_110],
                2,
                &cand,
                &ZeroFeeModel,
                None,
            )
            .unwrap(),
        expected_drop
    );
    assert_eq!(
        cache_drop
            .evaluate_cached(10_000, &cand, &ZeroFeeModel)
            .unwrap(),
        expected_drop
    );
    assert_eq!(cache_drop.stats().builds, 1);

    // Removing the max-mark resting order after remove_position drops mark 130 -> 110 cleanly!
    cache_drop.remove_order(&o_130).unwrap();
    let mut fresh_after_rm =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_after_rm.rebuild(&[], &[o_110], 2);
    assert_eq!(
        cache_drop
            .evaluate_cached(10_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh_after_rm
            .evaluate_cached(10_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // 3) Empty-order position removal removes the line and updates tracked_positions_len/hash,
    // while pos_count > 1 rejects remove_position.
    let mut cache_empty_pos =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_empty_pos.rebuild(&[pos_90], &[], 1);
    cache_empty_pos.on_position(InstrumentId(1), 0).unwrap();
    cache_empty_pos.remove_position(InstrumentId(1)).unwrap();
    cache_empty_pos.ack_state_version(2);
    assert_eq!(
        cache_empty_pos
            .evaluate_candidate_versioned(10_000, &[], &[], 2, &cand, &ZeroFeeModel, None)
            .unwrap(),
        (true, 10_000, 10)
    );
    assert_eq!(cache_empty_pos.stats().builds, 1);

    let mut cache_multi = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    cache_multi.rebuild(&[pos_90, pos_90], &[], 1);
    assert!(matches!(
        cache_multi.remove_position(InstrumentId(1)),
        Err(RiskError::InvalidInput(_))
    ));
}

#[test]
fn issue145_r12_02_d2_fill_replacing_last_record_and_dirty_synced_mismatch() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();

    // 1) Exact D2 scenario from #145 R12-02 across WorstCase/{RestingFeesIncluded, Adr0014} and
    //    AllOrdersFilled/Adr0014.
    for (sem, ft) in [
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
        let pos_100 = perp_pos(3, 5, 100);
        let a_100 = make_resting(3, Side::Buy, 2, 78, 100, ft, &ZeroFeeModel);
        let a_130 = make_resting(3, Side::Buy, 2, 78, 130, ft, &ZeroFeeModel);
        let b_100 = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);
        let c_130 = make_resting(3, Side::Buy, 1, 78, 130, ft, &ZeroFeeModel);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.rebuild(&[pos_100], &[a_100], 1);
        cache
            .on_mark_with_losses(
                InstrumentId(3),
                130,
                130,
                a_130.frag_loss_quanta,
                a_130.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache.on_position_entry(&pos_100).unwrap();
        cache.on_fill(&a_130, Some(&b_100), 1).unwrap();
        cache.on_position(InstrumentId(3), 0).unwrap();
        cache.remove_position(InstrumentId(3)).unwrap();
        cache.apply_order(&c_130).unwrap();
        cache.ack_state_version(2);

        let host_rest = [b_100, c_130];
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &host_rest, 2);

        let cand_i1 = perp_cand(1, Side::Buy, 3, 83, 100);
        let cand_i3_100 = perp_cand(3, Side::Buy, 1, 80, 100);
        let cand_i3_130 = perp_cand(3, Side::Buy, 1, 80, 130);

        for (cand, check_cached) in [
            (&cand_i1, true),
            (&cand_i3_100, false),
            (&cand_i3_130, true),
        ] {
            let exp = fresh
                .evaluate_candidate_versioned(53, &[], &host_rest, 2, cand, &ZeroFeeModel, None)
                .unwrap();
            assert_eq!(
                cache
                    .evaluate_candidate_versioned(53, &[], &host_rest, 2, cand, &ZeroFeeModel, None)
                    .unwrap(),
                exp
            );
            if check_cached {
                assert_eq!(cache.evaluate_cached(53, cand, &ZeroFeeModel).unwrap(), exp);
            }
        }
        if sem == FillSubsetSemantics::WorstCaseFillSubset {
            assert_eq!(
                cache.evaluate_cached(53, &cand_i1, &ZeroFeeModel).unwrap(),
                (false, 53, 56)
            );
        } else {
            assert_eq!(
                cache.evaluate_cached(53, &cand_i1, &ZeroFeeModel).unwrap(),
                (true, 53, -99)
            );
        }
    }

    // 2) Multi-order dirty-synced mismatch fallback: a second order remains on the dirty line, so
    //    `emptied_before_replace` is false; `on_position(0)` + `remove_position` sees mismatch /
    //    `!synced_ok` and marks `orders_stale = true` (fail closed in `evaluate_cached`, rebuilds in
    //    `evaluate_candidate_versioned`).
    {
        let sem = FillSubsetSemantics::WorstCaseFillSubset;
        let ft = FeeTreatment::RestingFeesIncluded;
        let pos_100 = perp_pos(3, 5, 100);
        let a_100 = make_resting(3, Side::Buy, 2, 78, 100, ft, &ZeroFeeModel);
        let a_130 = make_resting(3, Side::Buy, 2, 78, 130, ft, &ZeroFeeModel);
        let b_100 = make_resting(3, Side::Buy, 1, 78, 100, ft, &ZeroFeeModel);

        // 2a) Two pre-sync orders A1, A2 -> sync 130 -> on_position_entry(100) -> fill A1->B@100 ->
        //     on_position(0) -> remove_position -> orders_stale = true.
        let mut cache_multi =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_multi.rebuild(&[pos_100], &[a_100, a_100], 1);
        cache_multi
            .on_mark_with_losses(
                InstrumentId(3),
                130,
                130,
                a_130.frag_loss_quanta * 2,
                a_130.raw_loss_quanta.max(0) * 2,
            )
            .unwrap();
        cache_multi.on_position_entry(&pos_100).unwrap();
        cache_multi.on_fill(&a_130, Some(&b_100), 1).unwrap();
        cache_multi.on_position(InstrumentId(3), 0).unwrap();
        cache_multi.remove_position(InstrumentId(3)).unwrap();
        cache_multi.ack_state_version(2);

        let cand = perp_cand(1, Side::Buy, 3, 83, 100);
        assert_eq!(
            cache_multi.evaluate_cached(53, &cand, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
        let host_rest = [a_130, b_100];
        let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &host_rest, 2);
        assert_eq!(
            cache_multi
                .evaluate_candidate_versioned(53, &[], &host_rest, 2, &cand, &ZeroFeeModel, None)
                .unwrap(),
            fresh
                .evaluate_candidate_versioned(53, &[], &host_rest, 2, &cand, &ZeroFeeModel, None)
                .unwrap()
        );

        // 2b) `!synced_ok` guard: line has A@130 synced to 130, post-sync B@100 applied,
        //     `on_position_entry(100)` sets line mark = 100, then `remove_order(A@130)` leaves only
        //     B@100 (`top_count == total == 1`, `top_pair == line.mark == 100`), while
        //     `resting_synced_mark` is still `Known(130, 130)`! `remove_position` must mark
        //     `orders_stale = true` because `!synced_ok`.
        let mut cache_synced_guard =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_synced_guard.rebuild(&[pos_100], &[a_100], 1);
        cache_synced_guard
            .on_mark_with_losses(
                InstrumentId(3),
                130,
                130,
                a_130.frag_loss_quanta,
                a_130.raw_loss_quanta.max(0),
            )
            .unwrap();
        cache_synced_guard.apply_order(&b_100).unwrap();
        cache_synced_guard.on_position_entry(&pos_100).unwrap();
        cache_synced_guard.remove_order(&a_130).unwrap();
        cache_synced_guard.on_position(InstrumentId(3), 0).unwrap();
        cache_synced_guard.remove_position(InstrumentId(3)).unwrap();
        assert_eq!(
            cache_synced_guard.evaluate_cached(53, &cand, &ZeroFeeModel),
            Err(RejectReason::InvalidState)
        );
    }
}

#[test]
fn issue139_r12_01_uniform_book_high_quote_and_flow_e_o1() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let k = 10_000_usize;

    let uniform_orders: Vec<RestingOrderExposure> = (0..k)
        .map(|i| make_resting(0, Side::Buy, 1, 1 + (i as u128), 100, ft, &ZeroFeeModel))
        .collect();
    let quote_hi = make_resting(0, Side::Buy, 1, 60, 101, ft, &ZeroFeeModel);
    let quote_lo = make_resting(0, Side::Buy, 1, 60, 99, ft, &ZeroFeeModel);
    let cand = perp_cand(0, Side::Buy, 1, 100, 100);
    let pos = [perp_pos(0, 10, 100)];

    // N1b: position-less uniform distinct-limit book + high quote & low quote.
    let mut c_posless = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    c_posless.reserve_resting_capacity(k + 16);
    c_posless.rebuild(&[], &uniform_orders, 1);

    // Parity check before/during/after quote.
    c_posless.apply_order(&quote_hi).unwrap();
    let mut with_hi = uniform_orders.clone();
    with_hi.push(quote_hi);
    let mut fresh_hi = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_hi.rebuild(&[], &with_hi, 1);
    assert_eq!(
        c_posless
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh_hi
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
    c_posless.remove_order(&quote_hi).unwrap();
    let mut fresh_base =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh_base.rebuild(&[], &uniform_orders, 1);
    assert_eq!(
        c_posless
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh_base
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    #[cfg(not(debug_assertions))]
    let _perf_guard = perf_write_guard();

    let iters = 500_usize;
    let t_n1b = Instant::now();
    for _ in 0..iters {
        c_posless.apply_order(&quote_hi).unwrap();
        c_posless.remove_order(&quote_hi).unwrap();
    }
    let n1b_ns = t_n1b.elapsed().as_nanos() as f64 / (iters as f64);

    // Low quote (pair < top_pair) also promotes to 2-node heap in O(1) and collapses cleanly.
    let t_lo = Instant::now();
    for _ in 0..iters {
        c_posless.apply_order(&quote_lo).unwrap();
        c_posless.remove_order(&quote_lo).unwrap();
    }
    let lo_ns = t_lo.elapsed().as_nanos() as f64 / (iters as f64);

    // P1: positioned uniform distinct-limit book + high quote.
    let mut c_pos = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    c_pos.reserve_resting_capacity(k + 16);
    c_pos.rebuild(&pos, &uniform_orders, 1);
    let t_p1 = Instant::now();
    for _ in 0..iters {
        c_pos.apply_order(&quote_hi).unwrap();
        c_pos.remove_order(&quote_hi).unwrap();
    }
    let p1_ns = t_p1.elapsed().as_nanos() as f64 / (iters as f64);

    // P4 (Flow C): positioned sync + ack + apply(quote_hi) + remove(quote_hi).
    let mut c_p4 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    c_p4.reserve_resting_capacity(k + 16);
    c_p4.rebuild(&pos, &uniform_orders, 1);
    let frag_sum: i128 = uniform_orders.iter().map(|o| o.frag_loss_quanta).sum();
    let raw_sum: i128 = uniform_orders
        .iter()
        .map(|o| o.raw_loss_quanta.max(0))
        .sum();
    let mut ver = 1_u64;
    let t_p4 = Instant::now();
    for _ in 0..iters {
        ver += 1;
        c_p4.on_mark_with_losses(InstrumentId(0), 100, 100, frag_sum, raw_sum)
            .unwrap();
        c_p4.ack_state_version(ver);
        c_p4.apply_order(&quote_hi).unwrap();
        c_p4.remove_order(&quote_hi).unwrap();
    }
    let p4_ns = t_p4.elapsed().as_nanos() as f64 / (iters as f64);

    // N2: Spot Flow E on uniform K=10k distinct-limit Spot book.
    let spot_orders: Vec<RestingOrderExposure> = (0..k)
        .map(|i| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::Spot,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 1 + (i as u128),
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
        })
        .collect();
    let spot_x = RestingOrderExposure {
        qty_lots: 2,
        limit_price_ticks: 60,
        ..spot_orders[0]
    };
    let spot_x_prime = RestingOrderExposure {
        qty_lots: 1,
        mark_price_ticks: 101,
        index_price_ticks: 101,
        ..spot_x
    };
    let spot_x_lower = RestingOrderExposure {
        qty_lots: 1,
        mark_price_ticks: 99,
        index_price_ticks: 99,
        ..spot_x
    };
    let mut c_n2 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    c_n2.reserve_resting_capacity(k + 16);
    c_n2.rebuild(&[], &spot_orders, 1);

    let t_n2 = Instant::now();
    for _ in 0..iters {
        c_n2.apply_order(&spot_x).unwrap();
        c_n2.on_fill(&spot_x, Some(&spot_x_prime), 1).unwrap();
        c_n2.remove_order(&spot_x_prime).unwrap();
    }
    let n2_ns = t_n2.elapsed().as_nanos() as f64 / (iters as f64);

    // Also test on_fill replacement with lower mark (< top_pair) on uniform Spot book.
    c_n2.apply_order(&spot_x).unwrap();
    c_n2.on_fill(&spot_x, Some(&spot_x_lower), 1).unwrap();
    let mut expected_spot = spot_orders.clone();
    expected_spot.push(spot_x_lower);
    let mut fresh_spot = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    fresh_spot.rebuild(&[], &expected_spot, 1);
    let spot_cand = NewOrderInput {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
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
    assert_eq!(
        c_n2.evaluate_cached(100_000_000, &spot_cand, &ZeroFeeModel)
            .unwrap(),
        fresh_spot
            .evaluate_cached(100_000_000, &spot_cand, &ZeroFeeModel)
            .unwrap()
    );
    c_n2.remove_order(&spot_x_lower).unwrap();

    eprintln!(
        "R12-01 K={k}: N1b={n1b_ns:.1} ns, lo={lo_ns:.1} ns, P1={p1_ns:.1} ns, P4={p4_ns:.1} ns, N2={n2_ns:.1} ns"
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            n1b_ns < 3_000.0,
            "R12-01 N1b at K={k} took {n1b_ns:.1} ns (expected O(1) < 3000 ns)"
        );
        assert!(
            lo_ns < 3_000.0,
            "R12-01 lo-quote at K={k} took {lo_ns:.1} ns (expected O(1) < 3000 ns)"
        );
        assert!(
            p1_ns < 3_000.0,
            "R12-01 P1 at K={k} took {p1_ns:.1} ns (expected O(1) < 3000 ns)"
        );
        assert!(
            p4_ns < 4_000.0,
            "R12-01 P4 Flow C at K={k} took {p4_ns:.1} ns (expected O(1) < 4000 ns)"
        );
        assert!(
            n2_ns < 4_000.0,
            "R12-01 N2 Spot Flow E at K={k} took {n2_ns:.1} ns (expected O(1) < 4000 ns)"
        );
    }
}

#[test]
fn issue152_n12_01_binomial_materialize_and_positioned_defer() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let k = 10_000_usize;

    // 1) Ascending-mark rebuild -> first top cancel (binomial materialize) -> second + 20 subsequent
    //    top cancels run in balanced O(log D) with exact lexicographic parity.
    let asc_orders: Vec<RestingOrderExposure> = (0..k)
        .map(|i| make_resting(0, Side::Buy, 1, 90, 100 + (i as u128), ft, &ZeroFeeModel))
        .collect();
    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity(k + 8);
    cache.rebuild(&[], &asc_orders, 1);

    let (first_ns, second_ns, next20_avg_ns) = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t_first = Instant::now();
        cache.remove_order(&asc_orders[k - 1]).unwrap();
        let first_ns = t_first.elapsed().as_nanos();

        let t_second = Instant::now();
        cache.remove_order(&asc_orders[k - 2]).unwrap();
        let second_ns = t_second.elapsed().as_nanos();

        let t_next20 = Instant::now();
        for j in 3..=22 {
            cache.remove_order(&asc_orders[k - j]).unwrap();
        }
        let next20_avg_ns = t_next20.elapsed().as_nanos() as f64 / 20.0;
        (first_ns, second_ns, next20_avg_ns)
    };

    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh.rebuild(&[], &asc_orders[..(k - 22)], 1);
    let cand = perp_cand(0, Side::Buy, 1, 95, 100 + ((k - 23) as u128));
    assert_eq!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    eprintln!(
        "N12-01 asc K={k}: first_top_cancel={first_ns} ns, second_top_cancel={second_ns} ns, next20_avg={next20_avg_ns:.1} ns"
    );
    #[cfg(not(debug_assertions))]
    {
        assert!(
            second_ns < 20_000,
            "N12-01 second top cancel took {second_ns} ns (expected balanced O(log D) < 20000 ns)"
        );
        assert!(
            next20_avg_ns < 5_000.0,
            "N12-01 next20 top cancels avg {next20_avg_ns:.1} ns (expected O(log D) < 5000 ns)"
        );
    }

    // 2) Positioned top-mark cancels defer materialization until `remove_position`, then resolve
    //    the exact remaining max mark.
    let pos = [perp_pos(0, 5, 50)];
    let mut pos_cache = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
    pos_cache.reserve_resting_capacity(k + 8);
    pos_cache.rebuild(&pos, &asc_orders, 1);

    let pos_cancel_avg_ns = {
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let t_pos_cancels = Instant::now();
        for j in 1..=25 {
            pos_cache.remove_order(&asc_orders[k - j]).unwrap();
        }
        t_pos_cancels.elapsed().as_nanos() as f64 / 25.0
    };
    pos_cache.on_position(InstrumentId(0), 0).unwrap();
    pos_cache.remove_position(InstrumentId(0)).unwrap();

    let mut fresh_pos_drop = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers).unwrap();
    fresh_pos_drop.rebuild(&[], &asc_orders[..(k - 25)], 1);
    let cand_pos = perp_cand(0, Side::Buy, 1, 95, 100 + ((k - 26) as u128));
    assert_eq!(
        pos_cache
            .evaluate_cached(10_000_000, &cand_pos, &ZeroFeeModel)
            .unwrap(),
        fresh_pos_drop
            .evaluate_cached(10_000_000, &cand_pos, &ZeroFeeModel)
            .unwrap()
    );
    eprintln!("N12-01 positioned deferred cancel avg={pos_cancel_avg_ns:.1} ns");
    #[cfg(not(debug_assertions))]
    {
        assert!(
            pos_cancel_avg_ns < 3_000.0,
            "N12-01 positioned top cancels took {pos_cancel_avg_ns:.1} ns (expected O(1) deferred < 3000 ns)"
        );
    }
}

#[test]
fn issue148_n12_02_reserve_with_mark_pairs_and_default_bounds() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    // 1) Bounded mark-pair reservation works across rebuild, 2-node promote/collapse, and mixed
    //    materialization while preserving exact parity.
    let mut bounded = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    bounded.reserve_resting_capacity_with_mark_pairs(1_024, 32);
    let uniform: Vec<RestingOrderExposure> = (0..500_usize)
        .map(|i| make_resting(0, Side::Buy, 1, 50 + (i as u128), 100, ft, &ZeroFeeModel))
        .collect();
    bounded.rebuild(&[], &uniform, 1);
    let quote_hi = make_resting(0, Side::Buy, 1, 60, 101, ft, &ZeroFeeModel);
    bounded.apply_order(&quote_hi).unwrap();
    bounded.remove_order(&quote_hi).unwrap();

    let mixed: Vec<RestingOrderExposure> = (0..64_usize)
        .map(|i| make_resting(0, Side::Buy, 1, 90, 100 + (i as u128), ft, &ZeroFeeModel))
        .collect();
    bounded.rebuild(&[], &mixed, 2);
    bounded.remove_order(&mixed[63]).unwrap();
    let mut fresh = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    fresh.rebuild(&[], &mixed[..63], 2);
    let cand = perp_cand(0, Side::Buy, 1, 95, 162);
    assert_eq!(
        bounded
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );

    // 2) Default `reserve_resting_capacity` delegates cleanly and accepts `reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024)`
    //    (exact < 300 MiB and < 350 MiB arena/bucket byte bounds are asserted in `incremental::tests`).
    let mut def = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers).unwrap();
    def.reserve_resting_capacity(1_024);
    def.rebuild(&[], &mixed, 1);
    def.remove_order(&mixed[63]).unwrap();
    assert_eq!(
        def.evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue154_n13_02_checked_try_reserve_and_non_panicking_reserve() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    // 1) Infallible reserve_* wrappers with out-of-range inputs do NOT panic and leave cache functional.
    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2);
    cache.reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0);
    cache.reserve_resting_capacity(usize::MAX / 2);

    let pos = vec![perp_pos(0, 2, 100)];
    let ord0 = make_resting(0, Side::Buy, 3, 95, 100, ft, &ZeroFeeModel);
    let ord1 = make_resting(0, Side::Buy, 4, 96, 100, ft, &ZeroFeeModel);
    cache.rebuild(&pos, &[ord0], 1);
    cache.apply_order(&ord1).unwrap();

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth.rebuild(&pos, &[ord0, ord1], 1);
    let cand = perp_cand(0, Side::Buy, 1, 100, 100);
    assert_eq!(
        cache.evaluate_cached(10_000, &cand, &ZeroFeeModel).unwrap(),
        truth.evaluate_cached(10_000, &cand, &ZeroFeeModel).unwrap()
    );

    // 2) Fallible try_reserve_* methods reject out-of-range capacities with Err(RiskError::InvalidInput(_))
    //    without corrupting prior reservations or live orders.
    let mut populated = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
    populated
        .try_reserve_resting_capacity_with_mark_pairs(64, 16)
        .unwrap();
    populated.rebuild(&pos, &[ord0, ord1], 1);

    for bad_call in [
        populated.try_reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2),
        populated.try_reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0),
        populated.try_reserve_resting_capacity_with_mark_pairs(u32::MAX as usize, 0),
        populated.try_reserve_resting_capacity_with_mark_pairs(0, u32::MAX as usize),
        populated.try_reserve_resting_capacity(usize::MAX / 2),
        populated.try_reserve_resting_capacity(u32::MAX as usize),
    ] {
        assert!(matches!(bad_call, Err(RiskError::InvalidInput(_))));
    }

    // Prior reservation and live orders remain intact: remove, apply, on_fill, and evaluate parity hold.
    populated
        .try_reserve_resting_capacity_with_mark_pairs(128, 32)
        .unwrap();
    populated.try_reserve_resting_capacity(256).unwrap();
    populated.remove_order(&ord0).unwrap();
    let ord2 = make_resting(0, Side::Sell, 2, 105, 100, ft, &ZeroFeeModel);
    populated.apply_order(&ord2).unwrap();
    let ord2_rem = make_resting(0, Side::Sell, 1, 105, 100, ft, &ZeroFeeModel);
    populated.on_fill(&ord2, Some(&ord2_rem), 1).unwrap();

    let pos_after = vec![perp_pos(0, 1, 100)];
    let mut fresh_after = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers).unwrap();
    fresh_after.rebuild(&pos_after, &[ord1, ord2_rem], 1);
    assert_eq!(
        populated
            .evaluate_cached(10_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh_after
            .evaluate_cached(10_000, &cand, &ZeroFeeModel)
            .unwrap()
    );
}

#[test]
fn issue148_n13_01_multiline_600_uniform_plus_offmark_1200_pairs() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache
        .try_reserve_resting_capacity_with_mark_pairs(4_096, 1_200)
        .unwrap();

    let mut initial = Vec::with_capacity(3_000);
    for line_i in 0..600_u64 {
        for k in 0..5_u128 {
            initial.push(make_resting(
                1_000 + line_i,
                Side::Buy,
                1,
                90 + k,
                100,
                ft,
                &ZeroFeeModel,
            ));
        }
    }
    cache.rebuild(&[], &initial, 1);

    let offmark: Vec<RestingOrderExposure> = (0..600_u64)
        .map(|line_i| make_resting(1_000 + line_i, Side::Buy, 1, 99, 101, ft, &ZeroFeeModel))
        .collect();
    for ord in &offmark {
        cache.apply_order(ord).unwrap();
    }

    let mut all_orders = initial.clone();
    all_orders.extend_from_slice(&offmark);
    let mut truth_promoted =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    truth_promoted.rebuild(&[], &all_orders, 1);

    for line_i in [0_u64, 1, 299, 512, 599] {
        let cand = perp_cand(1_000 + line_i, Side::Buy, 1, 95, 101);
        assert_eq!(
            cache
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            truth_promoted
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            "promoted parity mismatch on line {line_i}"
        );
    }

    // Remove the off-mark quote on every line (collapsing 1,200 -> 0 live pairs) and verify parity.
    for ord in &offmark {
        cache.remove_order(ord).unwrap();
    }
    let mut truth_collapsed = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth_collapsed.rebuild(&[], &initial, 1);
    for line_i in [0_u64, 1, 299, 512, 599] {
        let cand = perp_cand(1_000 + line_i, Side::Buy, 1, 95, 100);
        assert_eq!(
            cache
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            truth_collapsed
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            "collapsed parity mismatch on line {line_i}"
        );
    }
}

#[test]
fn issue155_r13_01_q6_trending_anchor_cancel_and_q1b_falling_burst() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    // 1) Q6: K = 100,000 resting buys + higher anchor order, 400,000 falling-mark churn ops
    //    (cancel old + place new at falling mark), then cancel the anchor.
    //    Both position-less (O(log D) AVL) and positioned (O(1) deferred) must finish << 100 us
    //    and match fresh rebuild parity.
    let k_q6 = 100_000_usize;
    let churn_ops = 400_000_usize;
    let anchor = make_resting(0, Side::Buy, 1, 50, 10_000_000, ft, &ZeroFeeModel);
    let base_q6: Vec<RestingOrderExposure> = (0..k_q6)
        .map(|i| {
            make_resting(
                0,
                Side::Buy,
                1,
                50 + ((i % 64) as u128),
                5_000_000,
                ft,
                &ZeroFeeModel,
            )
        })
        .collect();
    let pos_q6 = [perp_pos(0, 10, 5_000_000)];

    for positioned in [false, true] {
        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(k_q6 + churn_ops + 16);
        let mut live = base_q6.clone();
        if positioned {
            cache.rebuild(&pos_q6, &live, 1);
        } else {
            cache.rebuild(&[], &live, 1);
        }
        cache.apply_order(&anchor).unwrap();

        let mut cur_mark = 4_999_999_u128;
        let mut cursor = 0_usize;
        for step in 0..churn_ops {
            cache.remove_order(&live[cursor]).unwrap();
            let next_ord = make_resting(
                0,
                Side::Buy,
                1,
                50 + ((step % 64) as u128),
                cur_mark,
                ft,
                &ZeroFeeModel,
            );
            cur_mark -= 1;
            cache.apply_order(&next_ord).unwrap();
            live[cursor] = next_ord;
            cursor = (cursor + 1_009) % k_q6;
        }

        let anchor_cancel_ns = {
            #[cfg(not(debug_assertions))]
            let _perf_guard = perf_write_guard();
            let t_anchor = Instant::now();
            cache.remove_order(&anchor).unwrap();
            t_anchor.elapsed().as_nanos()
        };
        eprintln!(
            "R13-01 Q6 (positioned={positioned}, K={k_q6}, churn={churn_ops}): anchor_cancel={anchor_cancel_ns} ns"
        );
        #[cfg(not(debug_assertions))]
        assert!(
            anchor_cancel_ns < 50_000,
            "Q6 anchor cancel (positioned={positioned}) took {anchor_cancel_ns} ns (expected << 100_000 ns)"
        );

        let mut fresh = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
        if positioned {
            fresh.rebuild(&pos_q6, &live, 1);
        } else {
            fresh.rebuild(&[], &live, 1);
        }
        let cand = perp_cand(0, Side::Buy, 1, 60, 4_999_999);
        assert_eq!(
            cache
                .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );
    }

    // 2) Q1b (R14-03 & R15-P02 strict host-independent guard): apply a fresh B = 100,000
    //    falling-mark burst BEFORE EVERY anchor cancel across 5 release rounds (2 in debug) and
    //    assert on both the absolute max single anchor cancel latency (< 50_000 ns) and a
    //    host-independent bound relative to the measured mean per-apply cost of that same burst
    //    (both positioned and position-less).
    let b_q1b = 100_000_usize;
    let rounds = if cfg!(debug_assertions) {
        2_usize
    } else {
        5_usize
    };
    let q1b_anchor = make_resting(0, Side::Buy, 1, 60, 10_000_000, ft, &ZeroFeeModel);
    let pos_q1b = [perp_pos(0, 5, 9_000_000)];

    for positioned in [false, true] {
        let mut cache = IncrementalAccountCache::new(AccountId(3), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(b_q1b * rounds + 16);
        if positioned {
            cache.rebuild(&pos_q1b, &[q1b_anchor], 1);
        } else {
            cache.rebuild(&[], &[q1b_anchor], 1);
        }

        let mut all_falling = Vec::with_capacity(b_q1b * rounds);
        let mut mark = 9_000_000_u128;
        let mut cancel_ns_samples = Vec::with_capacity(rounds);
        let mut total_apply_ns = 0_u128;
        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        for _ in 0..rounds {
            let t_apply = Instant::now();
            for _ in 0..b_q1b {
                let ord = make_resting(0, Side::Buy, 1, 60, mark, ft, &ZeroFeeModel);
                mark -= 1;
                cache.apply_order(&ord).unwrap();
                all_falling.push(ord);
            }
            total_apply_ns += t_apply.elapsed().as_nanos();
            let t_cancel = Instant::now();
            cache.remove_order(&q1b_anchor).unwrap();
            cancel_ns_samples.push(t_cancel.elapsed().as_nanos());
            cache.apply_order(&q1b_anchor).unwrap();
        }
        #[cfg(not(debug_assertions))]
        drop(_perf_guard);
        cancel_ns_samples.sort_unstable();
        let median_cancel_ns = cancel_ns_samples[rounds / 2];
        let max_cancel_ns = *cancel_ns_samples.last().unwrap();
        let mean_apply_ns = (total_apply_ns / ((b_q1b * rounds) as u128)).max(1);
        eprintln!(
            "R15-P02 Q1b strict (positioned={positioned}, B={b_q1b}, rounds={rounds}): median_cancel={median_cancel_ns} ns, max_cancel={max_cancel_ns} ns, mean_apply={mean_apply_ns} ns (ratio={}x)",
            max_cancel_ns / mean_apply_ns
        );
        #[cfg(not(debug_assertions))]
        {
            assert!(
                max_cancel_ns < 50_000,
                "Q1b max single anchor cancel (positioned={positioned}) took {max_cancel_ns} ns (expected << 100_000 ns)"
            );
            let rel_bound = mean_apply_ns.saturating_mul(200).max(5_000);
            assert!(
                max_cancel_ns < rel_bound,
                "Q1b max single anchor cancel (positioned={positioned}) took {max_cancel_ns} ns >= {rel_bound} ns (mean_apply={mean_apply_ns} ns)"
            );
        }

        // Cancel anchor once more and verify exact parity against fresh rebuild of all falling orders.
        cache.remove_order(&q1b_anchor).unwrap();
        let mut fresh = IncrementalAccountCache::new(AccountId(4), sem, ft, tiers.clone()).unwrap();
        if positioned {
            fresh.rebuild(&pos_q1b, &all_falling, 1);
        } else {
            fresh.rebuild(&[], &all_falling, 1);
        }
        let cand = perp_cand(0, Side::Buy, 1, 60, 9_000_000);
        assert_eq!(
            cache
                .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );
    }
}

#[test]
fn issue158_n14_01_positioned_2node_promote_p1_p2_p3_sublinear_close_and_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let k = 10_000_usize;

    let uniform: Vec<RestingOrderExposure> = (0..k)
        .map(|i| make_resting(0, Side::Buy, 1, 50 + (i as u128), 100, ft, &ZeroFeeModel))
        .collect();
    let quote_buy_101 = make_resting(0, Side::Buy, 1, 60, 101, ft, &ZeroFeeModel);
    let quote_sell_101 = make_resting(0, Side::Sell, 1, 140, 101, ft, &ZeroFeeModel);
    let quote_lo_99 = make_resting(0, Side::Buy, 1, 61, 99, ft, &ZeroFeeModel);
    let pos0 = perp_pos(0, 5, 100);

    // 1) Exact mark overlay parity across P1 (on_position(0)), P2 (remove_position),
    //    P3 (fill open -> off-mark quote -> fill close), and off-mark below (99).
    let mut truth = IncrementalAccountCache::new(AccountId(99), sem, ft, tiers.clone()).unwrap();

    // P1: on_position(5) -> apply(quote@101) -> on_position(0) -> cancel(quote@101)
    let mut c_p1 = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    c_p1.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
    c_p1.rebuild(&[], &uniform, 1);
    c_p1.on_position_entry(&perp_pos(0, 5, 100)).unwrap();
    c_p1.apply_order(&quote_buy_101).unwrap();
    c_p1.on_position(InstrumentId(0), 0).unwrap();
    c_p1.remove_position(InstrumentId(0)).unwrap();
    let mut all_101 = uniform.clone();
    all_101.push(quote_buy_101);
    truth.rebuild(&[], &all_101, 1);
    let cand_101 = perp_cand(0, Side::Buy, 1, 95, 101);
    assert_eq!(
        c_p1.evaluate_cached(100_000_000, &cand_101, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(100_000_000, &cand_101, &ZeroFeeModel)
            .unwrap()
    );
    c_p1.remove_order(&quote_buy_101).unwrap();
    truth.rebuild(&[], &uniform, 2);
    let cand_100 = perp_cand(0, Side::Buy, 1, 95, 100);
    assert_eq!(
        c_p1.evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap()
    );

    // P1/P2 with lower off-mark quote (99 < 100) while positioned, then close position & cancel 99.
    c_p1.on_position_entry(&pos0).unwrap();
    c_p1.apply_order(&quote_lo_99).unwrap();
    c_p1.remove_position(InstrumentId(0)).unwrap();
    let mut all_99 = uniform.clone();
    all_99.push(quote_lo_99);
    truth.rebuild(&[], &all_99, 3);
    assert_eq!(
        c_p1.evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap()
    );
    c_p1.remove_order(&quote_lo_99).unwrap();
    truth.rebuild(&[], &uniform, 4);
    assert_eq!(
        c_p1.evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap(),
        truth
            .evaluate_cached(100_000_000, &cand_100, &ZeroFeeModel)
            .unwrap()
    );

    // 2) Release latency check for P1, P2, and P3 (expected O(1) / O(log D), NOT O(R_line)).
    #[cfg(not(debug_assertions))]
    let _perf_guard = perf_write_guard();
    let rounds = 200_usize;

    let mut c_p2 = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
    c_p2.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
    c_p2.rebuild(&[pos0], &uniform, 1);
    let t_p2 = Instant::now();
    for _ in 0..rounds {
        c_p2.apply_order(&quote_buy_101).unwrap();
        c_p2.remove_position(InstrumentId(0)).unwrap();
        c_p2.remove_order(&quote_buy_101).unwrap();
        c_p2.on_position_entry(&pos0).unwrap();
    }
    let p2_ns = t_p2.elapsed().as_nanos() as f64 / (rounds as f64);

    let mut c_p3 = IncrementalAccountCache::new(AccountId(3), sem, ft, tiers).unwrap();
    c_p3.reserve_resting_capacity_with_mark_pairs(k + 8, 16);
    let mut init_p3 = uniform.clone();
    init_p3.push(quote_buy_101);
    c_p3.rebuild(&[], &init_p3, 1);
    let t_p3 = Instant::now();
    for _ in 0..rounds {
        c_p3.on_fill(&quote_buy_101, None, 1).unwrap(); // q: 0 -> 1
        c_p3.apply_order(&quote_sell_101).unwrap();
        c_p3.on_fill(&quote_sell_101, None, 1).unwrap(); // q: 1 -> 0
        c_p3.apply_order(&quote_buy_101).unwrap();
    }
    let p3_ns = t_p3.elapsed().as_nanos() as f64 / (rounds as f64);
    assert_eq!(
        c_p3.evaluate_cached(100_000_000, &cand_101, &ZeroFeeModel)
            .unwrap(),
        {
            truth.rebuild(&[], &init_p3, 5);
            truth
                .evaluate_cached(100_000_000, &cand_101, &ZeroFeeModel)
                .unwrap()
        }
    );

    eprintln!("N14-01 K={k}: P2_cycle={p2_ns:.1} ns, P3_cycle={p3_ns:.1} ns");
    #[cfg(not(debug_assertions))]
    {
        assert!(
            p2_ns < 5_000.0,
            "N14-01 P2 cycle took {p2_ns:.1} ns (expected O(1) << 5000 ns)"
        );
        assert!(
            p3_ns < 5_000.0,
            "N14-01 P3 cycle took {p3_ns:.1} ns (expected O(1) << 5000 ns)"
        );
    }
}

#[test]
fn issue159_n14_02_bottomup_materialize_asc_desc_scrambled_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let d = 5_000_usize;

    for pattern in 0..3_u8 {
        let mut orders: Vec<RestingOrderExposure> = (0..d)
            .map(|i| {
                let key_idx = match pattern {
                    0 => i,
                    1 => d - 1 - i,
                    _ => ((i.wrapping_mul(2_654_435_761)) ^ (i >> 3)) % d,
                };
                make_resting(
                    0,
                    Side::Buy,
                    1,
                    80 + ((i % 13) as u128),
                    100 + (key_idx as u128),
                    ft,
                    &ZeroFeeModel,
                )
            })
            .collect();
        // Ensure a known unique top mark `100 + d` sits at the end so pattern 2 also has unique max.
        let unique_top = make_resting(0, Side::Buy, 1, 80, 100 + (d as u128), ft, &ZeroFeeModel);
        orders.push(unique_top);

        let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(d + 16);
        cache.rebuild(&[], &orders, 1);

        // First top cancel triggers bottom-up materialize_line_mark_heap.
        cache.remove_order(&unique_top).unwrap();

        let mut remaining = orders[..d].to_vec();
        remaining.sort_by_key(|o| (o.mark_price_ticks, o.index_price_ticks));
        let top_before = remaining.last().unwrap().mark_price_ticks;
        let mut fresh = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &remaining, 1);
        let cand = perp_cand(0, Side::Buy, 1, 90, top_before);
        assert_eq!(
            cache
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );

        // Cancel top 10 orders one by one and verify parity after removing descending tops.
        for _ in 0..10 {
            let rm = remaining.pop().unwrap();
            cache.remove_order(&rm).unwrap();
        }
        let next_top = remaining.last().unwrap().mark_price_ticks;
        fresh.rebuild(&[], &remaining, 2);
        let cand2 = perp_cand(0, Side::Buy, 1, 90, next_top);
        assert_eq!(
            cache
                .evaluate_cached(100_000_000, &cand2, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand2, &ZeroFeeModel)
                .unwrap()
        );
    }

    // N15-02, R16-03, R17-P02, R17-P03, R18-02, R19-P02, N19-P01, R20-01, R20-04, R20-05: release-only
    // host-independent min-of-samples ratio guards on 100_000-order reserved rebuild + first-top-cancel
    // covering ascending, descending, dense scrambled, random_wide (40-bit), scrambled_hi43_outlier
    // (2^43 + i + outlier at 1), distinct rw55 (D=100_000 drifted +/-1 walk), sawtooth,
    // ladder2048, near_asc_tail, teeth_t2, blocks2, lowtail65, teeth8, teeth16, and long16short48.
    #[cfg(not(debug_assertions))]
    {
        let splitmix = |mut x: u64| -> u64 {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        let k = 100_000_usize;
        let mut perf_cache =
            IncrementalAccountCache::new(AccountId(3), sem, ft, tiers.clone()).unwrap();
        perf_cache.reserve_resting_capacity(k + 8);
        let mut fresh_truth = IncrementalAccountCache::new(AccountId(4), sem, ft, tiers).unwrap();
        fresh_truth.reserve_resting_capacity(k + 8);
        let mut ver = 1_u64;
        const NUM_PATTERNS: usize = 21;

        let gen_randruns_marks = |runs_k: usize, seed: u64| -> Vec<u128> {
            let mut runs = vec![Vec::new(); runs_k];
            for i in 0..k {
                let r = (splitmix((i as u64) ^ seed) as usize) % runs_k;
                runs[r].push(100 + (i as u128));
            }
            let mut v = Vec::with_capacity(k);
            for run in runs {
                v.extend(run);
            }
            v
        };
        let randruns8_marks = gen_randruns_marks(8, 0x5241_4E44_u64 ^ 8);
        let randruns16_marks = gen_randruns_marks(16, 0x5241_4E44_u64 ^ 16);
        let lateabort_74_16_marks: Vec<u128> = {
            let raw_prefix = (k * 74) / 100;
            let per = (k - raw_prefix) / 16;
            let tail_len = per * 16;
            let prefix_len = k - tail_len;
            let mut v = Vec::with_capacity(k);
            for i in 0..prefix_len {
                v.push(100 + (i as u128));
            }
            for r in 0..16_usize {
                for lvl in 0..per {
                    v.push(100 + (prefix_len + lvl * 16 + r) as u128);
                }
            }
            v
        };

        let blocksov8_marks: Vec<u128> = {
            let per = k / 8;
            let mut v = Vec::with_capacity(k);
            for blk in 0..8_usize {
                let base = blk * per;
                for j in 0..per {
                    let m = if blk + 1 < 8 && j == per - 1 {
                        100 + ((base + per) * 2 + 1) as u128
                    } else {
                        100 + ((base + j) * 2) as u128
                    };
                    v.push(m);
                }
            }
            v
        };
        let long1short32x9_marks: Vec<u128> = {
            let long_len = k - 32 * 9;
            let mut v: Vec<u128> = (0..long_len).map(|i| 100 + (i as u128) * 2).collect();
            for r in 0..32_usize {
                for j in 0..9_usize {
                    v.push(100 + ((j * 32 + r) * 2 + 1) as u128);
                }
            }
            v
        };
        let disp4_marks: Vec<u128> = {
            let mut v: Vec<u128> = (0..k).map(|i| 100 + (i as u128)).collect();
            for j in 0..4_usize {
                let pos = (j + 1) * (k / 5);
                let tmp = v.remove(pos);
                v.insert(pos - 4, tmp);
            }
            v
        };

        let rw55_marks: Vec<u128> = {
            let mut walk_pos = k;
            let mut visits = vec![0_u128; 2 * k + 2];
            let stride = k as u128;
            let mut v = Vec::with_capacity(k);
            for i in 0..k {
                if splitmix(i as u64 ^ 0xA5A5_5A5A) % 100 < 55 {
                    walk_pos += 1;
                } else {
                    walk_pos -= 1;
                }
                let vc = visits[walk_pos];
                visits[walk_pos] += 1;
                v.push(1_000 + (walk_pos as u128) * stride + vc);
            }
            v
        };
        let rw55_distinct = {
            let mut tmp = rw55_marks.clone();
            tmp.sort_unstable();
            tmp.dedup();
            tmp.len()
        };
        assert_eq!(
            rw55_distinct, k,
            "R19-02: rw55 must have D == {k} distinct marks, got {rw55_distinct}"
        );

        let lowtail65_tail: Vec<u128> = {
            let mut v: Vec<u128> = (1..=65_u128).collect();
            for i in (1..65_usize).rev() {
                let j = (splitmix(i as u64 ^ 0xCAFE_BABE) as usize) % (i + 1);
                v.swap(i, j);
            }
            v
        };

        let mut pattern_data: Vec<(Vec<RestingOrderExposure>, RestingOrderExposure)> =
            Vec::with_capacity(NUM_PATTERNS);

        for pattern in 0..NUM_PATTERNS {
            let mut orders: Vec<RestingOrderExposure> = (0..k)
                .map(|i| {
                    let mark = match pattern {
                        0 => 100 + (i as u128),
                        1 => 100 + ((k - 1 - i) as u128),
                        2 => 100 + (((i.wrapping_mul(7_919)) % k) as u128),
                        3 => {
                            if i == k - 1 {
                                (1_u128 << 40) + 100
                            } else {
                                100 + u128::from(splitmix(i as u64) & ((1_u64 << 40) - 1))
                            }
                        }
                        4 => {
                            if i == 0 {
                                1
                            } else {
                                (1_u128 << 43) + (((i.wrapping_mul(7_919)) % k) as u128)
                            }
                        }
                        5 => rw55_marks[i],
                        6 => {
                            let batch = k / 2_048;
                            let b_idx = i / batch;
                            let in_b = i % batch;
                            100 + ((b_idx * 3 + in_b * 2_048) as u128)
                        }
                        7 => {
                            let rounds = 2_048_usize;
                            let round = i / (k / rounds + 1);
                            let level = i % (k / rounds + 1);
                            100 + ((level * rounds + round) as u128)
                        }
                        8 => {
                            // near_asc_tail: ascending book plus 1 late low quote at LIFO head.
                            if i == k - 1 { 50 } else { 100 + (i as u128) }
                        }
                        9 => {
                            // teeth_t2: 2 ascending runs (even then odd) interleaved in mark space.
                            let half = k / 2;
                            if i < half {
                                100 + ((i * 2) as u128)
                            } else {
                                100 + (((i - half) * 2 + 1) as u128)
                            }
                        }
                        10 => {
                            // blocks2: 2 non-overlapping sorted blocks (`[half..k]` then `[0..half]`).
                            let half = k / 2;
                            if i < half {
                                100 + ((half + i) as u128)
                            } else {
                                100 + ((i - half) as u128)
                            }
                        }
                        11 => {
                            // lowtail65: 65 lowest keys in random order at tail (LIFO walk order).
                            if i < 65 {
                                lowtail65_tail[i]
                            } else {
                                100 + ((k - 1 - i) as u128)
                            }
                        }
                        12 => {
                            // teeth8: 8 interleaved ascending runs (`T = 8`).
                            let per_run = k / 8;
                            let r = i / per_run;
                            let lvl = i % per_run;
                            100 + ((lvl * 8 + r) as u128)
                        }
                        13 => {
                            // teeth16: 16 interleaved ascending runs (`T = 16`).
                            let per_run = k / 16;
                            let r = i / per_run;
                            let lvl = i % per_run;
                            100 + ((lvl * 16 + r) as u128)
                        }
                        14 => {
                            // long16short48: 16 interleaved long runs + 48 overlapping short runs of 64 keys.
                            let short_total = 48 * 64;
                            let long_total = k - short_total;
                            if i < long_total {
                                let long_per = long_total / 16;
                                let r = i / long_per;
                                let lvl = i % long_per;
                                100 + ((lvl * 16 + r) as u128) * 2
                            } else {
                                let s_idx = i - long_total;
                                let s_run = s_idx / 64;
                                let j = s_idx % 64;
                                100 + ((j * 48 + s_run) as u128) * 2 + 1
                            }
                        }
                        15 => blocksov8_marks[k - 1 - i],
                        16 => long1short32x9_marks[k - 1 - i],
                        17 => disp4_marks[k - 1 - i],
                        18 => randruns8_marks[k - 1 - i],
                        19 => randruns16_marks[k - 1 - i],
                        _ => lateabort_74_16_marks[k - 1 - i],
                    };
                    make_resting(0, Side::Buy, 1, 90, mark, ft, &ZeroFeeModel)
                })
                .collect();
            if pattern >= 4 {
                let max_m = orders.iter().map(|o| o.mark_price_ticks).max().unwrap();
                orders.push(make_resting(
                    0,
                    Side::Buy,
                    1,
                    90,
                    max_m + 1,
                    ft,
                    &ZeroFeeModel,
                ));
            }

            let mut sorted_marks: Vec<u128> = orders.iter().map(|o| o.mark_price_ticks).collect();
            sorted_marks.sort_unstable();
            let top_mark = *sorted_marks.last().unwrap();
            let second_top_mark = sorted_marks[sorted_marks.len() - 2];
            let top_pos = orders
                .iter()
                .position(|o| o.mark_price_ticks == top_mark)
                .unwrap();
            let top_ord = orders[top_pos];
            let mut remaining = orders.clone();
            remaining.swap_remove(top_pos);

            // Warmup & exact evaluation parity check against a fresh rebuild after first-top-cancel.
            ver = ver.wrapping_add(1);
            perf_cache.rebuild(&[], &orders, ver);
            perf_cache.remove_order(&top_ord).unwrap();
            fresh_truth.rebuild(&[], &remaining, ver);
            let cand = perp_cand(0, Side::Buy, 1, 90, second_top_mark);
            assert_eq!(
                perf_cache
                    .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap(),
                fresh_truth
                    .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                    .unwrap(),
                "N15-02/R16-03/R18-02 parity mismatch on pattern={pattern}"
            );
            pattern_data.push((orders, top_ord));
        }

        // Round-robin 7 timed samples across all patterns so all share the same noise floor;
        // take min per pattern to eliminate OS scheduling jitter.
        TimingGuards::run(|guards| {
            let mut mins_ns = [u128::MAX; NUM_PATTERNS];
            let _perf_guard = perf_write_guard();
            for _sample in 0..7_usize {
                for (pattern, (orders, top_ord)) in pattern_data.iter().enumerate() {
                    ver = ver.wrapping_add(1);
                    perf_cache.rebuild(&[], orders, ver);
                    let t0 = Instant::now();
                    perf_cache.remove_order(top_ord).unwrap();
                    let dt = t0.elapsed().as_nanos();
                    mins_ns[pattern] = mins_ns[pattern].min(dt);
                }
            }

            eprintln!(
                "N15-02/R16-03/R17-P03/R18-02/R19-P02/R20-04/#193/R22 100k first-top-cancel mins (ns): rw55_distinct={rw55_distinct}, asc={}, desc={}, scrambled={}, random_wide={}, hi43_outlier={}, rw55={}, sawtooth={}, ladder2048={}, near_asc_tail={}, teeth_t2={}, blocks2={}, lowtail65={}, teeth8={}, teeth16={}, long16short48={}, blocksov8={}, long1short32x9={}, disp4={}, randruns_8={}, randruns_16={}, lateabort_74_16={}",
                mins_ns[0],
                mins_ns[1],
                mins_ns[2],
                mins_ns[3],
                mins_ns[4],
                mins_ns[5],
                mins_ns[6],
                mins_ns[7],
                mins_ns[8],
                mins_ns[9],
                mins_ns[10],
                mins_ns[11],
                mins_ns[12],
                mins_ns[13],
                mins_ns[14],
                mins_ns[15],
                mins_ns[16],
                mins_ns[17],
                mins_ns[18],
                mins_ns[19],
                mins_ns[20]
            );
            // Loose host-safe absolute ceiling on monotonic `asc` (< 25 ms).
            guards.check(
                mins_ns[0] < 25_000_000,
                format_args!(
                    "asc 100k first-top-cancel exceeded 25 ms ceiling: {} ns",
                    mins_ns[0]
                ),
            );
            // Host-independent min-of-samples ratio guards against `asc`:
            // - desc/asc < 1.35: verifies `buf.reverse()` + linear AVL build stays near `asc`.
            guards.check(
                mins_ns[1].saturating_mul(100) < mins_ns[0].saturating_mul(135),
                format_args!(
                    "R19-P02 ratio guard: desc/asc = {} / {} >= 1.35x",
                    mins_ns[1], mins_ns[0]
                ),
            );
            // - scrambled/asc < 1.70: midway between head (1.42–1.53x) and 29cc7ed indirect sort (2.04–2.20x).
            guards.check(
                mins_ns[2].saturating_mul(100) < mins_ns[0].saturating_mul(170),
                format_args!(
                    "R20-01 ratio guard: scrambled/asc = {} / {} >= 1.70x",
                    mins_ns[2], mins_ns[0]
                ),
            );
            // - random_wide/asc < 2.20 and random_wide/scrambled < 1.55: keeps 40-bit sparse keys near
            //   asc and scrambled (29cc7ed is caught reliably by scrambled/asc < 1.70).
            guards.check(
                mins_ns[3].saturating_mul(100) < mins_ns[0].saturating_mul(220),
                format_args!(
                    "R20-01 ratio guard: random_wide/asc = {} / {} >= 2.20x",
                    mins_ns[3], mins_ns[0]
                ),
            );
            guards.check(
                mins_ns[3].saturating_mul(100) < mins_ns[2].saturating_mul(155),
                format_args!(
                    "R20-01 ratio guard: random_wide/scrambled = {} / {} >= 1.55x",
                    mins_ns[3], mins_ns[2]
                ),
            );
            // - hi43_outlier/asc < 1.80: rejects 29cc7ed and outlier degradation
            //   (3219be1 is reliably rejected 3/3 by rw55/scrambled < 1.45).
            guards.check(
                mins_ns[4].saturating_mul(100) < mins_ns[0].saturating_mul(180),
                format_args!(
                    "R17-P03/R20-05 ratio guard: hi43_outlier/asc = {} / {} >= 1.80x",
                    mins_ns[4], mins_ns[0]
                ),
            );
            // - rw55/asc < 1.95 (and rw55/scrambled < 1.45): rejects indirect/quadratic regressions on D=100_000 drifted +/-1 walks (reliably catches 3219be1 3/3).
            guards.check(
                mins_ns[5].saturating_mul(100) < mins_ns[0].saturating_mul(195),
                format_args!(
                    "R19-02 ratio guard: rw55/asc = {} / {} >= 1.95x",
                    mins_ns[5], mins_ns[0]
                ),
            );
            guards.check(
                mins_ns[5].saturating_mul(100) < mins_ns[2].saturating_mul(145),
                format_args!(
                    "R19-02 ratio guard: rw55/scrambled = {} / {} >= 1.45x",
                    mins_ns[5], mins_ns[2]
                ),
            );
            // - sawtooth/asc < 1.55: rejects 29cc7ed indirect sort (1.87–2.51x) and unbucketed multi-run sorts.
            guards.check(
                mins_ns[6].saturating_mul(100) < mins_ns[0].saturating_mul(155),
                format_args!(
                    "R17-P03 ratio guard: sawtooth/asc = {} / {} >= 1.55x",
                    mins_ns[6], mins_ns[0]
                ),
            );
            // - ladder2048/asc < 1.55: rejects 29cc7ed indirect sort.
            guards.check(
                mins_ns[7].saturating_mul(100) < mins_ns[0].saturating_mul(155),
                format_args!(
                    "R17-P03 ratio guard: ladder2048/asc = {} / {} >= 1.55x",
                    mins_ns[7], mins_ns[0]
                ),
            );
            // - near_asc_tail/asc < 1.30: catches #180 (PR #178 indirect sort at ~1.48x) and 29cc7ed (~1.48x).
            guards.check(
                mins_ns[8].saturating_mul(100) < mins_ns[0].saturating_mul(130),
                format_args!(
                    "R18-02/R18-05 ratio guard: near_asc_tail/asc = {} / {} >= 1.30x",
                    mins_ns[8], mins_ns[0]
                ),
            );
            // - teeth_t2/asc < 1.30: verifies N19-P01 2-way streaming run-merge into AVL beats sample sort.
            guards.check(
                mins_ns[9].saturating_mul(100) < mins_ns[0].saturating_mul(130),
                format_args!(
                    "N19-P01 ratio guard: teeth_t2/asc = {} / {} >= 1.30x",
                    mins_ns[9], mins_ns[0]
                ),
            );
            // - blocks2/asc < 1.25 (rotate fast path is pinned deterministically in unit tests via rotate_fast_path_hits == 1).
            guards.check(
                mins_ns[10].saturating_mul(100) < mins_ns[0].saturating_mul(125),
                format_args!(
                    "N19-P01 ratio guard: blocks2/asc = {} / {} >= 1.25x",
                    mins_ns[10], mins_ns[0]
                ),
            );
            // - #193 guards: near-disjoint overlapping blocks, long1+short32x9 (> 256 short keys), and disp4 stay on k-way (< 1.25x asc).
            for (idx, label) in [
                (15_usize, "blocksov8"),
                (16_usize, "long1short32x9"),
                (17_usize, "disp4"),
            ] {
                guards.check(
                    mins_ns[idx].saturating_mul(100) < mins_ns[0].saturating_mul(125),
                    format_args!(
                        "#193 ratio guard: {label}/asc = {} / {} >= 1.25x",
                        mins_ns[idx], mins_ns[0]
                    ),
                );
            }
            // - lowtail65/asc < 1.30: verifies N19-P01 k-way streaming run-merge into AVL.
            guards.check(
                mins_ns[11].saturating_mul(100) < mins_ns[0].saturating_mul(130),
                format_args!(
                    "N19-P01 ratio guard: lowtail65/asc = {} / {} >= 1.30x",
                    mins_ns[11], mins_ns[0]
                ),
            );
            // - R20-04: teeth8, teeth16, long16short48 abort k-way early (`kway_merge_aborts == 1`,
            //   `kway_merge_hits == 0` pinned in `src/incremental.rs` unit tests, catching `mutK17`)
            //   and stay near scrambled (< 1.15x; on Apple Silicon M4 teeth16/scrambled is ~1.04x-1.05x
            //   even at baseline with 0 k-way steps).
            for (idx, label) in [
                (12_usize, "teeth8"),
                (13, "teeth16"),
                (14, "long16short48"),
                (18, "randruns_8"),
                (19, "randruns_16"),
            ] {
                guards.check(
                    mins_ns[idx].saturating_mul(100) < mins_ns[2].saturating_mul(115),
                    format_args!(
                        "R20-04/R22-01 ratio guard: {label}/scrambled = {} / {} >= 1.15x",
                        mins_ns[idx], mins_ns[2]
                    ),
                );
            }
            guards.check(
                mins_ns[20].saturating_mul(100) < mins_ns[2].saturating_mul(105),
                format_args!(
                    "R22-02 ratio guard: lateabort_74_16/scrambled = {} / {} >= 1.05x",
                    mins_ns[20], mins_ns[2]
                ),
            );
        });
    }
}

#[test]
fn issue171_r17_01_100k_adversarial_and_periodic_first_top_cancel() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let k = 100_000_usize;

    let sample_sort_mix64 = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };

    // 1. Strided multi-level adversaries simulating both `dc102a2`'s `(i * len) / s` sampler
    //    (s = min(len, 2_048), target_buckets = 8..=64 for len <= 65_536 else 256) and the current
    //    `sample_sort_target_buckets` formula.
    let build_strided_adv_ranks = |n: usize, dc102a2_mode: bool| -> Vec<usize> {
        let mut ranks = vec![usize::MAX; n];
        let mut cur: Vec<usize> = (0..n).collect();
        let mut hi_rank = n;
        while cur.len() > 8_192 {
            let len = cur.len();
            let (target_buckets, s) = if dc102a2_mode {
                let tb = if len <= 65_536 {
                    (len / 2_048).clamp(8, 64)
                } else {
                    256
                };
                (tb, len.min(2_048))
            } else {
                let tb = len.div_ceil(2_048).next_power_of_two().clamp(8, 256);
                (tb, len.min(tb.saturating_mul(8).min(2_048)))
            };
            let cut = s / target_buckets;
            let count = s - cut;
            let mut is_top = vec![false; len];
            for (assign, i) in (hi_rank - count..).zip(cut..s) {
                let pos = (i * len) / s;
                is_top[pos] = true;
                ranks[cur[pos]] = assign;
            }
            hi_rank -= count;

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
    };

    // 2. Hashed single-level fixed-seed SplitMix64 adversary (`seed_salt = 0, seed_counter = 1`, `depth = 0`).
    let mark_of_sparse = |r: usize| 1_000 + (r as u128) * 1_000_000;
    let build_hashed_adv_ranks_single = |n: usize, seed_counter: u64| -> Vec<usize> {
        let mut ranks = vec![usize::MAX; n];
        let mut cur: Vec<usize> = (0..n).collect();
        let mut hi_rank = n;
        let cur_min_mark = mark_of_sparse(0);
        let cur_max_mark = mark_of_sparse(n - 1);
        let target_buckets = n.div_ceil(2_048).next_power_of_two().clamp(8, 256);
        let s = n.min(target_buckets.saturating_mul(8).min(2_048));
        let seed: u64 = (n as u64)
            ^ (0_u64).rotate_left(17)
            ^ (0_u64).rotate_left(33)
            ^ (cur_min_mark as u64).rotate_left(7)
            ^ (cur_max_mark as u64).rotate_left(41)
            ^ seed_counter.rotate_left(23);
        let mut newly_sampled = Vec::with_capacity(s);
        for i in 0..s {
            let pos = (((sample_sort_mix64(seed.wrapping_add(i as u64)) as u128) * (n as u128))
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

    // 3. Hashed multi-level SplitMix64 adversary built for `seed_salt = 0, seed_counter = 1`
    // (fails a guard-removed unsalted mutant at ~7x vs shuffled).
    let build_hashed_adv_ranks_multi = |n: usize, seed_counter: u64| -> Vec<usize> {
        let mut ranks = vec![usize::MAX; n];
        let mut cur: Vec<usize> = (0..n).collect();
        let mut hi_rank = n;
        let cur_min_mark = mark_of_sparse(0);
        let mut cur_max_mark = mark_of_sparse(n - 1);
        let mut depth = 0_u8;
        let mut retried = false;
        while cur.len() > 8_192 {
            let len = cur.len();
            let target_buckets = len.div_ceil(2_048).next_power_of_two().clamp(8, 256);
            let s = len.min(target_buckets.saturating_mul(8).min(2_048));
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
                let pos = (((sample_sort_mix64(seed.wrapping_add(i as u64)) as u128)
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
                .map(|&pos| mark_of_sparse(ranks[cur[pos]]))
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
                let in_b0 =
                    ranks[orig] == usize::MAX || mark_of_sparse(ranks[orig]) < splitter_0_mark;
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

    let shuffled_ranks = {
        let mut v: Vec<usize> = (0..k).collect();
        for i in (1..k).rev() {
            let j = (sample_sort_mix64(i as u64 ^ 0x517C_C1B7_2722_0A95) as usize) % (i + 1);
            v.swap(i, j);
        }
        v
    };
    let strided_dc102a2_ranks = build_strided_adv_ranks(k, true);
    let strided_current_ranks = build_strided_adv_ranks(k, false);
    let hashed_single_ranks = build_hashed_adv_ranks_single(k, 1);
    let hashed_multi_ranks = build_hashed_adv_ranks_multi(k, 1);
    let p_ladder = 488_usize;

    // Reverse insertion order so the LIFO resting list presents the exact crafted order to
    // materialize, and append ONE extra `top_ord` (`mark = max_mark + 1`) at the end (LIFO head)
    // so `remove_order(&top_ord)` leaves the exact k-element sequence untouched.
    let build_sparse_orders_with_top =
        |ranks: &[usize]| -> (Vec<RestingOrderExposure>, RestingOrderExposure) {
            let mut orders: Vec<RestingOrderExposure> = ranks
                .iter()
                .rev()
                .map(|&r| make_resting(0, Side::Buy, 1, 90, mark_of_sparse(r), ft, &ZeroFeeModel))
                .collect();
            let max_m = orders.iter().map(|o| o.mark_price_ticks).max().unwrap();
            let top_ord = make_resting(0, Side::Buy, 1, 90, max_m + 1, ft, &ZeroFeeModel);
            orders.push(top_ord);
            (orders, top_ord)
        };

    let (shuffled_orders, shuffled_top) = build_sparse_orders_with_top(&shuffled_ranks);
    let (strided_dc102a2_orders, strided_dc102a2_top) =
        build_sparse_orders_with_top(&strided_dc102a2_ranks);
    let (strided_current_orders, strided_current_top) =
        build_sparse_orders_with_top(&strided_current_ranks);
    let (hashed_single_orders, hashed_single_top) =
        build_sparse_orders_with_top(&hashed_single_ranks);
    let (hashed_multi_orders, hashed_multi_top) = build_sparse_orders_with_top(&hashed_multi_ranks);
    let periodic_ranks: Vec<usize> = (0..k)
        .map(|i| (i % p_ladder) * (k / p_ladder + 1) + i / p_ladder)
        .collect();
    let (periodic_orders, periodic_top) = build_sparse_orders_with_top(&periodic_ranks);

    let patterns: [(&str, &Vec<RestingOrderExposure>, RestingOrderExposure); 6] = [
        ("shuffled_sparse", &shuffled_orders, shuffled_top),
        (
            "adv_strided_dc102a2",
            &strided_dc102a2_orders,
            strided_dc102a2_top,
        ),
        (
            "adv_hashed_single",
            &hashed_single_orders,
            hashed_single_top,
        ),
        ("periodic_sparse", &periodic_orders, periodic_top),
        ("adv_hashed_multi", &hashed_multi_orders, hashed_multi_top),
        (
            "adv_strided_current",
            &strided_current_orders,
            strided_current_top,
        ),
    ];

    let mut cache = IncrementalAccountCache::new(AccountId(10), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity(k + 8);
    let mut fresh = IncrementalAccountCache::new(AccountId(11), sem, ft, tiers.clone()).unwrap();
    fresh.reserve_resting_capacity(k + 8);

    let mut ver = 1_u64;
    // indices: 0=shuffled, 1=adv_strided_dc102a2, 2=adv_hashed_single, 3=periodic_sparse, 4=adv_hashed_multi, 5=adv_strided_current
    let mut mins_ns = [u128::MAX; 6];

    for (idx, (label, orders, top_ord)) in patterns.iter().enumerate() {
        let mut sorted_marks: Vec<u128> = orders.iter().map(|o| o.mark_price_ticks).collect();
        sorted_marks.sort_unstable();
        let second_top_mark = sorted_marks[sorted_marks.len() - 2];
        let remaining = &orders[..orders.len() - 1];

        // Warmup & exact parity check (runs in both debug and release).
        ver = ver.wrapping_add(1);
        let mut fresh_seeded;
        let target_cache = if idx == 2 || idx == 4 {
            fresh_seeded =
                IncrementalAccountCache::new(AccountId(12 + idx as u64), sem, ft, tiers.clone())
                    .unwrap();
            fresh_seeded.reserve_resting_capacity(k + 8);
            &mut fresh_seeded
        } else {
            &mut cache
        };
        target_cache.rebuild(&[], orders, ver);
        target_cache.remove_order(top_ord).unwrap();
        fresh.rebuild(&[], remaining, ver);
        let cand = perp_cand(0, Side::Buy, 1, 90, second_top_mark);
        assert_eq!(
            target_cache
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            "R17-01/R18-01 parity mismatch on {label}"
        );
    }

    #[cfg(not(debug_assertions))]
    {
        let _perf_guard = perf_write_guard();
        for sample in 0..7_usize {
            for (idx, (_, orders, top_ord)) in patterns.iter().enumerate() {
                ver = ver.wrapping_add(1);
                if idx == 2 || idx == 4 {
                    // Fresh reserved cache per timed sample so `seed_counter == 1` genuinely
                    // matches the adversary's prediction, proving per-cache `seed_salt` defeats it.
                    let mut seeded_cache = IncrementalAccountCache::new(
                        AccountId(100 + (sample as u64) * 10 + (idx as u64)),
                        sem,
                        ft,
                        tiers.clone(),
                    )
                    .unwrap();
                    seeded_cache.reserve_resting_capacity(k + 8);
                    seeded_cache.rebuild(&[], orders, ver);
                    let t0 = Instant::now();
                    seeded_cache.remove_order(top_ord).unwrap();
                    let dt = t0.elapsed().as_nanos();
                    mins_ns[idx] = mins_ns[idx].min(dt);
                } else {
                    cache.rebuild(&[], orders, ver);
                    let t0 = Instant::now();
                    cache.remove_order(top_ord).unwrap();
                    let dt = t0.elapsed().as_nanos();
                    mins_ns[idx] = mins_ns[idx].min(dt);
                }
            }
        }
        eprintln!(
            "R17-01/R18-01/R19-P03/R21-06 100k first-top-cancel mins (ns): shuffled={}, adv_strided_dc102a2={}, adv_strided_current={}, adv_hashed_single={}, adv_hashed_multi={}, periodic_sparse={}",
            mins_ns[0], mins_ns[1], mins_ns[5], mins_ns[2], mins_ns[4], mins_ns[3]
        );
        // Compare against `shuffled_min` of the exact same keys:
        // - adv_strided_dc102a2/shuffled < 2.50x: rejects dc102a2 (~14.4 ms / 5.3x vs shuffled).
        // - adv_strided_current/shuffled < 2.50x: rejects current-sampler strided adversaries.
        // - adv_hashed_single/shuffled < 1.60x: per-cache `seed_salt` defeats fixed-seed adversary.
        // - adv_hashed_multi/shuffled < 1.60x: per-cache `seed_salt` defeats multi-level fixed-seed adversary (~7x if unsalted & unguarded).
        // - periodic_sparse/shuffled < 1.75x: ensures periodic ladders stay near shuffled cost.
        for (idx, label, max_pct) in [
            (1_usize, "adv_strided_dc102a2", 250_u128),
            (5_usize, "adv_strided_current", 250_u128),
            (2_usize, "adv_hashed_single", 160_u128),
            (4_usize, "adv_hashed_multi", 160_u128),
            (3_usize, "periodic_sparse", 175_u128),
        ] {
            assert!(
                mins_ns[idx].saturating_mul(100) < mins_ns[0].saturating_mul(max_pct),
                "R18-01/R19-P03 ratio guard: {label}/shuffled = {} / {} >= {:.2}x",
                mins_ns[idx],
                mins_ns[0],
                max_pct as f64 / 100.0
            );
        }
    }
    #[cfg(debug_assertions)]
    {
        let _ = &mut mins_ns;
    }
}

#[test]
fn issue179_r18_04_dense_u128_max_no_overflow() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    // Scale contract_den so `evaluate_cached` succeeds without notional overflow even at u128::MAX marks.
    let den = 1_000_000_000_000_000_000_000_000_000_000_000_u128;
    let mk_ord = |mark: u128, index: u128| -> RestingOrderExposure {
        let limit = mark - 10;
        let (fl, rl, res, _, _) = compute_order_risk_terms(
            InstrumentId(0),
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            1,
            limit,
            mark,
            index,
            1,
            1,
            den,
            1,
            ft,
            &ZeroFeeModel,
        )
        .unwrap();
        RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: den,
            tick_size: 1,
            frag_loss_quanta: fl,
            raw_loss_quanta: rl,
            res_excluded: false,
            res_quanta: res,
        }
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

            let mut cache =
                IncrementalAccountCache::new(AccountId(179), sem, ft, tiers.clone()).unwrap();
            cache.reserve_resting_capacity(d + 8);
            cache.rebuild(&[], &orders, 1);

            // Must not panic with u128 addition overflow on dense shift-bucket path.
            cache.remove_order(&top_ord).unwrap();

            let mut remaining = orders[..d].to_vec();
            remaining.sort_by_key(|o| (o.mark_price_ticks, o.index_price_ticks));
            let top_after = remaining.last().unwrap().mark_price_ticks;
            let mut fresh =
                IncrementalAccountCache::new(AccountId(180), sem, ft, tiers.clone()).unwrap();
            fresh.rebuild(&[], &remaining, 1);
            let mut cand = perp_cand(0, Side::Buy, 1, top_after - 10, top_after);
            cand.contract_den = den;
            assert_eq!(
                cache.evaluate_cached(100_000_000, &cand, &ZeroFeeModel),
                fresh.evaluate_cached(100_000_000, &cand, &ZeroFeeModel),
                "R18-04 parity after top cancel (d={d}, index_eq_mark={index_eq_mark})"
            );

            // 200 descending cancels followed by exact parity check against fresh rebuild.
            for _ in 0..200 {
                let rm = remaining.pop().unwrap();
                cache.remove_order(&rm).unwrap();
            }
            let next_top = remaining.last().unwrap().mark_price_ticks;
            fresh.rebuild(&[], &remaining, 2);
            let mut cand2 = perp_cand(0, Side::Buy, 1, next_top - 10, next_top);
            cand2.contract_den = den;
            assert_eq!(
                cache.evaluate_cached(100_000_000, &cand2, &ZeroFeeModel),
                fresh.evaluate_cached(100_000_000, &cand2, &ZeroFeeModel),
                "R18-04 parity after 200 descending cancels (d={d}, index_eq_mark={index_eq_mark})"
            );
        }
    }
}

#[test]
fn issue160_r14_03_z1_z3_z4_position_close_transitions_and_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let k_uniform = 20_000_usize;
    let cycles = 51_usize;

    let uniform: Vec<RestingOrderExposure> = (0..k_uniform)
        .map(|i| make_resting(0, Side::Buy, 1 + (i as u64), 90, 100, ft, &ZeroFeeModel))
        .collect();

    // Z1: pos_count == 0 uniform line + working X (sell) and Y (buy) orders.
    // Cycle: on_fill(Y) [q: 0 -> +1] -> apply(quote@101..107 while q != 0)
    //     -> on_fill(X) [q: +1 -> 0 closing fill while quote is still resting] -> remove_order(quote).
    let x0 = make_resting(0, Side::Sell, 1_000_000_000, 200, 100, ft, &ZeroFeeModel);
    let y0 = make_resting(0, Side::Buy, 1_000_000_000, 95, 100, ft, &ZeroFeeModel);
    let mut z1_init = uniform.clone();
    z1_init.push(x0);
    z1_init.push(y0);

    for reserved in [true, false] {
        let mut c = IncrementalAccountCache::new(AccountId(10), sem, ft, tiers.clone()).unwrap();
        if reserved {
            c.reserve_resting_capacity_with_mark_pairs(k_uniform + 16, 16);
        }
        c.rebuild(&[], &z1_init, 1);
        let mut truth =
            IncrementalAccountCache::new(AccountId(11), sem, ft, tiers.clone()).unwrap();

        let (mut x, mut y) = (x0, y0);
        let mut close_ns = Vec::with_capacity(cycles);
        for t in 0..cycles {
            let quote = make_resting(
                0,
                Side::Sell,
                5,
                300,
                101 + ((t as u128) % 7),
                ft,
                &ZeroFeeModel,
            );
            let mut ny = y;
            ny.qty_lots -= 1;
            c.on_fill(&y, Some(&ny), 1).unwrap();
            y = ny;

            c.apply_order(&quote).unwrap();

            let mut nx = x;
            nx.qty_lots -= 1;
            {
                #[cfg(not(debug_assertions))]
                let _perf_guard = perf_write_guard();
                let t0 = Instant::now();
                c.on_fill(&x, Some(&nx), 1).unwrap();
                close_ns.push(t0.elapsed().as_nanos());
            }
            x = nx;

            if t == 0 || t + 1 == cycles {
                let mut snap = uniform.clone();
                snap.push(x);
                snap.push(y);
                snap.push(quote);
                truth.rebuild(&[], &snap, (t as u64) * 2 + 1);
                let cand = perp_cand(0, Side::Buy, 1, 95, quote.mark_price_ticks);
                assert_eq!(
                    c.evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    truth
                        .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap()
                );
            }

            c.remove_order(&quote).unwrap();
            if t == 0 || t + 1 == cycles {
                let mut snap = uniform.clone();
                snap.push(x);
                snap.push(y);
                truth.rebuild(&[], &snap, (t as u64) * 2 + 2);
                let cand = perp_cand(0, Side::Buy, 1, 95, 100);
                assert_eq!(
                    c.evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    truth
                        .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap()
                );
            }
        }
        close_ns.sort_unstable();
        let med_close = close_ns[cycles / 2];
        let max_close = *close_ns.last().unwrap();
        eprintln!(
            "R14-03 Z1 (reserved={reserved}, K={k_uniform}): closing_fill median={med_close} ns, max={max_close} ns"
        );
        #[cfg(not(debug_assertions))]
        assert!(
            med_close < 5_000,
            "Z1 closing fill (reserved={reserved}) median {med_close} ns (expected O(1) < 5_000 ns)"
        );
    }

    // Z3: remove_position after a quote placed while positioned on a uniform line.
    let pos_z3 = perp_pos(0, 10, 100);
    for reserved in [true, false] {
        let mut c = IncrementalAccountCache::new(AccountId(12), sem, ft, tiers.clone()).unwrap();
        if reserved {
            c.reserve_resting_capacity_with_mark_pairs(k_uniform + 16, 16);
        }
        c.rebuild(&[], &uniform, 1);
        let mut truth =
            IncrementalAccountCache::new(AccountId(13), sem, ft, tiers.clone()).unwrap();

        let mut remove_pos_ns = Vec::with_capacity(cycles);
        for t in 0..cycles {
            let quote = make_resting(
                0,
                Side::Sell,
                5,
                300,
                101 + ((t as u128) % 7),
                ft,
                &ZeroFeeModel,
            );
            c.on_position_entry(&pos_z3).unwrap();
            c.apply_order(&quote).unwrap();

            {
                #[cfg(not(debug_assertions))]
                let _perf_guard = perf_write_guard();
                let t0 = Instant::now();
                c.remove_position(InstrumentId(0)).unwrap();
                remove_pos_ns.push(t0.elapsed().as_nanos());
            }

            if t == 0 || t + 1 == cycles {
                let mut snap = uniform.clone();
                snap.push(quote);
                truth.rebuild(&[], &snap, (t as u64) * 2 + 1);
                let cand = perp_cand(0, Side::Buy, 1, 95, quote.mark_price_ticks);
                assert_eq!(
                    c.evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    truth
                        .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap()
                );
            }

            c.remove_order(&quote).unwrap();
            if t == 0 || t + 1 == cycles {
                truth.rebuild(&[], &uniform, (t as u64) * 2 + 2);
                let cand = perp_cand(0, Side::Buy, 1, 95, 100);
                assert_eq!(
                    c.evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    truth
                        .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                        .unwrap()
                );
            }
        }
        remove_pos_ns.sort_unstable();
        let med_rp = remove_pos_ns[cycles / 2];
        let max_rp = *remove_pos_ns.last().unwrap();
        eprintln!(
            "R14-03 Z3 (reserved={reserved}, K={k_uniform}): remove_position median={med_rp} ns, max={max_rp} ns"
        );
        #[cfg(not(debug_assertions))]
        assert!(
            med_rp < 5_000,
            "Z3 remove_position (reserved={reserved}) median {med_rp} ns (expected O(1) < 5_000 ns)"
        );
    }

    // Z4: Q6 falling-mark churn WITH a position, then anchor cancel, remove_position, and next top cancel.
    let k_z4 = 50_000_usize;
    let churn_z4 = 4 * k_z4;
    let anchor_z4 = make_resting(0, Side::Buy, 1, 90, 10_000_000, ft, &ZeroFeeModel);
    let pos_z4 = [perp_pos(0, 10, 100)];
    let z4_iters = if cfg!(debug_assertions) {
        1_usize
    } else {
        5_usize
    };
    let z4_warmups = if cfg!(debug_assertions) {
        0_usize
    } else {
        1_usize
    };
    for reserved in [true, false] {
        let run_z4_once = |seed: u64| -> (
            u128,
            u128,
            u128,
            IncrementalAccountCache,
            Vec<RestingOrderExposure>,
        ) {
            let mut m = 5_000_000_u128;
            let mut qty = 2_u64;
            let mut live: Vec<RestingOrderExposure> = (0..k_z4)
                .map(|_| {
                    let ord = make_resting(0, Side::Buy, qty, 90, m, ft, &ZeroFeeModel);
                    qty += 1;
                    ord
                })
                .collect();

            let mut c =
                IncrementalAccountCache::new(AccountId(14), sem, ft, tiers.clone()).unwrap();
            if reserved {
                c.reserve_resting_capacity(k_z4 + 16);
            }
            c.rebuild(&pos_z4, &live, 1);
            c.apply_order(&anchor_z4).unwrap();

            let mut s = seed;
            for _ in 0..churn_z4 {
                s = s
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                m -= 1;
                let idx = ((s >> 20) as usize) % live.len();
                let old = live[idx];
                let next_ord = make_resting(0, Side::Buy, qty, 90, m, ft, &ZeroFeeModel);
                qty += 1;
                c.remove_order(&old).unwrap();
                c.apply_order(&next_ord).unwrap();
                live[idx] = next_ord;
            }

            let mut best_i = 0_usize;
            for (i, ord) in live.iter().enumerate().skip(1) {
                if (ord.mark_price_ticks, ord.qty_lots)
                    > (live[best_i].mark_price_ticks, live[best_i].qty_lots)
                {
                    best_i = i;
                }
            }
            let best_ord = live.swap_remove(best_i);

            let (anchor_ns, rp_ns, next_top_ns) = {
                #[cfg(not(debug_assertions))]
                let _perf_guard = perf_write_guard();
                let t_anchor = Instant::now();
                c.remove_order(&anchor_z4).unwrap();
                let anchor_ns = t_anchor.elapsed().as_nanos();

                let t_rp = Instant::now();
                c.remove_position(InstrumentId(0)).unwrap();
                let rp_ns = t_rp.elapsed().as_nanos();

                let t_next = Instant::now();
                c.remove_order(&best_ord).unwrap();
                let next_top_ns = t_next.elapsed().as_nanos();
                (anchor_ns, rp_ns, next_top_ns)
            };
            (anchor_ns, rp_ns, next_top_ns, c, live)
        };

        for w in 0..z4_warmups {
            let _ = run_z4_once(101 + (w as u64));
        }

        let mut anchor_samples = Vec::with_capacity(z4_iters);
        let mut rp_samples = Vec::with_capacity(z4_iters);
        let mut next_top_samples = Vec::with_capacity(z4_iters);
        let mut final_state = None;
        for iter in 0..z4_iters {
            let (a_ns, r_ns, n_ns, c_done, live_done) = run_z4_once(7 + (iter as u64));
            anchor_samples.push(a_ns);
            rp_samples.push(r_ns);
            next_top_samples.push(n_ns);
            final_state = Some((c_done, live_done));
        }
        anchor_samples.sort_unstable();
        rp_samples.sort_unstable();
        next_top_samples.sort_unstable();
        let med = z4_iters / 2;
        let anchor_ns = anchor_samples[med];
        let rp_ns = rp_samples[med];
        let next_top_ns = next_top_samples[med];
        let (mut c, live) = final_state.unwrap();

        eprintln!(
            "R14-03 Z4 (reserved={reserved}, K={k_z4}, churn={churn_z4}, iters={z4_iters}): anchor_cancel={anchor_ns} ns, remove_position={rp_ns} ns, next_top_cancel={next_top_ns} ns"
        );
        #[cfg(not(debug_assertions))]
        {
            assert!(
                anchor_ns < 50_000,
                "Z4 anchor_cancel (reserved={reserved}) median took {anchor_ns} ns"
            );
            assert!(
                rp_ns < 50_000,
                "Z4 remove_position (reserved={reserved}) median took {rp_ns} ns"
            );
            assert!(
                next_top_ns < 50_000,
                "Z4 next_top_cancel (reserved={reserved}) median took {next_top_ns} ns"
            );
        }

        let mut fresh =
            IncrementalAccountCache::new(AccountId(15), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], &live, 1);
        let cand = perp_cand(0, Side::Buy, 1, 95, 5_000_000);
        assert_eq!(
            c.evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(1_000_000_000, &cand, &ZeroFeeModel)
                .unwrap()
        );
    }
}

#[test]
fn issue168_r16_02_small_thread_stack_materialize_no_overflow() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };

    #[cfg(not(debug_assertions))]
    let cases: &[(usize, &[usize])] = &[
        (1_000, &[16 * 1024, 32 * 1024, 64 * 1024, 96 * 1024]),
        (10_000, &[16 * 1024, 32 * 1024]),
    ];
    #[cfg(debug_assertions)]
    let cases: &[(usize, &[usize])] = &[
        (1_000, &[32 * 1024, 64 * 1024, 96 * 1024]),
        (10_000, &[32 * 1024, 48 * 1024, 64 * 1024, 96 * 1024]),
    ];

    for &(d, stack_sizes) in cases {
        for pattern in 0..5_u8 {
            let mut orders: Vec<RestingOrderExposure> = (0..d)
                .map(|i| {
                    let mark = match pattern {
                        0 => 100 + (((i.wrapping_mul(7_919)) % d) as u128),
                        1 => {
                            if i == 0 {
                                1
                            } else {
                                (1_u128 << 43) + (((i.wrapping_mul(7_919)) % d) as u128)
                            }
                        }
                        2 => {
                            let hi = u128::from(splitmix((i * 2) as u64) & ((1_u64 << 32) - 1));
                            let lo = u128::from(splitmix((i * 2 + 1) as u64));
                            100 + ((hi << 64) | lo)
                        }
                        3 => {
                            // 16-way k-way merge (triggers precheck/early abort).
                            let t = 16_usize;
                            let per = (d / t).max(1);
                            let r = (i / per).min(t - 1);
                            let lvl = i - r * per;
                            100 + (lvl * t + r) as u128
                        }
                        _ => {
                            // Suffix-abort k-way merge (60% ascending prefix + 40% 16-way teeth).
                            let prefix = (d * 60) / 100;
                            if i < prefix {
                                100 + (i as u128)
                            } else {
                                let rem_i = i - prefix;
                                let t = 16_usize;
                                let per = ((d - prefix) / t).max(1);
                                let r = (rem_i / per).min(t - 1);
                                let lvl = rem_i - r * per;
                                100 + (prefix + lvl * t + r) as u128
                            }
                        }
                    };
                    make_resting(0, Side::Buy, 1, 80, mark, ft, &ZeroFeeModel)
                })
                .collect();
            let unique_top = match pattern {
                0 | 3 | 4 => make_resting(
                    0,
                    Side::Buy,
                    1,
                    80,
                    100 + (d as u128) * 16,
                    ft,
                    &ZeroFeeModel,
                ),
                1 => make_resting(
                    0,
                    Side::Buy,
                    1,
                    80,
                    (1_u128 << 43) + (d as u128),
                    ft,
                    &ZeroFeeModel,
                ),
                _ => make_resting(0, Side::Buy, 1, 80, 1_u128 << 97, ft, &ZeroFeeModel),
            };
            orders.push(unique_top);
            let remaining: Vec<RestingOrderExposure> = orders[..d].to_vec();
            let next_top = remaining.iter().map(|o| o.mark_price_ticks).max().unwrap();

            let mut fresh =
                IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
            fresh.rebuild(&[], &remaining, 1);
            let cand = perp_cand(0, Side::Buy, 1, 90, next_top);
            let expected = fresh
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap();

            for &stack_bytes in stack_sizes {
                for reserved in [true, false] {
                    let orders_clone = orders.clone();
                    let tiers_clone = tiers.clone();
                    let handle = std::thread::Builder::new()
                        .name(format!(
                            "r16-02-d{d}-stack-{stack_bytes}-pat-{pattern}-res-{reserved}"
                        ))
                        .stack_size(stack_bytes)
                        .spawn(move || {
                            let mut cache =
                                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers_clone)
                                    .unwrap();
                            if reserved {
                                cache.reserve_resting_capacity(d + 16);
                            }
                            cache.rebuild(&[], &orders_clone, 1);
                            cache.remove_order(&unique_top).unwrap();
                            cache
                                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                                .unwrap()
                        })
                        .unwrap();
                    let got = handle.join().unwrap_or_else(|_| {
                        panic!(
                            "worker thread panicked/overflowed at d={d}, stack={stack_bytes}, pattern={pattern}, reserved={reserved}"
                        )
                    });
                    assert_eq!(
                        got, expected,
                        "oracle parity mismatch at d={d}, stack={stack_bytes}, pattern={pattern}, reserved={reserved}"
                    );
                }
            }
        }
    }
}

#[test]
fn issue174_r17_p01_sparse_multiline_on_mark_with_losses_no_sweep_regression() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;

    #[cfg(not(debug_assertions))]
    let (d0_below, d0_above, n1, reserve_cap, samples): (usize, usize, usize, usize, usize) =
        (128_000, 140_000, 500_000, 1_000_000, 5);
    #[cfg(debug_assertions)]
    let (d0_below, d0_above, n1, reserve_cap, samples): (usize, usize, usize, usize, usize) =
        (1_280, 1_400, 5_000, 10_000, 1);

    let pos = [perp_pos(0, 10, 100), perp_pos(1, 10, 200)];
    let base_orders = [
        make_resting(0, Side::Buy, 1, 90, 100, ft, &ZeroFeeModel),
        make_resting(1, Side::Buy, 1, 90, 200, ft, &ZeroFeeModel),
    ];

    let measure_d0 = |d0: usize| -> u128 {
        let mut template =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        template.reserve_resting_capacity(reserve_cap);
        template.rebuild(&pos, &base_orders, 1);
        for i in 1..d0 {
            let ord = make_resting(0, Side::Buy, 1, 90, 100 + (i as u128), ft, &ZeroFeeModel);
            template.apply_order(&ord).unwrap();
        }
        for i in 1..n1 {
            let ord = make_resting(1, Side::Buy, 1, 90, 200 + (i as u128), ft, &ZeroFeeModel);
            template.apply_order(&ord).unwrap();
        }

        // Verify parity against a fresh rebuild after syncing line 0 to mark 100.
        let mut work = template.clone();
        work.on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        let mut synced_orders: Vec<RestingOrderExposure> = (0..d0)
            .map(|_| make_resting(0, Side::Buy, 1, 90, 100, ft, &ZeroFeeModel))
            .collect();
        for i in 0..n1 {
            synced_orders.push(make_resting(
                1,
                Side::Buy,
                1,
                90,
                200 + (i as u128),
                ft,
                &ZeroFeeModel,
            ));
        }
        let mut fresh = IncrementalAccountCache::new(AccountId(2), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&pos, &synced_orders, 1);
        let cand0 = perp_cand(0, Side::Buy, 1, 90, 100);
        let cand1 = perp_cand(1, Side::Buy, 1, 90, 200);
        assert_eq!(
            work.evaluate_cached(100_000_000, &cand0, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand0, &ZeroFeeModel)
                .unwrap()
        );
        assert_eq!(
            work.evaluate_cached(100_000_000, &cand1, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand1, &ZeroFeeModel)
                .unwrap()
        );

        #[cfg(not(debug_assertions))]
        let _perf_guard = perf_write_guard();
        let mut min_ns = u128::MAX;
        for _ in 0..samples {
            work.clone_from(&template);
            let t0 = Instant::now();
            work.on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
                .unwrap();
            min_ns = min_ns.min(t0.elapsed().as_nanos());
        }
        min_ns
    };

    let ns_below = measure_d0(d0_below);
    let ns_above = measure_d0(d0_above);
    eprintln!(
        "R17-P01 M2X sparse multi-line (N1={n1}, cap={reserve_cap}): D0={d0_below} min={ns_below} ns, D0={d0_above} min={ns_above} ns"
    );
    #[cfg(not(debug_assertions))]
    assert!(
        ns_above.saturating_mul(10) < ns_below.saturating_mul(18),
        "R17-P01 M2X regression: D0={d0_above} ({ns_above} ns) / D0={d0_below} ({ns_below} ns) >= 1.8x"
    );
}

#[test]
fn issue181_n18_p03_target_buckets_boundary_wide_u128_parity() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let den = 1_000_000_000_000_000_000_000_000_000_000_000_u128;
    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let mk_ord = |mark: u128, index: u128| -> RestingOrderExposure {
        let limit = mark - 10;
        let (fl, rl, res, _, _) = compute_order_risk_terms(
            InstrumentId(0),
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            1,
            limit,
            mark,
            index,
            1,
            1,
            den,
            1,
            ft,
            &ZeroFeeModel,
        )
        .unwrap();
        RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: index,
            lot_size: 1,
            contract_num: 1,
            contract_den: den,
            tick_size: 1,
            frag_loss_quanta: fl,
            raw_loss_quanta: rl,
            res_excluded: false,
            res_quanta: res,
        }
    };

    const SHAPES: [&str; 3] = ["u64range", "pair", "wide_u128"];
    const BOUNDARIES: [(usize, usize); 4] = [
        (8_192, 8_193),
        (16_384, 16_385),
        (32_768, 32_769),
        (65_536, 65_537),
    ];
    let mut timing_data: Vec<(
        &'static str,
        usize,
        Vec<RestingOrderExposure>,
        RestingOrderExposure,
    )> = Vec::with_capacity(SHAPES.len() * BOUNDARIES.len() * 2);

    for shape in SHAPES {
        for &(n_lo, n_hi) in &BOUNDARIES {
            for &d in &[n_lo, n_hi] {
                let mut orders: Vec<RestingOrderExposure> = (0..d)
                    .map(|i| match shape {
                        "u64range" => {
                            let m = 100 + u128::from(splitmix(i as u64) & ((1_u64 << 40) - 1));
                            mk_ord(m, m)
                        }
                        "pair" => {
                            let m = 100 + u128::from(splitmix(i as u64) & ((1_u64 << 40) - 1));
                            let idx = 100
                                + u128::from(
                                    splitmix((i as u64) ^ 0x5555_AAAA) & ((1_u64 << 40) - 1),
                                );
                            mk_ord(m, idx)
                        }
                        _ => {
                            let hi = u128::from(
                                splitmix((i as u64) ^ 0x1111_2222) & ((1_u64 << 36) - 1),
                            );
                            let lo = u128::from(splitmix((i as u64) ^ 0x3333_4444));
                            let m = 1_000 + ((hi << 64) | lo);
                            mk_ord(m, m)
                        }
                    })
                    .collect();
                let top_mark = if shape == "wide_u128" {
                    (1_u128 << 101) + 999
                } else {
                    (1_u128 << 41) + 999
                };
                let top_ord = mk_ord(top_mark, top_mark);
                orders.push(top_ord);

                let mut cache =
                    IncrementalAccountCache::new(AccountId(181), sem, ft, tiers.clone()).unwrap();
                cache.reserve_resting_capacity(d + 8);
                cache.rebuild(&[], &orders, 1);
                cache.remove_order(&top_ord).unwrap();

                let remaining = &orders[..d];
                let next_top = remaining.iter().map(|o| o.mark_price_ticks).max().unwrap();
                let mut fresh =
                    IncrementalAccountCache::new(AccountId(182), sem, ft, tiers.clone()).unwrap();
                fresh.rebuild(&[], remaining, 1);
                let mut cand = perp_cand(0, Side::Buy, 1, next_top - 10, next_top);
                cand.contract_den = den;
                assert_eq!(
                    cache
                        .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    fresh
                        .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                        .unwrap(),
                    "N18-P03/R20-02 boundary parity mismatch shape={shape} d={d}"
                );
                timing_data.push((shape, d, orders, top_ord));
            }
        }
    }

    // Also check pair64 (64 distinct marks x 40-bit index) and pair64w (wide 2^94-spaced 64 marks x 40-bit index) at 65,536 -> 65,537.
    let mut pair64_boundary_data: Vec<(usize, Vec<RestingOrderExposure>, RestingOrderExposure)> =
        Vec::with_capacity(2);
    let mut pair64w_boundary_data: Vec<(usize, Vec<RestingOrderExposure>, RestingOrderExposure)> =
        Vec::with_capacity(2);
    for &d in &[65_536_usize, 65_537] {
        let mut orders: Vec<RestingOrderExposure> = (0..d)
            .map(|i| {
                let m = 100 + u128::from((i as u64) & 63);
                let idx =
                    100 + u128::from(splitmix((i as u64) ^ 0x5555_AAAA) & ((1_u64 << 40) - 1));
                mk_ord(m, idx)
            })
            .collect();
        let top_ord = mk_ord((1_u128 << 41) + 999, (1_u128 << 41) + 999);
        orders.push(top_ord);

        let mut cache =
            IncrementalAccountCache::new(AccountId(184), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(d + 8);
        cache.rebuild(&[], &orders, 1);
        cache.remove_order(&top_ord).unwrap();

        let remaining = &orders[..d];
        let next_top = remaining.iter().map(|o| o.mark_price_ticks).max().unwrap();
        let mut fresh =
            IncrementalAccountCache::new(AccountId(185), sem, ft, tiers.clone()).unwrap();
        fresh.rebuild(&[], remaining, 1);
        let mut cand = perp_cand(0, Side::Buy, 1, next_top - 10, next_top);
        cand.contract_den = den;
        assert_eq!(
            cache
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            fresh
                .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
                .unwrap(),
            "R21-N01 pair64 d={d} parity mismatch"
        );
        pair64_boundary_data.push((d, orders, top_ord));

        let mut w_orders: Vec<RestingOrderExposure> = (0..d)
            .map(|i| {
                let c = u128::from(splitmix((i as u64) ^ 0xABCD_1234) & 63);
                let m = 100 + (c << 94) + 7 * c;
                let idx =
                    100 + u128::from(splitmix((i as u64) ^ 0x5555_AAAA) & ((1_u64 << 40) - 1));
                mk_ord(m, idx)
            })
            .collect();
        let w_top_ord = mk_ord((1_u128 << 101) + 999, (1_u128 << 101) + 999);
        w_orders.push(w_top_ord);

        let mut w_cache =
            IncrementalAccountCache::new(AccountId(186), sem, ft, tiers.clone()).unwrap();
        w_cache.reserve_resting_capacity(d + 8);
        w_cache.rebuild(&[], &w_orders, 1);
        w_cache.remove_order(&w_top_ord).unwrap();

        let w_remaining = &w_orders[..d];
        let w_next_top = w_remaining
            .iter()
            .map(|o| o.mark_price_ticks)
            .max()
            .unwrap();
        let mut w_fresh =
            IncrementalAccountCache::new(AccountId(187), sem, ft, tiers.clone()).unwrap();
        w_fresh.rebuild(&[], w_remaining, 1);
        let mut w_cand = perp_cand(0, Side::Buy, 1, w_next_top - 10, w_next_top);
        w_cand.contract_den = den;
        assert_eq!(
            w_cache
                .evaluate_cached(100_000_000, &w_cand, &ZeroFeeModel)
                .unwrap(),
            w_fresh
                .evaluate_cached(100_000_000, &w_cand, &ZeroFeeModel)
                .unwrap(),
            "R22-P04 pair64w d={d} parity mismatch"
        );
        pair64w_boundary_data.push((d, w_orders, w_top_ord));
    }

    #[cfg(not(debug_assertions))]
    {
        let mut perf_cache =
            IncrementalAccountCache::new(AccountId(183), sem, ft, tiers.clone()).unwrap();
        perf_cache.reserve_resting_capacity(65_537 + 8);
        let mut ver = 1_u64;
        TimingGuards::run(|guards| {
            const SAMPLES: usize = 15;
            let mut samples_ns = vec![Vec::with_capacity(SAMPLES); timing_data.len()];
            let mut pair64_samples = [Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES)];
            let mut pair64w_samples = [Vec::with_capacity(SAMPLES), Vec::with_capacity(SAMPLES)];
            // Only the second of two identical cancels is timed. Otherwise n=8,192 always ran right
            // after a 65,537-order book had emptied the CPU caches, and n=8,193 right after n=8,192:
            // on Zen 3 that order alone made 8,192 look up to 1.5x slower.
            let mut first_cancel_ns =
                |orders: &[RestingOrderExposure], top_ord: &RestingOrderExposure| -> u128 {
                    let mut elapsed_ns = 0;
                    for _ in 0..2 {
                        ver = ver.wrapping_add(1);
                        perf_cache.rebuild(&[], orders, ver);
                        let start = Instant::now();
                        perf_cache.remove_order(top_ord).unwrap();
                        elapsed_ns = start.elapsed().as_nanos();
                    }
                    elapsed_ns
                };
            let _perf_guard = perf_write_guard();
            for _sample in 0..SAMPLES {
                for (idx, (_, _, orders, top_ord)) in timing_data.iter().enumerate() {
                    samples_ns[idx].push(first_cancel_ns(orders, top_ord));
                }
                for (p_idx, (_, orders, top_ord)) in pair64_boundary_data.iter().enumerate() {
                    pair64_samples[p_idx].push(first_cancel_ns(orders, top_ord));
                }
                for (p_idx, (_, orders, top_ord)) in pair64w_boundary_data.iter().enumerate() {
                    pair64w_samples[p_idx].push(first_cancel_ns(orders, top_ord));
                }
            }
            drop(_perf_guard);
            let medians_ns: Vec<u128> = samples_ns
                .into_iter()
                .map(|mut v| {
                    v.sort_unstable();
                    v[SAMPLES / 2]
                })
                .collect();
            pair64_samples[0].sort_unstable();
            pair64_samples[1].sort_unstable();
            let p64_lo = pair64_samples[0][SAMPLES / 2];
            let p64_hi = pair64_samples[1][SAMPLES / 2];
            pair64w_samples[0].sort_unstable();
            pair64w_samples[1].sort_unstable();
            let p64w_lo = pair64w_samples[0][SAMPLES / 2];
            let p64w_hi = pair64w_samples[1][SAMPLES / 2];

            for pair_idx in 0..(timing_data.len() / 2) {
                let i0 = pair_idx * 2;
                let i1 = i0 + 1;
                let (shape, n_lo, _, _) = timing_data[i0];
                let (_, n_hi, _, _) = timing_data[i1];
                let t_lo = medians_ns[i0];
                let t_hi = medians_ns[i1];
                let fwd_pct = (t_hi * 1000) / t_lo.max(1);
                let rev_pct = (t_lo * 1000) / t_hi.max(1);
                eprintln!(
                    "R20-02/R20-03/R21-04 boundary shape={shape} {n_lo}->{n_hi}: med_lo={t_lo} ns, med_hi={t_hi} ns, fwd={:.3}x, inv={:.3}x",
                    fwd_pct as f64 / 1000.0,
                    rev_pct as f64 / 1000.0
                );
                guards.check(
                    t_hi.saturating_mul(100) < t_lo.saturating_mul(125),
                    format_args!(
                        "R20-02/R20-03 forward cliff at shape={shape} {n_lo}->{n_hi}: t({n_hi})={t_hi} ns vs t({n_lo})={t_lo} ns"
                    ),
                );
                guards.check(
                    t_lo.saturating_mul(100) < t_hi.saturating_mul(125),
                    format_args!(
                        "R20-03/R21-04 inverted cliff at shape={shape} {n_lo}->{n_hi}: t({n_lo})={t_lo} ns vs t({n_hi})={t_hi} ns"
                    ),
                );
            }
            eprintln!(
                "R21-N01 boundary shape=pair64 65536->65537: med_lo={p64_lo} ns, med_hi={p64_hi} ns, fwd={:.3}x, inv={:.3}x",
                ((p64_hi * 1000) / p64_lo.max(1)) as f64 / 1000.0,
                ((p64_lo * 1000) / p64_hi.max(1)) as f64 / 1000.0
            );
            guards.check(
                p64_hi.saturating_mul(100) < p64_lo.saturating_mul(115),
                format_args!(
                    "R21-N01 forward cliff at shape=pair64 65536->65537: t(65537)={p64_hi} ns vs t(65536)={p64_lo} ns"
                ),
            );
            guards.check(
                p64_lo.saturating_mul(100) < p64_hi.saturating_mul(125),
                format_args!(
                    "R21-N01 inverted cliff at shape=pair64 65536->65537: t(65536)={p64_lo} ns vs t(65537)={p64_hi} ns"
                ),
            );
            eprintln!(
                "R22-P04 boundary shape=pair64w 65536->65537: med_lo={p64w_lo} ns, med_hi={p64w_hi} ns, fwd={:.3}x, inv={:.3}x",
                ((p64w_hi * 1000) / p64w_lo.max(1)) as f64 / 1000.0,
                ((p64w_lo * 1000) / p64w_hi.max(1)) as f64 / 1000.0
            );
            guards.check(
                p64w_hi.saturating_mul(100) < p64w_lo.saturating_mul(125),
                format_args!(
                    "R22-P04 forward cliff at shape=pair64w 65536->65537: t(65537)={p64w_hi} ns vs t(65536)={p64w_lo} ns"
                ),
            );
        });
    }
    #[cfg(debug_assertions)]
    {
        let _ = (&timing_data, &pair64_boundary_data, &pair64w_boundary_data);
    }
}

#[test]
fn issue184_r19_07_wide_u128_250k_parity() {
    let _read_guard = perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let den = 1_000_000_000_000_000_000_000_000_000_000_000_u128;
    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let mk_ord = |mark: u128| -> RestingOrderExposure {
        let limit = mark - 10;
        let (fl, rl, res, _, _) = compute_order_risk_terms(
            InstrumentId(0),
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            1,
            limit,
            mark,
            mark,
            1,
            1,
            den,
            1,
            ft,
            &ZeroFeeModel,
        )
        .unwrap();
        RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: limit,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            lot_size: 1,
            contract_num: 1,
            contract_den: den,
            tick_size: 1,
            frag_loss_quanta: fl,
            raw_loss_quanta: rl,
            res_excluded: false,
            res_quanta: res,
        }
    };

    let d = 250_000_usize;
    let mut orders: Vec<RestingOrderExposure> = (0..d)
        .map(|i| {
            let hi = u128::from(splitmix((i as u64) ^ 0x1111_2222) & ((1_u64 << 36) - 1));
            let lo = u128::from(splitmix((i as u64) ^ 0x3333_4444));
            mk_ord(1_000 + ((hi << 64) | lo))
        })
        .collect();
    let top_ord = mk_ord((1_u128 << 101) + 999);
    orders.push(top_ord);

    let mut cache = IncrementalAccountCache::new(AccountId(184), sem, ft, tiers.clone()).unwrap();
    cache.reserve_resting_capacity(d + 8);
    cache.rebuild(&[], &orders, 1);
    cache.remove_order(&top_ord).unwrap();

    let mut remaining = orders[..d].to_vec();
    remaining.sort_by_key(|o| o.mark_price_ticks);
    let next_top = remaining.last().unwrap().mark_price_ticks;
    let mut fresh = IncrementalAccountCache::new(AccountId(185), sem, ft, tiers).unwrap();
    fresh.rebuild(&[], &remaining, 1);
    let mut cand = perp_cand(0, Side::Buy, 1, next_top - 10, next_top);
    cand.contract_den = den;
    assert_eq!(
        cache
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(100_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        "R19-07 250k wide_u128 parity mismatch after first top cancel"
    );

    for _ in 0..10 {
        let rm = remaining.pop().unwrap();
        cache.remove_order(&rm).unwrap();
    }
    let next_top2 = remaining.last().unwrap().mark_price_ticks;
    fresh.rebuild(&[], &remaining, 2);
    let mut cand2 = perp_cand(0, Side::Buy, 1, next_top2 - 10, next_top2);
    cand2.contract_den = den;
    assert_eq!(
        cache
            .evaluate_cached(100_000_000, &cand2, &ZeroFeeModel)
            .unwrap(),
        fresh
            .evaluate_cached(100_000_000, &cand2, &ZeroFeeModel)
            .unwrap(),
        "R19-07 250k wide_u128 parity mismatch after 10 more top cancels"
    );
}
