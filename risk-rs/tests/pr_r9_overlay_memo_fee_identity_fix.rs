//! Regression tests for Round-9 `risk-rs` issue #105:
//! Differing-mark overlay memoization uses [`FeeModel::schedule_identity`] instead of
//! endpoint-limit fee sampling, preventing stale verdicts when schedules agree at endpoint
//! resting limits while differing at interior limits.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use risk_rs::{
    AccountId, FeeModel, FeeScheduleIdentity, FeeTreatment, FillSubsetSemantics,
    IncrementalAccountCache, InstrumentId, InstrumentKind, LinearTierTable, NewOrderInput,
    PositionEntry, ProportionalFeeModel, RestingOrderExposure, RiskError, SellFeeBound, Side,
    UnderlyingCappedFeeModel, ZeroFeeModel, compute_order_risk_terms,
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

#[allow(clippy::too_many_arguments)]
fn make_resting(
    inst: u64,
    kind: InstrumentKind,
    side: Side,
    qty: u64,
    limit: u128,
    mark: u128,
    index: u128,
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
        index,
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
        index_price_ticks: index,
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

/// Step-threshold fee model: charges `fee_quanta` when `price_ticks >= threshold`, `0` below.
///
/// With resting buy limits at `[110, 120, 130]`, threshold `125` and threshold `115` agree at
/// both endpoints (`0` at `110`, `10` at `130`) while differing at interior limit `120` (`0` vs
/// `10`). Uses the default `FeeModel::schedule_identity() -> None`.
struct UnidentifiableThresholdFeeModel {
    threshold: Cell<u128>,
    fee_quanta: i128,
    calls: AtomicU64,
}

impl UnidentifiableThresholdFeeModel {
    fn new(threshold: u128, fee_quanta: i128) -> Self {
        Self {
            threshold: Cell::new(threshold),
            fee_quanta,
            calls: AtomicU64::new(0),
        }
    }

    fn take_calls(&self) -> u64 {
        self.calls.swap(0, Ordering::Relaxed)
    }
}

impl FeeModel for UnidentifiableThresholdFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }
}

/// Revisioned step-threshold fee model opting into overlay memoization via
/// [`FeeScheduleIdentity::custom`].
struct RevisionedThresholdFeeModel {
    namespace: u128,
    revision: Cell<u64>,
    threshold: Cell<u128>,
    fee_quanta: i128,
    calls: AtomicU64,
}

impl RevisionedThresholdFeeModel {
    fn new(namespace: u128, revision: u64, threshold: u128, fee_quanta: i128) -> Self {
        Self {
            namespace,
            revision: Cell::new(revision),
            threshold: Cell::new(threshold),
            fee_quanta,
            calls: AtomicU64::new(0),
        }
    }

    fn set_threshold(&self, threshold: u128) {
        self.threshold.set(threshold);
        self.revision.set(self.revision.get() + 1);
    }

    fn take_calls(&self) -> u64 {
        self.calls.swap(0, Ordering::Relaxed)
    }
}

impl FeeModel for RevisionedThresholdFeeModel {
    fn max_fee_order(
        &self,
        _instrument: InstrumentId,
        _side: Side,
        price_ticks: u128,
        qty_lots: u64,
        _index_ticks: u128,
    ) -> Result<i128, RiskError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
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
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    }

    fn schedule_identity(&self) -> Option<FeeScheduleIdentity> {
        Some(FeeScheduleIdentity::custom(
            self.namespace,
            self.revision.get(),
        ))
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

fn issue105_fixture(
    init_fee_model: &dyn FeeModel,
) -> (
    LinearTierTable,
    Vec<PositionEntry>,
    Vec<RestingOrderExposure>,
    NewOrderInput,
) {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let positions = vec![perp_pos(0, 5, 100)];
    let resting = [110_u128, 120, 130]
        .into_iter()
        .map(|limit| {
            make_resting(
                0,
                InstrumentKind::LinearFutureOrPerp,
                Side::Buy,
                1,
                limit,
                100,
                100,
                FeeTreatment::RestingFeesIncluded,
                init_fee_model,
            )
        })
        .collect();
    let cand = perp_cand(0, Side::Buy, 1, 101, 101);
    (tiers, positions, resting, cand)
}

#[test]
fn issue105_unidentifiable_default_fee_model_never_returns_stale_memo() {
    let fm_125 = UnidentifiableThresholdFeeModel::new(125, 10);
    let fm_115 = UnidentifiableThresholdFeeModel::new(115, 10);
    let (tiers, positions, resting, cand) = issue105_fixture(&fm_125);
    let _ = fm_125.take_calls();

    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    // 1) Distinct structs: warm with 125 -> reevaluate with 115.
    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_125, None)
            .unwrap(),
        (true, 160, 158)
    );
    assert_eq!(
        cache
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_115, None)
            .unwrap(),
        (false, 160, 168)
    );

    // 2) Reverse warm-up order: warm with 115 -> reevaluate with 125.
    let mut cache_rev = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_rev.rebuild(&positions, &resting, 1);
    assert_eq!(
        cache_rev
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_115, None)
            .unwrap(),
        (false, 160, 168)
    );
    assert_eq!(
        cache_rev
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_125, None)
            .unwrap(),
        (true, 160, 158)
    );

    // 3) Warm with ZeroFeeModel or ProportionalFeeModel (which populate memo!), then evaluate
    //    with default unidentifiable model (threshold 115 -> 125): must invalidate & stay unmemoized.
    let prop = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 0,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    for warm_model in [&ZeroFeeModel as &dyn FeeModel, &prop as &dyn FeeModel] {
        let mut cache_warm =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        cache_warm.rebuild(&positions, &resting, 1);
        let _ = cache_warm
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, warm_model, None)
            .unwrap();
        assert_eq!(
            cache_warm
                .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_115, None)
                .unwrap(),
            (false, 160, 168)
        );
        assert_eq!(
            cache_warm
                .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_125, None)
                .unwrap(),
            (true, 160, 158)
        );
    }

    // 4) Same-instance interior mutability (Cell<u128>) with default schedule_identity() == None.
    let mut_fm = UnidentifiableThresholdFeeModel::new(125, 10);
    let mut cache_cell =
        IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache_cell.rebuild(&positions, &resting, 1);
    assert_eq!(
        cache_cell
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &mut_fm, None)
            .unwrap(),
        (true, 160, 158)
    );
    // Conservative recompute on unidentifiable schedule calls fee_model for candidate + 3 resting orders = 4.
    assert_eq!(mut_fm.take_calls(), 4);

    mut_fm.threshold.set(115);
    assert_eq!(
        cache_cell
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &mut_fm, None)
            .unwrap(),
        (false, 160, 168)
    );
    assert_eq!(mut_fm.take_calls(), 4);

    mut_fm.threshold.set(125);
    assert_eq!(
        cache_cell
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &mut_fm, None)
            .unwrap(),
        (true, 160, 158)
    );

    // 5) Hashed evaluate_candidate path behaves identically.
    let mut cache_hashed = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    cache_hashed.rebuild(&positions, &resting, 1);
    assert_eq!(
        cache_hashed
            .evaluate_candidate(160, &positions, &resting, &cand, &fm_125, None)
            .unwrap(),
        (true, 160, 158)
    );
    assert_eq!(
        cache_hashed
            .evaluate_candidate(160, &positions, &resting, &cand, &fm_115, None)
            .unwrap(),
        (false, 160, 168)
    );
}

#[test]
fn issue105_revisioned_custom_fee_model_invalidates_on_revision_or_namespace_and_memoizes_when_stable()
 {
    let fm_ns1 = RevisionedThresholdFeeModel::new(0x1111_2222_3333_4444, 1, 125, 10);
    let (tiers, positions, resting, cand) = issue105_fixture(&fm_ns1);
    let _ = fm_ns1.take_calls();

    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;
    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    // First call scans 3 resting orders + 1 candidate = 4 calls.
    assert_eq!(
        cache
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_ns1, None)
            .unwrap(),
        (true, 160, 158)
    );
    assert_eq!(fm_ns1.take_calls(), 4);

    // Stable (namespace, revision) hits O(1) memo: only 1 candidate fee call per call.
    for _ in 0..20 {
        assert_eq!(
            cache
                .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_ns1, None)
                .unwrap(),
            (true, 160, 158)
        );
    }
    assert_eq!(fm_ns1.take_calls(), 20);

    // Same-instance mutation bumping revision immediately invalidates memo:
    fm_ns1.set_threshold(115);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_ns1, None)
            .unwrap(),
        (false, 160, 168)
    );
    assert_eq!(fm_ns1.take_calls(), 4);

    // Subsequent calls at the new revision hit O(1) memo again:
    for _ in 0..20 {
        assert_eq!(
            cache
                .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_ns1, None)
                .unwrap(),
            (false, 160, 168)
        );
    }
    assert_eq!(fm_ns1.take_calls(), 20);

    // Bumping back to 125 invalidates and restores (true, 160, 158):
    fm_ns1.set_threshold(125);
    assert_eq!(
        cache
            .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_ns1, None)
            .unwrap(),
        (true, 160, 158)
    );
    assert_eq!(fm_ns1.take_calls(), 4);

    // Distinct namespace at the same revision=1 and matching endpoints [110, 130]:
    let fm_a = RevisionedThresholdFeeModel::new(0xAAAA, 1, 125, 10);
    let fm_b = RevisionedThresholdFeeModel::new(0xBBBB, 1, 115, 10);
    let mut cache_ns = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    cache_ns.rebuild(&positions, &resting, 1);

    for step in 0..6 {
        if step % 2 == 0 {
            assert_eq!(
                cache_ns
                    .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_a, None)
                    .unwrap(),
                (true, 160, 158)
            );
            assert_eq!(fm_a.take_calls(), 4);
        } else {
            assert_eq!(
                cache_ns
                    .evaluate_candidate_versioned(160, &positions, &resting, 1, &cand, &fm_b, None)
                    .unwrap(),
                (false, 160, 168)
            );
            assert_eq!(fm_b.take_calls(), 4);
        }
    }
}

#[test]
fn issue105_builtin_proportional_and_underlying_capped_edits_invalidate_memo() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;

    // 1) ProportionalFeeModel field edits under RestingFeesIncluded
    let prop_base = ProportionalFeeModel {
        max_rate_bps: 100,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let positions = vec![perp_pos(0, 5, 100)];
    let resting = vec![
        make_resting(
            0,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            1,
            110,
            100,
            100,
            FeeTreatment::RestingFeesIncluded,
            &prop_base,
        ),
        make_resting(
            0,
            InstrumentKind::LinearFutureOrPerp,
            Side::Buy,
            1,
            120,
            100,
            100,
            FeeTreatment::RestingFeesIncluded,
            &prop_base,
        ),
    ];
    let cand = perp_cand(0, Side::Buy, 1, 101, 101);

    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        sem,
        FeeTreatment::RestingFeesIncluded,
        tiers.clone(),
    )
    .unwrap();
    cache.rebuild(&positions, &resting, 1);

    let counting_base = CountingFeeModel::new(prop_base);
    let _ = cache
        .evaluate_candidate_versioned(1_000, &positions, &resting, 1, &cand, &counting_base, None)
        .unwrap();
    assert_eq!(counting_base.take_calls(), 3);
    // Repeat hits memo in O(1): 1 call for candidate.
    let _ = cache
        .evaluate_candidate_versioned(1_000, &positions, &resting, 1, &cand, &counting_base, None)
        .unwrap();
    assert_eq!(counting_base.take_calls(), 1);

    let prop_variants = [
        ProportionalFeeModel {
            max_rate_bps: 250,
            ..prop_base
        },
        ProportionalFeeModel {
            flat_per_fill_quanta: 5,
            ..prop_base
        },
        ProportionalFeeModel {
            lot_size: 2,
            ..prop_base
        },
        ProportionalFeeModel {
            contract_num: 3,
            ..prop_base
        },
        ProportionalFeeModel {
            contract_den: 2,
            ..prop_base
        },
        ProportionalFeeModel {
            cash_quantum: 5,
            ..prop_base
        },
        ProportionalFeeModel {
            truncate_whole_order: true,
            ..prop_base
        },
    ];

    for variant in prop_variants {
        let mut truth = IncrementalAccountCache::new(
            AccountId(1),
            sem,
            FeeTreatment::RestingFeesIncluded,
            tiers.clone(),
        )
        .unwrap();
        truth.rebuild(&positions, &resting, 1);
        let expected = truth
            .evaluate_candidate_versioned(1_000, &positions, &resting, 1, &cand, &variant, None)
            .unwrap();
        let got = cache
            .evaluate_candidate_versioned(1_000, &positions, &resting, 1, &cand, &variant, None)
            .unwrap();
        assert_eq!(
            got, expected,
            "ProportionalFeeModel variant {variant:?} diverged from fresh cache"
        );
    }

    // 2) UnderlyingCappedFeeModel field edits (Option under RestingFeesIncluded & Adr0014)
    let opt_base = UnderlyingCappedFeeModel {
        rate_bps: 50,
        cap_bps: 1_250,
        flat_per_fill_quanta: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        cash_quantum: 1,
        truncate_whole_order: false,
    };
    let opt_positions = vec![PositionEntry {
        instrument_id: InstrumentId(7),
        kind: InstrumentKind::Option,
        position_lots: 2,
        basis_quanta: 0,
        mark_price_ticks: 20,
        index_price_ticks: 1_000,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    }];
    let opt_cand = NewOrderInput {
        instrument_id: InstrumentId(7),
        kind: InstrumentKind::Option,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 22,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 25,
        index_price_ticks: 1_200,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };

    for ft in [FeeTreatment::RestingFeesIncluded, FeeTreatment::Adr0014] {
        let opt_resting = vec![
            make_resting(
                7,
                InstrumentKind::Option,
                Side::Buy,
                3,
                30,
                20,
                1_000,
                ft,
                &opt_base,
            ),
            make_resting(
                7,
                InstrumentKind::Option,
                Side::Sell,
                2,
                18,
                20,
                1_000,
                ft,
                &opt_base,
            ),
        ];

        let mut opt_cache =
            IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
        opt_cache.rebuild(&opt_positions, &opt_resting, 1);

        let counting_opt = CountingFeeModel::new(opt_base);
        let _ = opt_cache
            .evaluate_candidate_versioned(
                1_000,
                &opt_positions,
                &opt_resting,
                1,
                &opt_cand,
                &counting_opt,
                None,
            )
            .unwrap();
        let first_calls = counting_opt.take_calls();
        match ft {
            FeeTreatment::RestingFeesIncluded => {
                assert!(
                    first_calls >= 3,
                    "expected resting + candidate fee calls under RestingFeesIncluded, got {first_calls}"
                );
            }
            FeeTreatment::Adr0014 => {
                assert_eq!(
                    first_calls, 2,
                    "Adr0014 resting orders must not call fee_model; expected 2 candidate calls"
                );
            }
        }

        let _ = opt_cache
            .evaluate_candidate_versioned(
                1_000,
                &opt_positions,
                &opt_resting,
                1,
                &opt_cand,
                &counting_opt,
                None,
            )
            .unwrap();
        let expected_cand_calls = match ft {
            FeeTreatment::RestingFeesIncluded => 1,
            FeeTreatment::Adr0014 => 2,
        };
        assert_eq!(
            counting_opt.take_calls(),
            expected_cand_calls,
            "repeat UnderlyingCappedFeeModel call under {ft:?} must hit O(1) memo"
        );

        let opt_variants = [
            UnderlyingCappedFeeModel {
                rate_bps: 150,
                ..opt_base
            },
            UnderlyingCappedFeeModel {
                cap_bps: 2_500,
                ..opt_base
            },
            UnderlyingCappedFeeModel {
                flat_per_fill_quanta: 4,
                ..opt_base
            },
            UnderlyingCappedFeeModel {
                cash_quantum: 2,
                ..opt_base
            },
            UnderlyingCappedFeeModel {
                truncate_whole_order: true,
                ..opt_base
            },
        ];

        for variant in opt_variants {
            let mut truth =
                IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
            truth.rebuild(&opt_positions, &opt_resting, 1);
            let expected = truth
                .evaluate_candidate_versioned(
                    1_000,
                    &opt_positions,
                    &opt_resting,
                    1,
                    &opt_cand,
                    &variant,
                    None,
                )
                .unwrap();
            let got = opt_cache
                .evaluate_candidate_versioned(
                    1_000,
                    &opt_positions,
                    &opt_resting,
                    1,
                    &opt_cand,
                    &variant,
                    None,
                )
                .unwrap();
            assert_eq!(
                got, expected,
                "UnderlyingCappedFeeModel variant {variant:?} under {ft:?} diverged from fresh cache"
            );
        }
    }
}

#[test]
fn issue105_no_resting_orders_on_line_memoizes_even_when_schedule_identity_is_none() {
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::RestingFeesIncluded;

    let fm = UnidentifiableThresholdFeeModel::new(100, 5);
    assert!(fm.schedule_identity().is_none());

    // Position on inst 0 (no resting orders on inst 0) + many resting orders on inst 1.
    let positions = vec![perp_pos(0, 5, 100), perp_pos(1, 5, 100)];
    let resting: Vec<RestingOrderExposure> = (0..100)
        .map(|i| {
            make_resting(
                1,
                InstrumentKind::LinearFutureOrPerp,
                Side::Buy,
                1,
                100 + (i % 10) as u128,
                100,
                100,
                ft,
                &fm,
            )
        })
        .collect();
    let _ = fm.take_calls();

    let mut cache = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers.clone()).unwrap();
    cache.rebuild(&positions, &resting, 1);

    let mut truth = IncrementalAccountCache::new(AccountId(1), sem, ft, tiers).unwrap();
    truth.rebuild(&positions, &resting, 1);

    let cand = perp_cand(0, Side::Buy, 1, 105, 101);
    let expected = truth
        .evaluate_candidate_versioned(10_000, &positions, &resting, 1, &cand, &fm, None)
        .unwrap();
    let _ = fm.take_calls();

    // First differing-mark call on inst 0 (no resting orders on inst 0) warms memo with used_fee_model = false:
    assert_eq!(
        cache
            .evaluate_candidate_versioned(10_000, &positions, &resting, 1, &cand, &fm, None)
            .unwrap(),
        expected
    );
    assert_eq!(fm.take_calls(), 1);

    // Repeat evaluations hit O(1) memo even though fm.schedule_identity() is None:
    for _ in 0..50 {
        assert_eq!(
            cache
                .evaluate_candidate_versioned(10_000, &positions, &resting, 1, &cand, &fm, None)
                .unwrap(),
            expected
        );
    }
    assert_eq!(fm.take_calls(), 50);
}
