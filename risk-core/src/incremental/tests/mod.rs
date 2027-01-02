use super::cache::*;
use super::line_table::*;
use super::sample_sort::*;
use super::*;
use crate::traits::{RestingOrderExposure, ZeroFeeModel};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, NewOrderInput,
    PositionEntry, RiskError, Side,
};

mod avl;
mod kway;
mod perf_guards;
mod sample_sort;

pub(super) static UNIT_PERF_RWLOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(not(debug_assertions))]
pub(super) fn unit_perf_write_guard() -> std::sync::RwLockWriteGuard<'static, ()> {
    UNIT_PERF_RWLOCK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn unit_perf_read_guard() -> std::sync::RwLockReadGuard<'static, ()> {
    UNIT_PERF_RWLOCK
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Timing checks that are measured again before they fail.
///
/// A neighbour on the shared cache, a migration between core types, or a frequency change can
/// move a ratio by 40 % for seconds, longer than one measurement. `run` repeats the whole round,
/// and a check fails only when it is over its limit in every round. A real slowdown is over the
/// limit in all of them. Every round must call `check` in the same order.
#[cfg(not(debug_assertions))]
pub(super) struct TimingGuards {
    next: std::cell::Cell<usize>,
    over: std::cell::RefCell<std::collections::BTreeMap<usize, String>>,
}

#[cfg(not(debug_assertions))]
impl TimingGuards {
    const ROUNDS: usize = 5;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(250);

    pub(super) fn run(mut round: impl FnMut(&Self)) {
        let mut failing: Option<std::collections::BTreeMap<usize, String>> = None;
        for number in 1..=Self::ROUNDS {
            let guards = Self {
                next: std::cell::Cell::new(0),
                over: std::cell::RefCell::default(),
            };
            round(&guards);
            let mut over = guards.over.into_inner();
            if let Some(previous) = &failing {
                over.retain(|check, _| previous.contains_key(check));
            }
            if over.is_empty() {
                return;
            }
            eprintln!("timing round {number}: over the limit: {over:#?}");
            failing = Some(over);
            if number < Self::ROUNDS {
                std::thread::sleep(Self::PAUSE);
            }
        }
        panic!(
            "over the limit in all {} rounds: {failing:#?}",
            Self::ROUNDS
        );
    }

    pub(super) fn check(&self, within_limit: bool, message: std::fmt::Arguments<'_>) {
        let check = self.next.replace(self.next.get() + 1);
        if !within_limit {
            self.over.borrow_mut().insert(check, message.to_string());
        }
    }
}

#[test]
fn incremental_node_sizes_and_lazy_shape_arena_on_collapsed_rebuild() {
    let _read_guard = unit_perf_read_guard();
    assert_eq!(core::mem::size_of::<ShapeNode>(), 32);
    assert_eq!(core::mem::size_of::<RestingNode>(), 240);
    assert_eq!(core::mem::size_of::<MarkPairNode>(), 64);

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();

    let positions: Vec<PositionEntry> = (0..1_000_u64)
        .map(|i| PositionEntry {
            instrument_id: InstrumentId(i),
            kind: InstrumentKind::LinearFutureOrPerp,
            position_lots: 1,
            basis_quanta: 0,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
        })
        .collect();
    // 100,000 orders with 100 distinct placement marks per line collapsing to 1,000 shapes.
    let resting: Vec<RestingOrderExposure> = (0..100_000_usize)
        .map(|k| RestingOrderExposure {
            instrument_id: InstrumentId((k % 1_000) as u64),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 95,
            mark_price_ticks: 100 + ((k / 1_000) as u128),
            index_price_ticks: 100 + ((k / 1_000) as u128),
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            frag_loss_quanta: 5 + ((k / 1_000) as i128),
            raw_loss_quanta: 5 + ((k / 1_000) as i128),
            res_excluded: false,
            res_quanta: 0,
        })
        .collect();

    cache.rebuild(&positions, &resting, 1);
    // #134: clean rebuild builds ZERO ShapeNodes and allocates ZERO shape_arena/shape_buckets.
    assert_eq!(cache.shape_distinct_len, 0);
    assert_eq!(cache.shape_arena.capacity(), 0);
    assert_eq!(cache.shape_buckets.capacity(), 0);
    assert_eq!(cache.mark_pair_distinct_len, 0);
    assert_eq!(cache.mark_pair_arena.capacity(), 0);
    assert_eq!(cache.mark_pair_buckets.capacity(), 0);
    assert_eq!(cache.mark_pair_materialize_buf.capacity(), 0);
    assert_eq!(cache.materialize_scratch.allocated_bytes(), 0);

    // Dirty-line shape fallback lazily builds ONLY line 0's shape chain (1 shape).
    cache
        .on_mark_with_losses(InstrumentId(0), 105, 105, 1_000, 1_000)
        .unwrap();
    let synced_line0_ord = RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 95,
        mark_price_ticks: 105,
        index_price_ticks: 105,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 10,
        raw_loss_quanta: 10,
        res_excluded: false,
        res_quanta: 0,
    };
    cache.remove_order(&synced_line0_ord).unwrap();
    assert_eq!(cache.shape_distinct_len, 1);

    let cand = NewOrderInput {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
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
    assert!(
        cache
            .evaluate_cached(10_000_000, &cand, &ZeroFeeModel)
            .is_ok()
    );

    // Verify exact byte footprint for reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024)
    // (< 300 MiB) and reserve_resting_capacity(1_000_000) (< 350 MiB).
    let mut reserved_bounded_1m = IncrementalAccountCache::new(
        AccountId(20),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    reserved_bounded_1m.reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024);
    let bounded_bytes = reserved_bounded_1m.resting_arena.capacity()
        * core::mem::size_of::<RestingNode>()
        + reserved_bounded_1m.resting_buckets.capacity() * core::mem::size_of::<u32>()
        + reserved_bounded_1m.shape_arena.capacity() * core::mem::size_of::<ShapeNode>()
        + reserved_bounded_1m.shape_buckets.capacity() * core::mem::size_of::<u32>()
        + reserved_bounded_1m.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>()
        + reserved_bounded_1m.mark_pair_buckets.capacity() * core::mem::size_of::<u32>()
        + reserved_bounded_1m.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>()
        + reserved_bounded_1m.materialize_scratch.allocated_bytes();
    assert!(
        bounded_bytes < 300 * 1024 * 1024,
        "expected reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024) footprint < 300 MiB, got {bounded_bytes} B"
    );
    assert!(
        bounded_bytes < 285 * 1024 * 1024,
        "expected reserve_resting_capacity_with_mark_pairs(1_000_000, 1_024) footprint < 285 MiB, got {bounded_bytes} B"
    );

    // Verify exact byte footprint for reserve_resting_capacity(1_000_000) and collapsed 1M rebuild.
    let mut reserved_1m = IncrementalAccountCache::new(
        AccountId(2),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        LinearTierTable::flat(1_000, 500, 1).unwrap(),
    )
    .unwrap();
    reserved_1m.reserve_resting_capacity(1_000_000);
    let reserved_r_arena_b =
        reserved_1m.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
    let reserved_r_buckets_b = reserved_1m.resting_buckets.capacity() * core::mem::size_of::<u32>();
    let reserved_s_arena_b = reserved_1m.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
    let reserved_s_buckets_b = reserved_1m.shape_buckets.capacity() * core::mem::size_of::<u32>();
    let reserved_mp_arena_b =
        reserved_1m.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>();
    let reserved_mp_buckets_b =
        reserved_1m.mark_pair_buckets.capacity() * core::mem::size_of::<u32>();
    let reserved_mp_buf_b =
        reserved_1m.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();
    let reserved_scratch_b = reserved_1m.materialize_scratch.allocated_bytes();
    let reserved_bytes = reserved_r_arena_b
        + reserved_r_buckets_b
        + reserved_s_arena_b
        + reserved_s_buckets_b
        + reserved_mp_arena_b
        + reserved_mp_buckets_b
        + reserved_mp_buf_b
        + reserved_scratch_b;
    assert!(
        reserved_bytes < 350 * 1024 * 1024,
        "expected reserve_resting_capacity(1_000_000) footprint < 350 MiB, got {reserved_bytes} B"
    );

    #[cfg(not(debug_assertions))]
    {
        let rest_1m_collapsed: Vec<RestingOrderExposure> = (0..1_000_000_usize)
            .map(|k| RestingOrderExposure {
                instrument_id: InstrumentId((k % 1_000) as u64),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 95,
                mark_price_ticks: 100 + ((k / 1_000) as u128),
                index_price_ticks: 100 + ((k / 1_000) as u128),
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                tick_size: 1,
                frag_loss_quanta: 5 + ((k / 1_000) as i128),
                raw_loss_quanta: 5 + ((k / 1_000) as i128),
                res_excluded: false,
                res_quanta: 0,
            })
            .collect();
        let mut c_col = IncrementalAccountCache::new(
            AccountId(3),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        c_col.rebuild(&positions, &rest_1m_collapsed, 1);
        assert_eq!(c_col.shape_distinct_len, 0);
        assert_eq!(c_col.shape_arena.capacity(), 0);
        let col_s_arena_b = c_col.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
        let col_s_buckets_b = c_col.shape_buckets.capacity() * core::mem::size_of::<u32>();
        let col_r_arena_b = c_col.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
        let col_r_buckets_b = c_col.resting_buckets.capacity() * core::mem::size_of::<u32>();
        let col_total_b = col_r_arena_b + col_r_buckets_b + col_s_arena_b + col_s_buckets_b;

        let rest_1m_distinct: Vec<RestingOrderExposure> = (0..1_000_000_usize)
            .map(|k| RestingOrderExposure {
                instrument_id: InstrumentId((k % 1_000) as u64),
                kind: InstrumentKind::LinearFutureOrPerp,
                side: Side::Buy,
                qty_lots: 1,
                limit_price_ticks: 90 + ((k / 1_000) as u128),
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
        let mut c_dist = IncrementalAccountCache::new(
            AccountId(4),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        c_dist.rebuild(&positions, &rest_1m_distinct, 1);
        assert_eq!(c_dist.shape_distinct_len, 0);
        assert_eq!(c_dist.shape_arena.capacity(), 0);
        assert_eq!(c_dist.mark_pair_arena.capacity(), 0);
        assert_eq!(c_dist.mark_pair_buckets.capacity(), 0);
        assert_eq!(c_dist.mark_pair_materialize_buf.capacity(), 0);
        assert_eq!(c_dist.materialize_scratch.allocated_bytes(), 0);
        let dist_s_arena_b = c_dist.shape_arena.capacity() * core::mem::size_of::<ShapeNode>();
        let dist_s_buckets_b = c_dist.shape_buckets.capacity() * core::mem::size_of::<u32>();
        let dist_r_arena_b = c_dist.resting_arena.capacity() * core::mem::size_of::<RestingNode>();
        let dist_r_buckets_b = c_dist.resting_buckets.capacity() * core::mem::size_of::<u32>();
        let dist_mp_arena_b =
            c_dist.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>();
        let dist_mp_buckets_b = c_dist.mark_pair_buckets.capacity() * core::mem::size_of::<u32>();
        let dist_mp_buf_b =
            c_dist.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();
        let dist_total_b = dist_r_arena_b
            + dist_r_buckets_b
            + dist_s_arena_b
            + dist_s_buckets_b
            + dist_mp_arena_b
            + dist_mp_buckets_b
            + dist_mp_buf_b;

        // #149/#148: unreserved 1M position-less distinct-mark rebuild keeps mark_pair_arena &
        // shape_arena completely unallocated (0 B) -> < 250 MiB (236.88 MiB).
        let mut c_posless_dist = IncrementalAccountCache::new(
            AccountId(5),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            LinearTierTable::flat(1_000, 500, 1).unwrap(),
        )
        .unwrap();
        c_posless_dist.rebuild(&[], &rest_1m_collapsed, 1);
        assert_eq!(c_posless_dist.shape_distinct_len, 0);
        assert_eq!(c_posless_dist.shape_arena.capacity(), 0);
        assert_eq!(c_posless_dist.mark_pair_distinct_len, 0);
        assert_eq!(c_posless_dist.mark_pair_arena.capacity(), 0);
        assert_eq!(c_posless_dist.mark_pair_buckets.capacity(), 0);
        assert_eq!(c_posless_dist.mark_pair_materialize_buf.capacity(), 0);
        assert_eq!(c_posless_dist.materialize_scratch.allocated_bytes(), 0);
        let posless_total_b = c_posless_dist.resting_arena.capacity()
            * core::mem::size_of::<RestingNode>()
            + c_posless_dist.resting_buckets.capacity() * core::mem::size_of::<u32>()
            + c_posless_dist.shape_arena.capacity() * core::mem::size_of::<ShapeNode>()
            + c_posless_dist.shape_buckets.capacity() * core::mem::size_of::<u32>()
            + c_posless_dist.mark_pair_arena.capacity() * core::mem::size_of::<MarkPairNode>()
            + c_posless_dist.mark_pair_buckets.capacity() * core::mem::size_of::<u32>()
            + c_posless_dist.mark_pair_materialize_buf.capacity() * core::mem::size_of::<u32>();

        assert!(
            col_total_b < 250 * 1024 * 1024,
            "expected collapsed 1M rebuild footprint < 250 MiB, got {col_total_b} B"
        );
        assert!(
            dist_total_b < 250 * 1024 * 1024,
            "expected distinct 1M rebuild footprint < 250 MiB, got {dist_total_b} B"
        );
        assert!(
            posless_total_b < 250 * 1024 * 1024,
            "expected position-less distinct-mark 1M rebuild footprint < 250 MiB, got {posless_total_b} B"
        );
    }
}

#[test]
fn issue138_single_node_per_identical_record_and_u32_epoch_wrap() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::RestingFeesIncluded,
        tiers,
    )
    .unwrap();
    let pos = PositionEntry {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 10,
        basis_quanta: 1_000,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let ord = RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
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
    let resting = vec![ord; 1_000];
    cache.rebuild(&[pos], &resting, 1);
    assert_eq!(cache.resting_distinct_len, 1);

    for t in 0..2_100_u64 {
        cache
            .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
            .unwrap();
        cache.ack_state_version(2 + t);
        cache.remove_order(&ord).unwrap();
        cache.apply_order(&ord).unwrap();
    }
    assert_eq!(cache.resting_distinct_len, 1);

    // Simulate u32::MAX wrap on line 0: all cur_mult becomes stale_mult and epoch resets to 1.
    let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
    cache.lines.resting_sync_epoch[line_idx] = u32::MAX;
    let node_idx = cache.lines.resting_heads[line_idx];
    cache.resting_arena[node_idx as usize].sync_epoch = u32::MAX;
    cache.resting_arena[node_idx as usize].cur_mult = 400;
    cache.resting_arena[node_idx as usize].stale_mult = 600;
    cache
        .on_mark_with_losses(InstrumentId(0), 100, 100, 0, 0)
        .unwrap();
    assert_eq!(cache.lines.resting_sync_epoch[line_idx], 1);
    let node = &cache.resting_arena[node_idx as usize];
    assert_eq!(node.sync_epoch, 0);
    assert_eq!(node.cur_mult, 0);
    assert_eq!(node.stale_mult, 1_000);
    assert_eq!(node.total_mult(), 1_000);
    cache.remove_order(&ord).unwrap();
    assert_eq!(cache.resting_arena[node_idx as usize].total_mult(), 999);
}

#[test]
fn issue139_r12_01_2node_promote_collapse_and_issue152_deferred_state() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(1),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers.clone(),
    )
    .unwrap();
    cache.reserve_resting_capacity_with_mark_pairs(1_024, 16);

    let uniform: Vec<RestingOrderExposure> = (0..500_usize)
        .map(|i| RestingOrderExposure {
            instrument_id: InstrumentId(0),
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 50 + (i as u128),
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
    cache.rebuild(&[], &uniform, 1);
    let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
    assert_eq!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
    assert_eq!(cache.lines.posless_top_count[line_idx], 500);
    assert_eq!(cache.lines.posless_total_orders[line_idx], 500);
    assert_eq!(cache.mark_pair_distinct_len, 0);

    // Adding a higher-mark quote promotes to a 2-node pairing heap in O(1), then collapses cleanly.
    let quote_hi = RestingOrderExposure {
        limit_price_ticks: 60,
        mark_price_ticks: 101,
        index_price_ticks: 101,
        ..uniform[0]
    };
    cache.apply_order(&quote_hi).unwrap();
    assert_ne!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
    assert_eq!(cache.mark_pair_distinct_len, 2);
    assert_eq!(cache.lines.posless_top_pair[line_idx], (101, 101));
    assert_eq!(cache.lines.posless_top_count[line_idx], 1);
    assert_eq!(cache.lines.posless_total_orders[line_idx], 501);

    cache.remove_order(&quote_hi).unwrap();
    assert_eq!(cache.lines.posless_heap_root[line_idx], EMPTY_NODE);
    assert_eq!(cache.mark_pair_distinct_len, 0);
    assert_eq!(cache.lines.posless_top_pair[line_idx], (100, 100));
    assert_eq!(cache.lines.posless_top_count[line_idx], 500);
    assert_eq!(cache.lines.posless_total_orders[line_idx], 500);

    // Positioned mixed-mark rebuild defers materialization until remove_position.
    let pos = PositionEntry {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        position_lots: 5,
        basis_quanta: 0,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
    };
    let mixed: Vec<RestingOrderExposure> = (0..100_usize)
        .map(|i| RestingOrderExposure {
            mark_price_ticks: 100 + (i as u128),
            index_price_ticks: 100 + (i as u128),
            ..uniform[0]
        })
        .collect();
    let mut pos_cache = IncrementalAccountCache::new(
        AccountId(2),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    pos_cache.rebuild(&[pos], &mixed, 1);
    let p_line = pos_cache.lines.get_idx(InstrumentId(0)).unwrap();
    pos_cache.remove_order(&mixed[99]).unwrap();
    assert_eq!(pos_cache.lines.posless_heap_root[p_line], EMPTY_NODE);
    assert_eq!(pos_cache.lines.posless_top_count[p_line], 0);
    assert_eq!(pos_cache.lines.posless_total_orders[p_line], 99);
    assert_eq!(pos_cache.mark_pair_distinct_len, 0);

    // Transitioning to position-less materializes once and resolves top_pair == (198, 198).
    pos_cache.on_position(InstrumentId(0), 0).unwrap();
    pos_cache.remove_position(InstrumentId(0)).unwrap();
    let p_line = pos_cache.lines.get_idx(InstrumentId(0)).unwrap();
    assert_ne!(pos_cache.lines.posless_heap_root[p_line], EMPTY_NODE);
    assert_eq!(pos_cache.lines.posless_top_pair[p_line], (198, 198));
    assert_eq!(pos_cache.lines.posless_top_count[p_line], 1);
    assert_eq!(pos_cache.lines.posless_total_orders[p_line], 99);
    assert_eq!(pos_cache.lines.get_by_idx(p_line).mark_price_ticks, 198);
}

#[test]
fn issue154_checked_bucket_capacity_and_try_reserve_bounds() {
    let _read_guard = unit_perf_read_guard();
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(0),
        Some(INITIAL_RESTING_BUCKETS)
    );
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(1_024),
        Some(2_048)
    );
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(MAX_RESERVABLE_NODES + 1),
        None
    );
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(u32::MAX as usize),
        None
    );
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(usize::MAX / 2),
        None
    );
    assert_eq!(
        IncrementalAccountCache::checked_bucket_capacity_for(usize::MAX),
        None
    );

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let mut cache = IncrementalAccountCache::new(
        AccountId(9),
        FillSubsetSemantics::WorstCaseFillSubset,
        FeeTreatment::Adr0014,
        tiers,
    )
    .unwrap();
    cache
        .try_reserve_resting_capacity_with_mark_pairs(64, 16)
        .unwrap();
    assert_eq!(cache.reserved_resting_capacity, 64);
    assert_eq!(cache.reserved_mark_pair_capacity, 16);

    // Out-of-range reservations fail cleanly and preserve prior reservation counts.
    assert!(matches!(
        cache.try_reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        cache.try_reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        cache.try_reserve_resting_capacity_with_mark_pairs(u32::MAX as usize, 0),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        cache.try_reserve_resting_capacity_with_mark_pairs(0, u32::MAX as usize),
        Err(RiskError::InvalidInput(_))
    ));
    assert!(matches!(
        cache.try_reserve_resting_capacity(usize::MAX / 2),
        Err(RiskError::InvalidInput(_))
    ));
    assert_eq!(cache.reserved_resting_capacity, 64);
    assert_eq!(cache.reserved_mark_pair_capacity, 16);

    // Infallible wrappers ignore out-of-range requests without panicking or mutating state.
    cache.reserve_resting_capacity_with_mark_pairs(0, usize::MAX / 2);
    cache.reserve_resting_capacity_with_mark_pairs(usize::MAX / 2, 0);
    cache.reserve_resting_capacity(usize::MAX / 2);
    assert_eq!(cache.reserved_resting_capacity, 64);
    assert_eq!(cache.reserved_mark_pair_capacity, 16);
}

#[test]
fn issue161_n14_01_try_reserve_order_and_failure_atomicity() {
    let _read_guard = unit_perf_read_guard();
    let unfilled = IncrementalAccountCache::try_reserve_unfilled_buckets(256).unwrap();
    assert_eq!(unfilled.len(), 0);
    assert!(unfilled.capacity() >= 256);

    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let make_order = |limit: u128, mark: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 2,
        limit_price_ticks: limit,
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
    let cand = NewOrderInput {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::LinearFutureOrPerp,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 95,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        mark_price_ticks: 101,
        index_price_ticks: 101,
        tick_size: 1,
        is_cancel: false,
        reduce_only: false,
        trigger: false,
    };

    let init_cache = |tiers: &LinearTierTable| {
        let mut c = IncrementalAccountCache::new(
            AccountId(7),
            FillSubsetSemantics::WorstCaseFillSubset,
            FeeTreatment::Adr0014,
            tiers.clone(),
        )
        .unwrap();
        c.try_reserve_resting_capacity_with_mark_pairs(32, 16)
            .unwrap();
        c.rebuild(&[], &[make_order(90, 100), make_order(92, 101)], 1);
        c
    };

    // 1. Exact reservation order: all arenas & scratch buffer -> all bucket reserves -> fill & rehash.
    let mut ordered = init_cache(&tiers);
    let baseline = ordered
        .evaluate_cached(1_000_000, &cand, &ZeroFeeModel)
        .unwrap();
    let mut trace = Vec::new();
    ordered
        .try_reserve_resting_capacity_with_mark_pairs_inner(256, 128, None, Some(&mut trace))
        .unwrap();
    assert_eq!(
        trace,
        vec![
            ReserveStep::RestingArena,
            ReserveStep::ShapeArena,
            ReserveStep::MarkPairArena,
            ReserveStep::MarkPairMaterializeBuf,
            ReserveStep::MarkPairMaterializeScratch,
            ReserveStep::RestingBucketsReserve,
            ReserveStep::ShapeBucketsReserve,
            ReserveStep::MarkPairBucketsReserve,
            ReserveStep::BucketsFillAndRehash,
        ]
    );
    assert_eq!(ordered.reserved_resting_capacity, 256);
    assert_eq!(ordered.reserved_mark_pair_capacity, 128);
    assert_eq!(
        ordered
            .evaluate_cached(1_000_000, &cand, &ZeroFeeModel)
            .unwrap(),
        baseline
    );

    // 2. Failing on any arena/buffer step never allocates or replaces any bucket table,
    //    and failing on any bucket step preserves live state, bounds, and bucket tables.
    for fail_step in [
        ReserveStep::RestingArena,
        ReserveStep::ShapeArena,
        ReserveStep::MarkPairArena,
        ReserveStep::MarkPairMaterializeBuf,
        ReserveStep::MarkPairMaterializeScratch,
        ReserveStep::RestingBucketsReserve,
        ReserveStep::ShapeBucketsReserve,
        ReserveStep::MarkPairBucketsReserve,
    ] {
        let mut c = init_cache(&tiers);
        let rb_ptr = c.resting_buckets.as_ptr();
        let rb_len = c.resting_buckets.len();
        let rb_cap = c.resting_buckets.capacity();
        let sb_ptr = c.shape_buckets.as_ptr();
        let sb_len = c.shape_buckets.len();
        let sb_cap = c.shape_buckets.capacity();
        let mb_ptr = c.mark_pair_buckets.as_ptr();
        let mb_len = c.mark_pair_buckets.len();
        let mb_cap = c.mark_pair_buckets.capacity();
        let mut step_trace = Vec::new();
        let res = c.try_reserve_resting_capacity_with_mark_pairs_inner(
            256,
            128,
            Some(fail_step),
            Some(&mut step_trace),
        );
        assert!(
            matches!(res, Err(RiskError::InvalidInput(_))),
            "expected Err at {fail_step:?}, got {res:?}"
        );
        assert!(
            !step_trace.contains(&ReserveStep::BucketsFillAndRehash),
            "bucket fill ran despite failure at {fail_step:?}: {step_trace:?}"
        );
        if matches!(
            fail_step,
            ReserveStep::RestingArena
                | ReserveStep::ShapeArena
                | ReserveStep::MarkPairArena
                | ReserveStep::MarkPairMaterializeBuf
                | ReserveStep::MarkPairMaterializeScratch
        ) {
            assert!(
                !step_trace.contains(&ReserveStep::RestingBucketsReserve)
                    && !step_trace.contains(&ReserveStep::ShapeBucketsReserve)
                    && !step_trace.contains(&ReserveStep::MarkPairBucketsReserve),
                "bucket reservation attempted despite arena failure at {fail_step:?}: {step_trace:?}"
            );
        }
        assert_eq!(c.reserved_resting_capacity, 32);
        assert_eq!(c.reserved_mark_pair_capacity, 16);
        assert_eq!(c.resting_distinct_len, 2);
        assert_eq!(c.resting_buckets.as_ptr(), rb_ptr);
        assert_eq!(c.resting_buckets.len(), rb_len);
        assert_eq!(c.resting_buckets.capacity(), rb_cap);
        assert_eq!(c.shape_buckets.as_ptr(), sb_ptr);
        assert_eq!(c.shape_buckets.len(), sb_len);
        assert_eq!(c.shape_buckets.capacity(), sb_cap);
        assert_eq!(c.mark_pair_buckets.as_ptr(), mb_ptr);
        assert_eq!(c.mark_pair_buckets.len(), mb_len);
        assert_eq!(c.mark_pair_buckets.capacity(), mb_cap);
        assert_eq!(
            c.evaluate_cached(1_000_000, &cand, &ZeroFeeModel).unwrap(),
            baseline
        );
    }

    // 3. Overflow / limit failures on a populated cache leave bucket allocations untouched.
    let mut c = init_cache(&tiers);
    let rb_ptr = c.resting_buckets.as_ptr();
    let sb_ptr = c.shape_buckets.as_ptr();
    let mb_ptr = c.mark_pair_buckets.as_ptr();
    for (req_r, req_m) in [
        (MAX_RESERVABLE_NODES + 1, 0),
        (0, MAX_RESERVABLE_NODES + 1),
        (usize::MAX / 2, 128),
        (128, usize::MAX / 2),
    ] {
        assert!(matches!(
            c.try_reserve_resting_capacity_with_mark_pairs(req_r, req_m),
            Err(RiskError::InvalidInput(_))
        ));
        assert_eq!(c.resting_buckets.as_ptr(), rb_ptr);
        assert_eq!(c.shape_buckets.as_ptr(), sb_ptr);
        assert_eq!(c.mark_pair_buckets.as_ptr(), mb_ptr);
        assert_eq!(c.reserved_resting_capacity, 32);
        assert_eq!(c.reserved_mark_pair_capacity, 16);
        assert_eq!(
            c.evaluate_cached(1_000_000, &cand, &ZeroFeeModel).unwrap(),
            baseline
        );
    }
}

pub(super) fn validate_avl_subtree(
    cache: &IncrementalAccountCache,
    line_u32: u32,
    node_idx: u32,
    expected_parent: u32,
    min_key: Option<(u128, u128)>,
    max_key: Option<(u128, u128)>,
) -> (isize, usize, u64, (u128, u128), u64) {
    let node = cache.mark_pair_arena[node_idx as usize];
    assert_eq!(node.line_idx(), line_u32);
    assert_eq!(node.avl_parent, expected_parent);
    assert!(node.count > 0);
    let key = (node.mark, node.index);
    if let Some(lo) = min_key {
        assert!(key > lo, "BST violation: {key:?} <= {lo:?}");
    }
    if let Some(hi) = max_key {
        assert!(key < hi, "BST violation: {key:?} >= {hi:?}");
    }
    let h = IncrementalAccountCache::mark_pair_hash(line_u32, node.mark, node.index);
    assert_eq!(
        cache.find_mark_pair_node(line_u32, node.mark, node.index, h),
        Some(node_idx),
        "hash lookup failed for node {node_idx} key={key:?}"
    );

    let (lh, l_cnt, l_sum, _, _) = if node.avl_left != EMPTY_NODE {
        validate_avl_subtree(cache, line_u32, node.avl_left, node_idx, min_key, Some(key))
    } else {
        (0, 0, 0, key, 0)
    };
    let (rh, r_cnt, r_sum, r_max_key, r_max_cnt) = if node.avl_right != EMPTY_NODE {
        validate_avl_subtree(
            cache,
            line_u32,
            node.avl_right,
            node_idx,
            Some(key),
            max_key,
        )
    } else {
        (0, 0, 0, key, node.count)
    };

    let expected_bf = rh - lh;
    assert!(
        (-1..=1).contains(&expected_bf),
        "AVL balance violation at node {node_idx} key={key:?}: lh={lh}, rh={rh}"
    );
    assert_eq!(
        i8::try_from(expected_bf).unwrap(),
        node.bf(),
        "AVL stored bf mismatch at node {node_idx} key={key:?}"
    );
    let height = 1 + lh.max(rh);
    let total_nodes = 1 + l_cnt + r_cnt;
    let total_count = node.count + l_sum + r_sum;
    (height, total_nodes, total_count, r_max_key, r_max_cnt)
}

pub(super) fn validate_line_avl_state(
    cache: &IncrementalAccountCache,
    line_idx: usize,
    expected: &std::collections::BTreeMap<(u128, u128), u64>,
) {
    let root = cache.lines.posless_heap_root[line_idx];
    let exp_total: u64 = expected.values().sum();
    assert_eq!(cache.lines.posless_total_orders[line_idx], exp_total);
    if expected.is_empty() {
        assert_eq!(root, EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[line_idx], 0);
        assert_eq!(cache.lines.posless_top_count[line_idx], 0);
        return;
    }
    if expected.len() == 1 {
        assert_eq!(root, EMPTY_NODE);
        assert_eq!(cache.lines.posless_heap_nodes[line_idx], 0);
        let (&top_pair, &top_cnt) = expected.iter().next_back().unwrap();
        assert_eq!(cache.lines.posless_top_pair[line_idx], top_pair);
        assert_eq!(cache.lines.posless_top_count[line_idx], top_cnt);
        return;
    }
    assert_ne!(root, EMPTY_NODE);
    let line_u32 = u32::try_from(line_idx).unwrap();
    let (_, tree_nodes, tree_sum, max_key, max_cnt) =
        validate_avl_subtree(cache, line_u32, root, EMPTY_NODE, None, None);
    assert_eq!(tree_nodes, expected.len());
    assert_eq!(
        cache.lines.posless_heap_nodes[line_idx] as usize,
        tree_nodes
    );
    let sum_nodes: usize = cache
        .lines
        .posless_heap_nodes
        .iter()
        .map(|&n| n as usize)
        .sum();
    assert_eq!(sum_nodes, cache.mark_pair_distinct_len);
    assert_eq!(tree_sum, exp_total);
    let (&exp_top_pair, &exp_top_cnt) = expected.iter().next_back().unwrap();
    assert_eq!(max_key, exp_top_pair);
    assert_eq!(max_cnt, exp_top_cnt);
    assert_eq!(cache.lines.posless_top_pair[line_idx], exp_top_pair);
    assert_eq!(cache.lines.posless_top_count[line_idx], exp_top_cnt);
}
